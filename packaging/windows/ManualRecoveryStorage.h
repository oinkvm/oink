#pragma once
#include "ManualRecoveryState.h"
#include "UninstallRebootSchedule.h"
#include "InstallerHash.h"
#include "../../tools/oink-cleanup/InstallerRollback.h"
#include <msi.h>
#include <shlobj.h>

namespace manual_recovery {
inline constexpr wchar_t prefix[] = L"OinkMsiUpgrade-";
inline constexpr wchar_t executable[] = L"Recover.exe";
inline constexpr wchar_t media[] = L"Candidate.msi";
inline constexpr wchar_t repair_source[] = L"RepairSource";
inline constexpr wchar_t receipt[] = L"Candidate.sha256";
inline constexpr wchar_t before_reboot[] = L"\\BeforeReboot";
inline constexpr wchar_t settle_log[] = L"Settle.log";
inline constexpr wchar_t install_log[] = L"Install.log";
inline constexpr wchar_t remove_log[] = L"Remove.log";
inline constexpr std::string_view removal_intent = "remove";
inline constexpr DWORD resource_id = 382;

struct Service {
    SC_HANDLE handle;
    explicit Service(SC_HANDLE value) : handle(value) {}
    ~Service() { if (handle) CloseServiceHandle(handle); }
    Service(const Service&) = delete;
    Service& operator=(const Service&) = delete;
};

inline bool service_name(std::wstring_view name) {
    if (name.size() != std::size(prefix) - 1 + 38 || name.substr(0, std::size(prefix) - 1) != prefix) return false;
    const auto guid = name.substr(std::size(prefix) - 1);
    std::string ascii(guid.size(), ' ');
    for (size_t i = 0; i < guid.size(); ++i) {
        if (guid[i] > 127) return false;
        ascii[i] = static_cast<char>(guid[i]);
    }
    return oink_installer_rollback::guid(ascii);
}

inline std::wstring program_files() {
    PWSTR path = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_ProgramFilesX64, 0, nullptr, &path))) return {};
    std::wstring result(path);
    CoTaskMemFree(path);
    return result;
}

inline DWORD flush_volume(const std::wstring& pinned_path) {
    if (!uninstall_reboot::canonical(pinned_path)) return ERROR_INVALID_NAME;
    wchar_t volume[] = L"\\\\.\\X:";
    volume[4] = pinned_path.front();
    const HANDLE disk = CreateFileW(volume, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr, OPEN_EXISTING, 0, nullptr);
    if (disk == INVALID_HANDLE_VALUE) return GetLastError();
    const DWORD result = FlushFileBuffers(disk) ? ERROR_SUCCESS : GetLastError();
    CloseHandle(disk);
    return result;
}

inline std::wstring command(const std::wstring& dir) {
    return L"\"" + dir + L"\\" + executable + L"\"";
}

inline bool matches_service(SC_HANDLE service, const std::wstring& path) {
    std::vector<BYTE> bytes(8192);
    auto* info = reinterpret_cast<QUERY_SERVICE_CONFIGW*>(bytes.data());
    DWORD needed = 0;
    return QueryServiceConfigW(service, info, static_cast<DWORD>(bytes.size()), &needed) &&
        info->dwServiceType == SERVICE_WIN32_OWN_PROCESS &&
        (info->dwStartType == SERVICE_AUTO_START || info->dwStartType == SERVICE_DISABLED) &&
        info->lpServiceStartName && _wcsicmp(info->lpServiceStartName, L"LocalSystem") == 0 &&
        info->lpBinaryPathName && _wcsicmp(info->lpBinaryPathName, command(path).c_str()) == 0;
}

