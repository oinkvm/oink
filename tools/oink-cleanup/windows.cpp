#include "cleanup.h"
#include "inventory.h"
#include <msi.h>
#include "../../packaging/windows/ServiceOwnership.h"
#include <netfw.h>
#include "TaskCleanup.h"
#include "ProfileList.h"
#include "WebViewProcess.h"
#include <cstring>
#include <system_error>
#include <thread>
#include <tlhelp32.h>

namespace {
bool inProduct(const Text& image, const Text& program) {
    const auto base = program + L"\\";
    if (!starts(image, base)) return false;
    const auto tail = image.substr(base.size());
    for (const auto* name : own::images) if (equal(tail, name)) return true;
    const auto transactions = Text(own::maintenance) + L"\\transactions\\";
    if (!starts(tail, transactions)) return false;
    const auto worker = tail.substr(transactions.size());
    return worker.size() == 43 && hex(worker.substr(0, 32), 32) && equal(worker.substr(32), L"\\worker.exe");
}

Text imagePath(HANDLE process) {
    wchar_t path[32768];
    DWORD length = ARRAYSIZE(path);
    return QueryFullProcessImageNameW(process, 0, path, &length) ? Text(path, length) : Text{};
}

bool verifyImagePath(Report& report, const Text& path) {
    std::vector<File> pins;
    const auto before = report.errors;
    // The kernel reports the original path even when a worker's image was
    // subsequently removed. A missing path is fine, a redirect is not.
    plainFile(report, path, pins);
    return report.errors == before;
}

struct WithdrawnImage {
    Text original;
    Text currentName;
    File mapping;
};

void stopProcess(Report& report, HANDLE process, const Text& item) {
    if (!TerminateProcess(process, ERROR_CANCELLED)) {
        const auto error = GetLastError();
        if (WaitForSingleObject(process, 0) == WAIT_OBJECT_0) return;
        DWORD exitCode = STILL_ACTIVE;
        // Windows returns 5 on a process already leaving. Only a
        // kernel-reported exit code on this same process handle allows
        // waiting for its final signal instead of reporting that error.
        if (error != ERROR_ACCESS_DENIED || !GetExitCodeProcess(process, &exitCode) || exitCode == STILL_ACTIVE) {
            report.failure(item, L"TerminateProcess", error);
            return;
        }
    }
    if (WaitForSingleObject(process, INFINITE) == WAIT_OBJECT_0) report.line(Message::removed, item);
    else report.failure(item, L"WaitForSingleObject", GetLastError());
}

void webViewProcesses(Report& report) {
    struct Profile { Text sid, local; };
    std::vector<Profile> profiles;
    cleanup_profiles::visit([&](const cleanup_ownership::ProfileKey& profile, const Text& home) {
        profiles.push_back({profile.sid, join(home, L"AppData\\Local")});
        return true;
    }, [&](const Text& path, const wchar_t* operation, DWORD error) { report.failure(path, operation, error); });
    const auto machine = folder(FOLDERID_ProgramFilesX86);
    File snapshot(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
    PROCESSENTRY32W entry{sizeof(entry)};
    if (!snapshot || !Process32FirstW(snapshot, &entry)) {
        report.failure(own::product, L"enumerate WebView2 processes", GetLastError());
        return;
    }
    do {
        if (!equal(entry.szExeFile, cleanup_webview::executable)) continue;
        // Keep the process object pinned across proving ownership and asking
        // for termination access. A reused PID or renderer basename is not proof.
        File process(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID));
        if (!process) continue;
        HANDLE token_handle = nullptr;
        if (!OpenProcessToken(process, TOKEN_QUERY, &token_handle)) continue;
        File token(token_handle);
        alignas(TOKEN_USER) BYTE user[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE]{};
        DWORD size = sizeof(user);
        if (!GetTokenInformation(token, TokenUser, user, size, &size)) continue;
        LPWSTR sid = nullptr;
        if (!ConvertSidToStringSidW(reinterpret_cast<const TOKEN_USER*>(user)->User.Sid, &sid)) continue;
        const Text owner(sid);
        LocalFree(sid);
        const auto image = imagePath(process);
        std::vector<Text> local;
        for (const auto& profile : profiles)
            if (equal(profile.sid, owner) && (cleanup_webview::runtime_at(image, machine) ||
                    cleanup_webview::runtime_at(image, profile.local))) local.push_back(profile.local);
        if (local.empty()) continue;
        std::vector<Text> args;
        if (!cleanup_webview::arguments(process, args)) continue;
        bool pinned = false;
        std::vector<File> pins;
        for (const auto& path : local) {
            if (!cleanup_ownership::owns_webview(args, {path}, cleanup_webview::same_path)) continue;
            if (pinPath(report, join(path, L"Oink\\WebView2"), pins)) {
                pinned = true;
                break;
            }
            pins.clear();
        }
        if (!pinned) continue;
        const auto item = image + L" [PID " + std::to_wstring(entry.th32ProcessID) + L"]";
        if (report.dry) report.line(Message::found, item);
        else {
            File removal(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
                FALSE, entry.th32ProcessID));
            if (removal) stopProcess(report, removal, item);
            else {
                const auto error = GetLastError();
                if (WaitForSingleObject(process, 0) == WAIT_TIMEOUT)
                    report.failure(item, L"OpenProcess(WebView2 termination)", error);
            }
        }
    } while (Process32NextW(snapshot, &entry));
    if (GetLastError() != ERROR_NO_MORE_FILES) report.failure(own::product, L"Process32Next(WebView2)", GetLastError());
}

