#include "ManualRecoverySuspension.h"
#include "MsiSignalObjects.h"
#include "RecoveryMsi.h"
#include "identity.h"
#include "installed-digests.h"
#include <msiquery.h>

namespace {
using namespace manual_recovery;
const std::wstring product = L"{" ID_PRODUCT_CODE L"}";
std::wstring name, base, directory;

struct RecoverySignal {
    static constexpr auto alias = L"Oink.MSI.BootRecovery.v1";
    msi_switch::Namespace space{nullptr, PRIVATE_NAMESPACE_FLAG_DESTROY};
    HANDLE removed = nullptr, running = nullptr;
    ~RecoverySignal() {
        if (running) {
            ReleaseMutex(running);
            CloseHandle(running);
        }
        if (removed) CloseHandle(removed);
    }

    DWORD publish() {
        msi_switch::Boundary boundary(alias);
        msi_switch::Security permissions(msi_switch::directory_acl), reader(msi_switch::active_acl);
        if (!permissions.attributes.lpSecurityDescriptor || !reader.attributes.lpSecurityDescriptor || !boundary.system())
            return GetLastError();
        space.value = CreatePrivateNamespaceW(&permissions.attributes, boundary.value, alias);
        if (!space.value) return GetLastError();
        removed = CreateEventW(&reader.attributes, TRUE, FALSE, L"Oink.MSI.BootRecovery.v1\\Removed");
        if (!removed) return GetLastError();
        // An event retained by a reader would remain unsignaled if the service
        // crashed. A mutex owned by this SCM thread wakes readers on either a
        // normal release or abandonment. Only the outcome event is signaled.
        running = CreateMutexW(&reader.attributes, TRUE, L"Oink.MSI.BootRecovery.v1\\Running");
        if (!running) return GetLastError();
        if (GetLastError() == ERROR_ALREADY_EXISTS) {
            CloseHandle(running);
            running = nullptr;
            return ERROR_ALREADY_EXISTS;
        }
        return ERROR_SUCCESS;
    }
};

bool related_products_match(const std::wstring& previous) {
    for (DWORD index = 0;; ++index) {
        wchar_t code[39]{};
        const UINT result = MsiEnumRelatedProductsW(ID_UPGRADE_CODE, 0, index, code);
        if (result == ERROR_NO_MORE_ITEMS) return true;
        if (result != ERROR_SUCCESS) return false;
        if (_wcsicmp(code, product.c_str()) != 0 && _wcsicmp(code, previous.c_str()) != 0) return false;
    }
}

bool payload_matches(const std::wstring& installed) {
    for (const auto& item : installed_digests) {
        const auto path = installed + L"\\" + item.path;
        cloud_cleanup::Handles pins;
        if (!uninstall_reboot::pin_program_files(path.substr(0, path.find_last_of(L'\\')), pins)) return false;
        uninstall::File file(path, GENERIC_READ | READ_CONTROL, FILE_SHARE_READ | FILE_SHARE_DELETE);
        if (!owned_file(path, file.handle) || installer_hash::sha256(file.handle) != item.sha256) return false;
    }
    return true;
}

Installation inspect_installation() {
    wchar_t state[8]{};
    DWORD length = static_cast<DWORD>(std::size(state));
    const UINT queried = MsiGetProductInfoExW(product.c_str(), nullptr, MSIINSTALLCONTEXT_MACHINE,
        INSTALLPROPERTY_PRODUCTSTATE, state, &length);
    if (queried == ERROR_UNKNOWN_PRODUCT || (queried == ERROR_SUCCESS && wcscmp(state, L"1") == 0))
        return Installation::absent;
    if (queried != ERROR_SUCCESS || wcscmp(state, L"5") != 0) return Installation::unverified;
    const auto installed = base + L"\\" ID_INSTALL_DIR;
    // A successful settlement or published product may still leave correctly
    // sized, zero-filled files. Check bytes against the package inventory
    // before accepting it; a registered incomplete payload needs forced repair.
    if (!payload_matches(installed)) return Installation::incomplete;
    wchar_t code[39]{};
    DWORD bytes = sizeof(code);
    if (RegGetValueW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\Oink", L"ProductCode",
        RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY, nullptr, code, &bytes) != ERROR_SUCCESS ||
        _wcsicmp(code, product.c_str()) != 0) return Installation::incomplete;
    Service manager(OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT));
    if (!manager.handle) return Installation::incomplete;
    Service service(OpenServiceW(manager.handle, ID_SERVICE, SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS));
    SERVICE_STATUS running{};
    if (!service.handle || !QueryServiceStatus(service.handle, &running) || running.dwCurrentState != SERVICE_RUNNING)
        return Installation::incomplete;
    if (!related_products_match(product)) return Installation::incomplete;
    const auto image = L"\"" + installed + L"\\" ID_SERVICE_EXE L"\"";
    std::vector<BYTE> config(8192);
    auto* settings = reinterpret_cast<QUERY_SERVICE_CONFIGW*>(config.data());
    DWORD needed = 0;
    if (!QueryServiceConfigW(service.handle, settings, static_cast<DWORD>(config.size()), &needed) ||
        settings->dwServiceType != SERVICE_WIN32_OWN_PROCESS ||
        !settings->lpServiceStartName || _wcsicmp(settings->lpServiceStartName, L"LocalSystem") != 0 ||
        !settings->lpBinaryPathName || _wcsicmp(settings->lpBinaryPathName, image.c_str()) != 0)
        return Installation::incomplete;
    return Installation::complete;
}