inline DWORD flush_system() {
    HKEY key = nullptr;
    auto status = static_cast<DWORD>(RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SYSTEM", 0, KEY_QUERY_VALUE, &key));
    if (status == ERROR_SUCCESS) {
        status = static_cast<DWORD>(RegFlushKey(key));
        RegCloseKey(key);
    }
    return status;
}

inline std::wstring boot_key(const std::wstring& name) {
    return L"SYSTEM\\CurrentControlSet\\Services\\" + name + before_reboot;
}

inline DWORD mark_boot(const std::wstring& name) {
    HKEY key = nullptr;
    const auto status = RegCreateKeyExW(HKEY_LOCAL_MACHINE, boot_key(name).c_str(), 0, nullptr,
        REG_OPTION_VOLATILE, KEY_QUERY_VALUE, nullptr, &key, nullptr);
    if (key) RegCloseKey(key);
    return static_cast<DWORD>(status);
}

inline DWORD same_boot(const std::wstring& name, bool& result) {
    HKEY key = nullptr;
    const auto status = RegOpenKeyExW(HKEY_LOCAL_MACHINE, boot_key(name).c_str(), 0, KEY_QUERY_VALUE, &key);
    result = status == ERROR_SUCCESS;
    if (key) RegCloseKey(key);
    return result || status == ERROR_FILE_NOT_FOUND ? ERROR_SUCCESS : static_cast<DWORD>(status);
}

inline bool owned_file(const std::wstring& path, HANDLE file) {
    return file != INVALID_HANDLE_VALUE && uninstall::safe(path, file, false, {}) &&
        uninstall_reboot::trusted_program_parent(file, false);
}

struct Receipt {
    std::string hash;
    std::string previous;
    bool remove = false;
};

inline bool staged_receipt(const std::wstring& dir, Receipt& result) {
    const auto path = dir + L"\\" + receipt;
    uninstall::File file(path, GENERIC_READ | READ_CONTROL);
    if (!owned_file(path, file.handle)) return false;
    char data[101]{};
    DWORD size = 0;
    if (!ReadFile(file.handle, data, sizeof(data), &size, nullptr) || size <= 64 ||
        std::string_view(data, 64).find_first_not_of("0123456789abcdef") != std::string_view::npos) return false;
    const std::string state(data + 64, data + size);
    if (state != removal_intent && !oink_installer_rollback::guid("{" + state + "}")) return false;
    result = {std::string(data, 64), state, state == removal_intent};
    return true;
}

inline bool staged_media(const std::wstring& path, HANDLE file, const Receipt& recorded) {
    return owned_file(path, file) && installer_hash::sha256(file) == recorded.hash;
}

inline DWORD remove_file(const std::wstring& path) {
    DWORD failure = ERROR_SUCCESS;
    uninstall::erase(path, false, [&](const auto&, const auto*, DWORD status) { failure = status; });
    return failure;
}

inline DWORD remove_repair_source(const std::wstring& path) {
    if (GetFileAttributesW(path.c_str()) == INVALID_FILE_ATTRIBUTES) {
        const auto error = GetLastError();
        return cloud_cleanup::missing(error) ? ERROR_SUCCESS : error;
    }
    {
        cloud_cleanup::Handles pins;
        if (!uninstall_reboot::pin_program_files(path, pins)) return ERROR_ACCESS_DENIED;
        if (!recovery::discard_contents(path, L"", [](const auto& child) {
            if (!repair_media_leaf(child.substr(child.find_last_of(L'\\') + 1))) return false;
            uninstall::File file(child, FILE_READ_ATTRIBUTES | READ_CONTROL);
            return owned_file(child, file.handle);
        })) return ERROR_ACCESS_DENIED;
    }
    return RemoveDirectoryW(path.c_str()) ? ERROR_SUCCESS : GetLastError();
}

inline DWORD remove_directory(const std::wstring& dir, bool running) {
    const auto image = dir + L"\\" + executable;
    {
        cloud_cleanup::Handles pins;
        if (!uninstall_reboot::pin_program_files(dir, pins)) {
            const auto error = GetLastError();
            return cloud_cleanup::missing(error) ? ERROR_SUCCESS : ERROR_ACCESS_DENIED;
        }
        const auto repair_removed = remove_repair_source(dir + L"\\" + repair_source);
        if (repair_removed != ERROR_SUCCESS) return repair_removed;
        for (const auto* leaf : {media, receipt, settle_log, install_log, remove_log, executable}) {
            const auto path = dir + L"\\" + leaf;
            uninstall::File inspect(path, FILE_READ_ATTRIBUTES | READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
            if (inspect.handle == INVALID_HANDLE_VALUE) {
                if (cloud_cleanup::missing(GetLastError())) continue;
                return GetLastError();
            }
            if (!owned_file(path, inspect.handle)) return ERROR_ACCESS_DENIED;
            if (leaf == executable && running) {
                if (!MoveFileExW(image.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT)) return GetLastError();
                continue;
            }
            const auto removed = remove_file(path);
            if (removed != ERROR_SUCCESS) return removed;
        }
    }
    if (RemoveDirectoryW(dir.c_str()) || cloud_cleanup::missing(GetLastError())) return ERROR_SUCCESS;
    if (!running || GetLastError() != ERROR_DIR_NOT_EMPTY) return GetLastError();
    return MoveFileExW(dir.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT) ? ERROR_SUCCESS : GetLastError();
}

inline DWORD disarm(const std::wstring& name, const std::wstring& dir, bool running, bool dry = false) {
    bool changed = false;
    {
        Service manager(OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT));
        if (!manager.handle) return GetLastError();
        Service service(OpenServiceW(manager.handle, name.c_str(), SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS |
            (dry ? 0 : DELETE | SERVICE_CHANGE_CONFIG)));
        if (service.handle) {
            if (!matches_service(service.handle, dir)) return ERROR_INVALID_DATA;
            SERVICE_STATUS status{};
            if (!QueryServiceStatus(service.handle, &status)) return GetLastError();
            if (!running && status.dwCurrentState != SERVICE_STOPPED) return ERROR_INSTALL_ALREADY_RUNNING;
            if (dry) return ERROR_SUCCESS;
            // A running service is only marked for deletion until it exits.
            // Flush a disabled disposition first so boot cannot try to run its
            // image after the unique name is queued for removal.
            if (!ChangeServiceConfigW(service.handle, SERVICE_NO_CHANGE, SERVICE_DISABLED, SERVICE_NO_CHANGE,
                nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr)) return GetLastError();
            const auto disabled = flush_system();
            if (disabled != ERROR_SUCCESS) return disabled;
            if (!DeleteService(service.handle)) return GetLastError();
            changed = true;
        } else if (const auto error = GetLastError(); error != ERROR_SERVICE_DOES_NOT_EXIST) {
            return error;
        }
    }
    if (changed) {
        const auto flushed = flush_system();
        if (flushed != ERROR_SUCCESS) return flushed;
    }
    return ERROR_SUCCESS;
}

inline DWORD retire(const std::wstring& name, const std::wstring& dir, bool running, bool dry = false) {
    const auto result = disarm(name, dir, running, dry);
    if (result != ERROR_SUCCESS || dry) return result;
    return remove_directory(dir, running);
}

inline DWORD wake_retirement(const std::wstring& name, const std::wstring& dir) {
    Service manager(OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT));
    if (!manager.handle) return GetLastError();
    Service service(OpenServiceW(manager.handle, name.c_str(), SERVICE_QUERY_CONFIG | SERVICE_START));
    if (!service.handle) return GetLastError();
    if (!matches_service(service.handle, dir)) return ERROR_INVALID_DATA;
    if (!StartServiceW(service.handle, 0, nullptr) && GetLastError() != ERROR_SERVICE_ALREADY_RUNNING)
        return GetLastError();
    return ERROR_SUCCESS;
}