void processes(Report& report, const Text& program, const std::vector<WithdrawnImage>* withdrawn = nullptr) {
    using QueryProcess = LONG (NTAPI*)(HANDLE, ULONG, PVOID, ULONG, PULONG);
    QueryProcess query = nullptr;
    if (withdrawn) {
        // Win10 22H2 can leave an executable mapped after its name has
        // changed or disappeared. ProcessImageFileMapping (44) compares
        // that kernel section against our same-file FILE_EXECUTE handle.
        // A pathname or Toolshelp base name alone cannot prove the mapping.
        const auto address = GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtQueryInformationProcess");
        if (!address) {
            report.failure(program, L"NtQueryInformationProcess(ProcessImageFileMapping)", GetLastError());
            return;
        }
        static_assert(sizeof(query) == sizeof(address));
        std::memcpy(&query, &address, sizeof(query));
    }
    File snapshot(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0));
    if (!snapshot) {
        report.failure(own::product, L"CreateToolhelp32Snapshot", GetLastError());
        return;
    }
    PROCESSENTRY32W entry{};
    entry.dwSize = sizeof(entry);
    if (!Process32FirstW(snapshot, &entry)) {
        report.failure(own::product, L"Process32First", GetLastError());
        return;
    }
    do {
        const auto named = std::any_of(std::begin(own::images), std::end(own::images),
            [&](const auto* name) { return equal(name, entry.szExeFile); });
        const auto moved = withdrawn && std::any_of(withdrawn->begin(), withdrawn->end(),
            [&](const auto& file) { return !file.currentName.empty() && equal(file.currentName, entry.szExeFile); });
        const bool transactionWorker = equal(entry.szExeFile, L"worker.exe");
        if (!named && !moved && !transactionWorker) continue;
        // The suspended child may have no loaded modules. A single kernel
        // handle supplies both the image path and termination target (no PID
        // reuse window). Never decide ownership from the base name alone.
        File process(OpenProcess((withdrawn ? PROCESS_QUERY_INFORMATION : PROCESS_QUERY_LIMITED_INFORMATION) | SYNCHRONIZE |
            (report.dry ? 0 : PROCESS_TERMINATE), FALSE, entry.th32ProcessID));
        if (!process) {
            const auto error = GetLastError();
            if ((named || moved) && error != ERROR_INVALID_PARAMETER)
                report.failure(entry.szExeFile, L"OpenProcess", error);
            continue;
        }
        const auto image = imagePath(process);
        if (withdrawn && !transactionWorker) {
            constexpr ULONG imageMapping = 44;
            constexpr auto differentImage = static_cast<LONG>(0xc0000001u);
            for (const auto& file : *withdrawn) {
                HANDLE original = file.mapping;
                const auto status = query(process, imageMapping, &original, sizeof(original), nullptr);
                if (status == 0) {
                    stopProcess(report, process, file.original + L" [PID " + std::to_wstring(entry.th32ProcessID) + L"]");
                    break;
                }
                if (status != differentImage && WaitForSingleObject(process, 0) == WAIT_TIMEOUT &&
                    equal(image, file.original))
                    report.failure(image, L"NtQueryInformationProcess(ProcessImageFileMapping)", static_cast<DWORD>(status));
            }
            continue;
        }
        if (image.empty()) {
            const auto error = GetLastError();
            if (named && WaitForSingleObject(process, 0) == WAIT_TIMEOUT)
                report.failure(entry.szExeFile, L"QueryFullProcessImageName", error);
            continue;
        }
        if (!inProduct(image, program) || !verifyImagePath(report, image)) continue;
        const auto item = image + L" [PID " + std::to_wstring(entry.th32ProcessID) + L"]";
        if (report.dry) {
            report.line(Message::found, item);
            continue;
        }
        stopProcess(report, process, item);
    } while (Process32NextW(snapshot, &entry));
    if (GetLastError() != ERROR_NO_MORE_FILES) report.failure(own::product, L"Process32Next", GetLastError());
}