bool removal_complete() {
    const auto missing_key = [](const std::wstring& path) {
        HKEY key = nullptr;
        const auto opened = RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.c_str(), 0, KEY_QUERY_VALUE | KEY_WOW64_64KEY, &key);
        if (key) RegCloseKey(key);
        return opened == ERROR_FILE_NOT_FOUND;
    };
    if (!missing_key(L"SOFTWARE\\Oink") ||
        !missing_key(L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\" + product)) return false;
    Service manager(OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT));
    if (!manager.handle) return false;
    Service service(OpenServiceW(manager.handle, ID_SERVICE, SERVICE_QUERY_STATUS));
    if (service.handle || GetLastError() != ERROR_SERVICE_DOES_NOT_EXIST) return false;
    const auto absent = [](const std::wstring& path) {
        return GetFileAttributesW(path.c_str()) == INVALID_FILE_ATTRIBUTES && cloud_cleanup::missing(GetLastError());
    };
    PWSTR data = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_ProgramData, 0, nullptr, &data))) return false;
    const std::wstring data_root(data);
    CoTaskMemFree(data);
    return absent(base + L"\\" ID_INSTALL_DIR) && absent(data_root + L"\\" ID_DATA_DIRECTORY) &&
        absent(data_root + L"\\OinkAutoUnlock");
}

Installation inspect_removal() {
    wchar_t state[8]{};
    DWORD size = static_cast<DWORD>(std::size(state));
    const auto result = MsiGetProductInfoExW(product.c_str(), nullptr, MSIINSTALLCONTEXT_MACHINE,
        INSTALLPROPERTY_PRODUCTSTATE, state, &size);
    if (result == ERROR_SUCCESS && (wcscmp(state, L"5") == 0 || wcscmp(state, L"1") == 0))
        return Installation::complete;
    if (result != ERROR_UNKNOWN_PRODUCT) return Installation::unverified;
    return removal_complete() ? Installation::absent : Installation::incomplete;
}

DWORD invoke(Action action, bool removing = false) {
    const auto log = action == Action::remove ? remove_log : action == Action::settle ? settle_log : install_log;
    return recovery_msi::invoke(directory + L"\\" + media, action == Action::remove,
        install_properties(action, removing), directory + L"\\" + log);
}