inline std::wstring own_recovery_directory(const std::wstring& base, const std::wstring& path) {
    if (base.empty() || path.size() <= base.size() + std::size(media) ||
        _wcsnicmp(path.c_str(), (base + L"\\").c_str(), base.size() + 1) != 0) return {};
    auto split = path.find_last_of(L'\\');
    const auto leaf = path.substr(split + 1);
    const bool repairing = _wcsicmp(leaf.c_str(), media) != 0;
    if (repairing) {
        if (!repair_media_leaf(leaf)) return {};
        const auto parent = path.find_last_of(L'\\', split - 1);
        if (parent == std::wstring::npos || parent < base.size() ||
            path.substr(parent + 1, split - parent - 1) != repair_source) return {};
        split = parent;
    }
    const auto name = path.substr(base.size() + 1, split - base.size() - 1);
    if (!service_name(name)) return {};
    const auto directory = path.substr(0, split);
    cloud_cleanup::Handles pins;
    if (!uninstall_reboot::pin_program_files(directory, pins)) return {};
    Service manager(OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT));
    if (!manager.handle) return {};
    Service service(OpenServiceW(manager.handle, name.c_str(), SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS));
    SERVICE_STATUS state{};
    if (!service.handle || !matches_service(service.handle, directory) ||
        !QueryServiceStatus(service.handle, &state) || state.dwCurrentState != SERVICE_RUNNING) return {};
    if (repairing) {
        if (!uninstall_reboot::pin_program_files(directory + L"\\" + repair_source, pins)) return {};
        Receipt recorded;
        uninstall::File file(path, GENERIC_READ | READ_CONTROL);
        if (!staged_receipt(directory, recorded) || recorded.remove || !staged_media(path, file.handle, recorded))
            return {};
    }
    return directory;
}
}