void withdrawEntrypoints(Report& report, const Text& program) {
    std::vector<WithdrawnImage> withdrawn;
    for (const auto* name : own::images) {
        const auto path = join(program, name);
        constexpr DWORD sharing = FILE_SHARE_READ | FILE_SHARE_DELETE;
        std::vector<File> pins;
        Report discovery(false, false);
        // A junction or another unprovable name must never become a process
        // proof. The tree pass will handle the directory entry itself.
        if (!plainFile(discovery, path, pins, FILE_EXECUTE | FILE_READ_ATTRIBUTES, sharing)) continue;
        auto removal = openMetadata(path, DELETE | FILE_READ_ATTRIBUTES, sharing);
        if (!removal) {
            const auto error = GetLastError();
            if (!missing(error)) fileFailure(report, path, L"CreateFile(withdraw executable)", error);
            continue;
        }
        FILE_ID_INFO source{}, target{};
        BY_HANDLE_FILE_INFORMATION entry{};
        if (!GetFileInformationByHandleEx(pins.back(), FileIdInfo, &source, sizeof(source)) ||
            !GetFileInformationByHandleEx(removal, FileIdInfo, &target, sizeof(target)) ||
            !GetFileInformationByHandle(removal, &entry)) {
            report.failure(path, L"FileIdInfo(withdraw executable)", GetLastError());
            continue;
        }
        if (source.VolumeSerialNumber != target.VolumeSerialNumber ||
            std::memcmp(&source.FileId, &target.FileId, sizeof(source.FileId)) || entry.nNumberOfLinks != 1 ||
            (entry.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))) {
            report.failure(path, L"Executable changed before withdrawal", ERROR_INVALID_DATA);
            continue;
        }
        eraseFileHandle(report, path, removal);
        wchar_t finalPath[32768];
        const auto length = GetFinalPathNameByHandleW(removal, finalPath, ARRAYSIZE(finalPath), FILE_NAME_NORMALIZED);
        Text currentName;
        if (length && length < ARRAYSIZE(finalPath)) {
            const Text resolved(finalPath, length);
            currentName = resolved.substr(resolved.find_last_of(L'\\') + 1);
        }
        withdrawn.push_back({path, std::move(currentName), std::move(pins.back())});
    }
    // No code can open the withdrawn names after this point. Reconcile live
    // mappings before removing profiles so a late Oink process cannot retain
    // user locks or create more registrations during the cleanup.
    if (!withdrawn.empty()) processes(report, program, &withdrawn);
}

struct ServiceHandle {
    SC_HANDLE value;
    ~ServiceHandle() { if (value) CloseServiceHandle(value); }
};