DWORD repair_installation(HANDLE staged, const Receipt& record) {
    wchar_t leaf[256]{};
    DWORD length = static_cast<DWORD>(std::size(leaf));
    const auto queried = MsiSourceListGetInfoW(product.c_str(), nullptr, MSIINSTALLCONTEXT_MACHINE,
        MSICODE_PRODUCT, L"PackageName", leaf, &length);
    if (queried != ERROR_SUCCESS) return queried;
    if (length >= std::size(leaf) || !repair_media_leaf({leaf, length})) return ERROR_INVALID_NAME;
    if (_wcsicmp(leaf, media) == 0) return invoke(Action::repair);

    // Win10 SecureRepair opens the registered PackageName inside the
    // supplied source directory even when /i supplies the same MSI bytes
    // under another name. Keep the canonical receipt/media for boot replay
    // and give the repair the exact registered leaf in a private source dir.
    const auto source = directory + L"\\" + repair_source;
    const auto removed = remove_repair_source(source);
    if (removed != ERROR_SUCCESS) return removed;
    if (!CreateDirectoryW(source.c_str(), nullptr)) return GetLastError();
    cloud_cleanup::Handles pins;
    if (!uninstall_reboot::pin_program_files(source, pins)) return ERROR_ACCESS_DENIED;
    const auto path = source + L"\\" + leaf;
    const auto copied = recovery_msi::copy(staged, cloud_cleanup::extended(path));
    if (copied != ERROR_SUCCESS) return copied;
    uninstall::File package(path, GENERIC_READ | READ_CONTROL);
    if (!staged_media(path, package.handle, record)) return ERROR_FILE_INVALID;
    return recovery_msi::invoke(path, false, install_properties(Action::repair, false), directory + L"\\" + install_log);
}

DWORD consume(RecoverySignal& signal, bool& removing) {
    cloud_cleanup::Handles pins;
    if (!uninstall_reboot::pin_program_files(directory, pins)) return ERROR_ACCESS_DENIED;
    bool still_same_boot = false;
    if (const auto result = same_boot(name, still_same_boot); result != ERROR_SUCCESS) return result;
    Receipt record;
    if (!staged_receipt(directory, record)) return ERROR_INVALID_DATA;
    removing = record.remove;
    if (still_same_boot && !record.remove) return ERROR_SUCCESS;
    const auto package = directory + L"\\" + media;
    uninstall::File source(package, GENERIC_READ | READ_CONTROL);
    if (!staged_media(package, source.handle, record)) return ERROR_FILE_INVALID;
    if (record.remove) {
        if (!related_products_match(product)) return ERROR_PRODUCT_VERSION;
        const auto identity = recovery_msi::identity(package);
        if (_wcsicmp(identity.product.c_str(), product.c_str()) != 0 || identity.package.empty())
            return ERROR_INSTALL_PACKAGE_INVALID;
        const auto suspension = [&] { return read_suspension(product.c_str(), identity.package.c_str()); };
        auto action = removal_action(!still_same_boot, inspect_removal(), suspension());
        if (action != Action::preserve && action != Action::retire) {
            const auto published = signal.publish();
            if (published != ERROR_SUCCESS) return published;
        }
        if (action == Action::settle) {
            // Windows 10 can consume the suspended removal on /x while
            // returning 1605 and leaving all files with no registration.
            // Opening the exact package with /i lets Installer finish the
            // prior script and restore a real installed product to remove.
            const auto result = invoke(action, record.remove);
            if (result == ERROR_INSTALL_ALREADY_RUNNING || result == ERROR_SUCCESS_REBOOT_REQUIRED) return result;
            if (suspension() != Suspension::none) return result != ERROR_SUCCESS ? result : ERROR_INSTALL_SUSPEND;
            action = removal_action(true, inspect_removal(), Suspension::none);
        }
        if (action == Action::install) {
            const auto result = invoke(action, record.remove);
            if (result != ERROR_SUCCESS) return result;
            action = removal_action(true, inspect_removal(), suspension());
        }
        if (action == Action::remove) {
            const auto result = invoke(action);
            action = removal_action(false, inspect_removal(), suspension());
            if (action != Action::retire && result != ERROR_SUCCESS) return result;
        }
        return action == Action::retire ? ERROR_SUCCESS : ERROR_INSTALL_SUSPEND;
    }
    const std::wstring previous = L"{" + std::wstring(record.previous.begin(), record.previous.end()) + L"}";
    if (!related_products_match(previous)) return ERROR_PRODUCT_VERSION;
    auto action = first_action(true, inspect_installation(), read_suspension(product.c_str()));
    if (action != Action::retire && action != Action::preserve) {
        const auto published = signal.publish();
        if (published != ERROR_SUCCESS) return published;
    }
    if (action == Action::settle) {
        const auto result = invoke(Action::settle);
        if (result == ERROR_INSTALL_ALREADY_RUNNING || result == ERROR_SUCCESS_REBOOT_REQUIRED) return result;
        action = after_settlement(inspect_installation(), read_suspension(product.c_str()));
    }
    if (action == Action::install || action == Action::repair) {
        const auto result = action == Action::repair ? repair_installation(source.handle, record) : invoke(action);
        if (result != ERROR_SUCCESS) return result;
        action = first_action(false, inspect_installation(), read_suspension(product.c_str()));
    }
    return action == Action::retire ? ERROR_SUCCESS : ERROR_INSTALL_SUSPEND;
}