bool relatedProduct(const wchar_t* code) {
    for (DWORD index = 0;; ++index) {
        wchar_t product[39]{};
        if (MsiEnumRelatedProductsW(own::upgrade, 0, index, product) != ERROR_SUCCESS) return false;
        if (!_wcsicmp(product, code)) return true;
    }
}

bool service(Report& report, const Text& program) {
    ServiceHandle manager{OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT)};
    if (!manager.value) {
        report.failure(own::service, L"OpenSCManager", GetLastError());
        return false;
    }
    ServiceHandle input{OpenServiceW(manager.value, own::service, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG |
        (report.dry ? 0 : SERVICE_CHANGE_CONFIG | DELETE))};
    if (!input.value) {
        const auto code = GetLastError();
        if (code == ERROR_SERVICE_MARKED_FOR_DELETE) report.line(Message::deferred, own::service);
        else if (code != ERROR_SERVICE_DOES_NOT_EXIST) report.failure(own::service, L"OpenService", code);
        return code == ERROR_SERVICE_DOES_NOT_EXIST || code == ERROR_SERVICE_MARKED_FOR_DELETE;
    }
    SERVICE_STATUS_PROCESS state{};
    DWORD bytes = 0;
    if (!QueryServiceStatusEx(input.value, SC_STATUS_PROCESS_INFO, reinterpret_cast<BYTE*>(&state), sizeof(state), &bytes)) {
        report.failure(own::service, L"QueryServiceStatusEx", GetLastError());
        return false;
    }
    const auto path = join(program, L"oink-service.exe");
    const auto expected = L"\"" + path + L"\"";
    std::vector<BYTE> buffer(8192);
    auto config = reinterpret_cast<QUERY_SERVICE_CONFIGW*>(buffer.data());
    const bool readable = QueryServiceConfigW(input.value, config, static_cast<DWORD>(buffer.size()), &bytes) != FALSE;
    const auto error = readable ? ERROR_SUCCESS : GetLastError();
    const bool owned = readable ?
        service_owner::configured(config->dwServiceType, config->lpServiceStartName, config->lpBinaryPathName, expected) :
        service_owner::broken(error, state.dwCurrentState, state.dwServiceType) &&
        service_owner::display_matches(manager.value, own::service, own::serviceDisplay) &&
        service_owner::registered(join(L"SYSTEM\\CurrentControlSet\\Services", own::service), own::machine,
            program, expected, relatedProduct);
    if (!owned) {
        report.failure(own::service, L"SCM service ownership", readable ? ERROR_INVALID_DATA : error);
        return false;
    }
    if (!verifyImagePath(report, path)) return false;
    if (state.dwProcessId && state.dwCurrentState != SERVICE_STOPPED) {
        File process(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, state.dwProcessId));
        if (!process) {
            const auto open_error = GetLastError();
            if (open_error != ERROR_INVALID_PARAMETER) {
                report.failure(own::service, L"OpenProcess(SCM)", open_error);
                return false;
            }
        } else if (WaitForSingleObject(process, 0) == WAIT_TIMEOUT) {
            const auto image = imagePath(process);
            const auto image_error = image.empty() ? GetLastError() : ERROR_INVALID_DATA;
            if (!equal(image, path) && WaitForSingleObject(process, 0) == WAIT_TIMEOUT) {
                report.failure(own::service, L"SCM running image ownership", image_error);
                return false;
            }
        }
    }
    if (report.dry) {
        report.line(Message::found, own::service);
        return true;
    }
    // Disable recovery/start before withdrawing registration. Let the
    // following process pass terminate the verified image once and wait on
    // its actual process handle. Sending SCM STOP here would race that
    // termination against a graceful exit and also cannot stop a stuck service.
    if (readable && !ChangeServiceConfigW(input.value, SERVICE_NO_CHANGE, SERVICE_DISABLED, SERVICE_NO_CHANGE,
                              nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr)) {
        const auto disable_error = GetLastError();
        // SCM may open an existing marked service while another handle pins
        // it. DeleteService already disables its startup (MS-SCMR §3.1.4.3).
        if (disable_error != ERROR_SERVICE_MARKED_FOR_DELETE)
            report.failure(own::service, L"ChangeServiceConfig(SERVICE_DISABLED)", disable_error);
    }
    if (!DeleteService(input.value)) {
        const auto delete_error = GetLastError();
        if (delete_error == ERROR_SERVICE_MARKED_FOR_DELETE) report.line(Message::deferred, own::service);
        else if (readable || delete_error != ERROR_FILE_NOT_FOUND) report.failure(own::service, L"DeleteService", delete_error);
    } else report.line(Message::removed, own::service);
    return true;
}

class Bstr {
    BSTR value_;
public:
    explicit Bstr(const wchar_t* text = nullptr) : value_(text ? SysAllocString(text) : nullptr) {}
    ~Bstr() { SysFreeString(value_); }
    operator BSTR() const { return value_; }
    BSTR* address() { return &value_; }
    Text text() const { return value_ ? Text(value_, SysStringLen(value_)) : Text{}; }
};

void taskLog(void* context, oink_task_cleanup::Event event, const wchar_t* object,
        const wchar_t* operation, DWORD code) {
    auto& report = *static_cast<Report*>(context);
    switch (event) {
    case oink_task_cleanup::Event::found: report.line(Message::found, object); break;
    case oink_task_cleanup::Event::removed: report.line(Message::removed, object); break;
    case oink_task_cleanup::Event::failed: report.failure(object, operation, code); break;
    }
}

DWORD removeFirewallRule(const Text& name, const Text& image) {
    wchar_t system[MAX_PATH];
    if (!GetSystemDirectoryW(system, ARRAYSIZE(system))) return GetLastError();
    if (name.empty() || name.find_first_of(L"\"\r\n") != Text::npos) return ERROR_INVALID_NAME;
    const auto tool = join(system, L"netsh.exe");
    // INetFwRules::Remove selects by name alone. The Windows-provided
    // netsh interface adds an exact application filter, preserving another
    // application's rule even if it has the same display name.
    auto command = L"\"" + tool + L"\" advfirewall firewall delete rule program=\"" +
        image + L"\" name=\"" + name + L"\"";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION child{};
    if (!CreateProcessW(tool.c_str(), command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW,
            nullptr, system, &startup, &child)) return GetLastError();
    File process(child.hProcess), thread(child.hThread);
    if (WaitForSingleObject(process, INFINITE) != WAIT_OBJECT_0) return GetLastError();
    DWORD exit = 0;
    return GetExitCodeProcess(process, &exit) ? exit : GetLastError();
}

void firewall(Report& report, const Text& program) {
    Com<INetFwPolicy2> policy;
    auto status = CoCreateInstance(__uuidof(NetFwPolicy2), nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(policy.address()));
    Com<INetFwRules> rules;
    if (SUCCEEDED(status)) status = policy->get_Rules(rules.address());
    Com<IUnknown> enumerator;
    if (SUCCEEDED(status)) status = rules->get__NewEnum(enumerator.address());
    Com<IEnumVARIANT> values;
    if (SUCCEEDED(status)) status = enumerator->QueryInterface(IID_PPV_ARGS(values.address()));
    if (FAILED(status)) {
        report.failure(own::product, L"Windows Firewall enumeration", static_cast<DWORD>(status));
        return;
    }

    std::vector<Text> names;
    const auto image = join(program, L"oink.exe");
    VARIANT item{};
    while ((status = values->Next(1, &item, nullptr)) == S_OK) {
        Com<INetFwRule> rule;
        Bstr name, application;
        if (item.vt == VT_DISPATCH &&
            SUCCEEDED(item.pdispVal->QueryInterface(IID_PPV_ARGS(rule.address()))) &&
            SUCCEEDED(rule->get_Name(name.address())) &&
            SUCCEEDED(rule->get_ApplicationName(application.address())) &&
            equal(application.text(), image)) {
            const auto label = name.text();
            if (std::none_of(names.begin(), names.end(), [&](const auto& value) { return equal(value, label); }))
                names.push_back(label);
        }
        VariantClear(&item);
    }
    if (FAILED(status))
        report.failure(own::product, L"IEnumVARIANT::Next(firewall)", static_cast<DWORD>(status));
    for (const auto& name : names) {
        if (report.dry) report.line(Message::found, name);
        else result(report, name, L"netsh advfirewall firewall delete rule (name + program)", removeFirewallRule(name, image));
    }
}