void preserve_failed_removal() {
    // A successful settlement install can clear the earlier uninstall value.
    // If removal then fails, preserve the original request for the launch
    // diagnosis, but only against the unchanged protected ProductCode.
    HKEY key = nullptr;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\Oink", REG_OPTION_OPEN_LINK,
        KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY, &key) != ERROR_SUCCESS) return;
    wchar_t code[39]{};
    DWORD bytes = sizeof(code);
    if (RegGetValueW(key, nullptr, L"ProductCode", RRF_RT_REG_SZ, nullptr, code, &bytes) == ERROR_SUCCESS &&
        bytes == sizeof(code) && code[std::size(code) - 1] == L'\0' && _wcsicmp(code, product.c_str()) == 0 &&
        RegSetValueExW(key, L"UninstallProductCode", 0, REG_SZ, reinterpret_cast<BYTE*>(code), bytes) == ERROR_SUCCESS)
        RegFlushKey(key);
    RegCloseKey(key);
}

void WINAPI control(DWORD) {}

void WINAPI run(DWORD, LPWSTR*) {
    const auto control_handle = RegisterServiceCtrlHandlerW(name.c_str(), control);
    if (!control_handle) return;
    SERVICE_STATUS status{SERVICE_WIN32_OWN_PROCESS, SERVICE_RUNNING};
    SetServiceStatus(control_handle, &status);
    {
        RecoverySignal signal;
        bool removing = false;
        status.dwWin32ExitCode = consume(signal, removing);
        if (status.dwWin32ExitCode != ERROR_SUCCESS && removing && signal.running) preserve_failed_removal();
        // The physical removal has been verified; SCM retirement below does
        // not change the installation state the waiting window should show.
        if (status.dwWin32ExitCode == ERROR_SUCCESS && removing && signal.running && !SetEvent(signal.removed))
            status.dwWin32ExitCode = GetLastError();
        if (status.dwWin32ExitCode == ERROR_SUCCESS) {
            bool still_same_boot = true;
            status.dwWin32ExitCode = same_boot(name, still_same_boot);
            Receipt recorded;
            if (status.dwWin32ExitCode == ERROR_SUCCESS &&
                (!still_same_boot || (staged_receipt(directory, recorded) && recorded.remove)))
                status.dwWin32ExitCode = retire(name, directory, true);
        }
    }
    status.dwCurrentState = SERVICE_STOPPED;
    SetServiceStatus(control_handle, &status);
}

bool initialize() {
    base = program_files();
    if (base.empty()) return false;
    wchar_t path[32768]{};
    const auto length = GetModuleFileNameW(nullptr, path, static_cast<DWORD>(std::size(path)));
    if (!length || length >= std::size(path)) return false;
    const std::wstring image(path, length), prefix_path = base + L"\\";
    const auto slash = image.find_last_of(L'\\');
    if (slash <= prefix_path.size() || _wcsnicmp(image.c_str(), prefix_path.c_str(), prefix_path.size()) != 0 ||
        _wcsicmp(image.c_str() + slash + 1, executable) != 0) return false;
    name = image.substr(prefix_path.size(), slash - prefix_path.size());
    if (!service_name(name)) return false;
    directory = image.substr(0, slash);
    return true;
}
}

int wmain() {
    if (!initialize()) return ERROR_INVALID_NAME;
    SERVICE_TABLE_ENTRYW table[] = {{name.data(), run}, {nullptr, nullptr}};
    return StartServiceCtrlDispatcherW(table) ? ERROR_SUCCESS : static_cast<int>(GetLastError());
}