HRESULT shortcutStream(HANDLE file, Com<IStream>& stream) {
    LARGE_INTEGER length{};
    if (!GetFileSizeEx(file, &length)) return HRESULT_FROM_WIN32(GetLastError());
    // MSI shortcuts are small. This scan also encounters user-controlled
    // .lnk files, so decline sizes far beyond the generated shortcut.
    if (length.QuadPart <= 0 || length.QuadPart > 4 * 1024 * 1024)
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    const auto size = static_cast<DWORD>(length.QuadPart);
    auto memory = GlobalAlloc(GMEM_MOVEABLE, size);
    if (!memory) return E_OUTOFMEMORY;
    auto bytes = GlobalLock(memory);
    DWORD read = 0;
    HRESULT status = bytes && ReadFile(file, bytes, size, &read, nullptr) && read == size ?
        S_OK : HRESULT_FROM_WIN32(ERROR_READ_FAULT);
    if (bytes) GlobalUnlock(memory);
    if (SUCCEEDED(status)) status = CreateStreamOnHGlobal(memory, TRUE, stream.address());
    if (FAILED(status)) GlobalFree(memory);
    return status;
}

HRESULT advertisedShortcut(const Text& path, bool& owned) {
    wchar_t product[39]{}, feature[39]{}, component[39]{};
    HRESULT status = E_FAIL;
    // On Windows 10 22H2 the same pinned Darwin link returns 1603 from
    // MsiGetShortcutTargetW in MTA and succeeds in STA. Keep Scheduler
    // and other callers in MTA. The caller retains all pins across the
    // STA query, which reads the descriptor without resolving the link.
    try {
        std::thread reader([&] {
            status = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
            if (FAILED(status)) return;
            status = HRESULT_FROM_WIN32(MsiGetShortcutTargetW(path.c_str(), product, feature, component));
            CoUninitialize();
        });
        reader.join();
    } catch (const std::system_error& error) {
        return HRESULT_FROM_WIN32(error.code().value());
    }
    owned = SUCCEEDED(status) && equal(feature, own::advertisedFeature) &&
        equal(component, own::advertisedComponent) && publishedProductCode(product);
    return status;
}

HRESULT shortcutAdvertisement(IStream* stream, bool& advertised) {
    // MS-SHLLINK sections 2.1 and 2.1.1 place LinkFlags at byte 20.
    struct Header { DWORD size; GUID clsid; DWORD flags; } header{};
    static_assert(sizeof(Header) == 24);
    ULONG read = 0;
    const auto status = stream->Read(&header, sizeof(header), &read);
    if (FAILED(status)) return status;
    if (read != sizeof(header) || header.size != 0x4c || header.clsid != CLSID_ShellLink)
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    advertised = (header.flags & SLDF_HAS_DARWINID) != 0;
    return stream->Seek(LARGE_INTEGER{}, STREAM_SEEK_SET, nullptr);
}

void shortcut(Report& report, const Text& path, const Text& program) {
    const auto name = path.substr(path.find_last_of(L'\\') + 1);
    const bool expected = equal(name, own::shortcut);
    Report discovery(true, false); // Third-party links are ordinary entries.
    std::vector<File> pins;
    const auto access = FILE_READ_ATTRIBUTES | FILE_READ_DATA;
    if (!plainFile(expected ? report : discovery, path, pins, access, FILE_SHARE_READ)) return;
    Com<IStream> stream;
    auto status = shortcutStream(pins.back(), stream);
    bool advertised = false;
    if (SUCCEEDED(status)) status = shortcutAdvertisement(*stream.address(), advertised);
    if (FAILED(status)) {
        if (expected) report.failure(path, L"Shell Link Header", static_cast<DWORD>(status));
        return;
    }
    if (advertised) {
        bool owned = false;
        status = advertisedShortcut(path, owned);
        if (FAILED(status) && expected)
            report.failure(path, L"MsiGetShortcutTarget", static_cast<DWORD>(status));
        if (!owned) return;
    } else {
        Com<IShellLinkW> link;
        status = CoCreateInstance(CLSID_ShellLink, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(link.address()));
        Com<IPersistStream> persist;
        if (SUCCEEDED(status)) status = link->QueryInterface(IID_PPV_ARGS(persist.address()));
        if (SUCCEEDED(status)) status = persist->Load(*stream.address());
        if (FAILED(status)) {
            if (expected) report.failure(path, L"IPersistStream / IShellLink", static_cast<DWORD>(status));
            return;
        }
        wchar_t target[32768]{};
        status = link->GetPath(target, ARRAYSIZE(target), nullptr, SLGP_RAWPATH);
        if (FAILED(status)) {
            if (expected) report.failure(path, L"IShellLink::GetPath", static_cast<DWORD>(status));
            return;
        }
        wchar_t expanded[32768];
        const auto length = ExpandEnvironmentStringsW(target, expanded, ARRAYSIZE(expanded));
        // AppUserModelID groups shell items. A link with that property can
        // still launch an unrelated program. The MSI publishes the fixed
        // UI target without arguments.
        if (!length || length > ARRAYSIZE(expanded) || !equal(expanded, join(program, L"oink.exe"))) return;
        target[0] = L'\0';
        status = link->GetArguments(target, ARRAYSIZE(target));
        if (FAILED(status)) {
            if (expected) report.failure(path, L"IShellLink::GetArguments", static_cast<DWORD>(status));
            return;
        }
        if (*target) return;
    }
    if (report.dry) {
        report.line(Message::found, path);
        return;
    }

    auto removal = openVerifiedDeletion(report, path, pins.back());
    if (removal) eraseFileHandle(report, path, removal);
}
}

void cleanShortcuts(Report& report, const Text& directory, const Text& program) {
    if (directory.empty()) return;
    std::vector<File> pins;
    if (!pinPath(report, directory, pins)) return;
    WIN32_FIND_DATAW entry{};
    const auto search = FindFirstFileW((L"\\\\?\\" + directory + L"\\*").c_str(), &entry);
    if (search == INVALID_HANDLE_VALUE) {
        const auto error = GetLastError();
        if (!missing(error)) report.failure(directory, L"FindFirstFile(shortcuts)", error);
        return;
    }
    do {
        const Text name = entry.cFileName;
        if (name == L"." || name == L".." || (entry.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT)) continue;
        const auto path = join(directory, name);
        if (entry.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) cleanShortcuts(report, path, program);
        else if (name.size() > 4 && equal(name.substr(name.size() - 4), L".lnk")) shortcut(report, path, program);
    } while (FindNextFileW(search, &entry));
    const auto error = GetLastError();
    FindClose(search);
    if (error != ERROR_NO_MORE_FILES) report.failure(directory, L"FindNextFile(shortcuts)", error);
}

Report cleanup(bool dry, bool keep, const std::function<void(const wchar_t*)>& progress) {
    Report report(dry, keep);
    report.progress = progress;
    File instance;
    if (!dry) {
        File mutex(CreateMutexW(nullptr, FALSE, L"Global\\OinkCleanup"));
        if (!mutex) {
            report.failure(own::product, L"CreateMutex(OinkCleanup)", GetLastError());
            return report;
        }
        const auto status = WaitForSingleObject(mutex, 0);
        if (status != WAIT_OBJECT_0 && status != WAIT_ABANDONED) {
            report.failure(own::product, L"WaitForSingleObject(OinkCleanup)", status == WAIT_TIMEOUT ? ERROR_BUSY : GetLastError());
            return report;
        }
        instance = std::move(mutex);
    }
    struct Release {
        const File& mutex;
        ~Release() { if (mutex) ReleaseMutex(mutex); }
    } release{instance};
    const auto com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    if (FAILED(com)) report.failure(own::product, L"CoInitializeEx", static_cast<DWORD>(com));
    enablePrivilege(report, SE_BACKUP_NAME);
    enablePrivilege(report, SE_RESTORE_NAME);
    enablePrivilege(report, SE_DEBUG_NAME);
    const auto programFiles = folder(FOLDERID_ProgramFiles);
    const auto data = folder(FOLDERID_ProgramData);
    if (programFiles.empty() || data.empty()) {
        report.failure(own::product, L"SHGetKnownFolderPath", ERROR_PATH_NOT_FOUND);
        if (SUCCEEDED(com)) CoUninitialize();
        return report;
    }
    const auto program = join(programFiles, own::product);
    report.phase(Message::installer);
    // Check before disarming any recovery service, including on the
    // confirmed second pass after the user has inspected the report.
    if (!installerIdle(report)) {
        report.installerBlocked = true;
        if (SUCCEEDED(com)) CoUninitialize();
        return report;
    }
    if (!cancelManualUpgradeRecovery(report, programFiles, false) && !report.dry) {
        if (SUCCEEDED(com)) CoUninitialize();
        return report;
    }
    if (!report.dry) cancelManualUpgradeRecovery(report, programFiles, true);
    report.phase(Message::tasks);
    oink_task_cleanup::remove(program, report.dry, taskLog, &report);
    report.phase(Message::service);
    if (!service(report, program) && !report.dry) {
        // Keep process images and product evidence intact on ambiguous ownership.
        if (SUCCEEDED(com)) CoUninitialize();
        return report;
    }
    report.phase(Message::processes);
    processes(report, program);
    report.phase(Message::integrations);
    if (!report.dry) withdrawEntrypoints(report, program);
    // The UI and its late reopens are gone. Run a fresh snapshot so its
    // browser may already be orphaned without losing the ownership proof.
    webViewProcesses(report);
    firewall(report, program);
    cleanShortcuts(report, folder(FOLDERID_CommonPrograms), program);
    cleanShortcuts(report, folder(FOLDERID_PublicDesktop), program);
    registryKey(report, HKEY_LOCAL_MACHINE, join(L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Authentication\\Credential Providers", own::provider));
    registryKey(report, HKEY_LOCAL_MACHINE, join(L"SOFTWARE\\Classes\\CLSID", own::provider));
    report.phase(Message::profiles);
    cleanProfiles(report, program);
    report.phase(Message::microphone);
    const auto mic = cleanMicrophone(report);
    report.phase(Message::installer);
    const auto installer = installerProducts(report, program);
    report.phase(Message::files);
    if (keep || !mic || !installer) {
        for (const auto* key : {L"UpdateBoot", L"MicrophoneRestartRequired"})
            registryKey(report, HKEY_LOCAL_MACHINE, join(own::machine, key));
        if (mic) registryKey(report, HKEY_LOCAL_MACHINE, join(own::machine, L"Microphone"));
        if (!keep) registryKey(report, HKEY_LOCAL_MACHINE, join(own::machine, L"Prelogin"));
        for (const auto* value : {L"InstallRoot", L"Build", L"DisplayVersion", L"DesktopShortcut", L"DesktopShortcutComponent"})
            registryValue(report, HKEY_LOCAL_MACHINE, own::machine, value);
        if (installer) registryValue(report, HKEY_LOCAL_MACHINE, own::machine, L"ProductCode");
    } else registryKey(report, HKEY_LOCAL_MACHINE, own::machine);
    registryKey(report, HKEY_LOCAL_MACHINE, own::rebootMarker);
    eraseTree(report, program);
    eraseTree(report, join(data, own::vault));
    eraseTree(report, join(data, own::micStage));
    eraseTree(report, join(data, own::micProgress));
    const auto productData = join(data, own::product);
    if (keep) eraseDataTree(report, join(productData, L"Prelogin"), {L"snapshot", L"snapshot.new", L"snapshot.old", L"snapshot.invalid"});
    eraseDataTree(report, productData, keep ? std::vector<Text>{L"Prelogin"} : std::vector<Text>{});
    cleanSetupRetirements(report, programFiles);
    cleanOldQuarantines(report, data);
    finishQuarantine(report);
    if (!dry) installerIdle(report);
    if (SUCCEEDED(com)) CoUninitialize();
    return report;
}
