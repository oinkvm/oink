#pragma once
// Elevated recovery is confined to the fixed product tree. Seal each directory
// through a no-delete-share, no-reparse handle before inspecting its children;
// never recurse through a caller's path or trust records after widening an ACL.
#include "RecoveryPlan.h"
#include "RecoveryTree.h"
#include "../../tools/oink-cleanup/TaskCleanup.h"
#include "MaintenanceCleanup.h"

namespace recovery {
inline int failure_code = 29;
inline bool privilege(const wchar_t* name) {
    HANDLE token = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &token)) return false;
    TOKEN_PRIVILEGES value{}; value.PrivilegeCount = 1;
    bool ok = LookupPrivilegeValueW(nullptr, name, &value.Privileges[0].Luid) != FALSE;
    value.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
    SetLastError(ERROR_SUCCESS);
    ok = ok && AdjustTokenPrivileges(token, FALSE, &value, 0, nullptr, nullptr) && GetLastError() == ERROR_SUCCESS;
    CloseHandle(token);
    return ok;
}
inline bool set_acl(HANDLE handle, const wchar_t* text) {
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(text, SDDL_REVISION_1, &descriptor, nullptr)) return false;
    PSID owner = nullptr, group = nullptr; PACL acl = nullptr; BOOL present = FALSE, defaulted = FALSE;
    bool ok = GetSecurityDescriptorOwner(descriptor, &owner, &defaulted) &&
        GetSecurityDescriptorGroup(descriptor, &group, &defaulted) &&
        GetSecurityDescriptorDacl(descriptor, &present, &acl, &defaulted) && present && acl &&
        SetSecurityInfo(handle, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION |
            PROTECTED_DACL_SECURITY_INFORMATION, owner, group, acl, nullptr) == ERROR_SUCCESS;
    LocalFree(descriptor);
    return ok;
}
inline bool transaction_image(const std::wstring& image) {
    const auto prefix = maintenance::directory() + L"\\transactions\\";
    constexpr auto suffix = L"\\worker.exe";
    return image.size() == prefix.size() + 32 + wcslen(suffix) &&
        _wcsnicmp(image.c_str(), prefix.c_str(), prefix.size()) == 0 &&
        admission::hex(maintenance::narrow(image.substr(prefix.size(), 32)), 32) &&
        _wcsicmp(image.c_str() + prefix.size() + 32, suffix) == 0;
}
inline bool workers(bool stop, bool& alive) {
    alive = false;
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot == INVALID_HANDLE_VALUE) return false;
    PROCESSENTRY32W entry{sizeof(entry)};
    BOOL more = Process32FirstW(snapshot, &entry); bool ok = true;
    while (more) {
        HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID);
        if (process) {
            if (WaitForSingleObject(process, 0) == WAIT_TIMEOUT && maintenance::system_process(process) && transaction_image(maintenance::image(process))) {
                alive = true;
                if (stop) {
                    // Reopen only the same creation object; PID reuse cannot
                    // turn cleanup into termination of an unrelated process.
                    HANDLE terminate = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID);
                    ok = terminate && maintenance::image(terminate) == maintenance::image(process) &&
                        WaitForSingleObject(process, 0) == WAIT_TIMEOUT && TerminateProcess(terminate, ERROR_CANCELLED) &&
                        WaitForSingleObject(terminate, INFINITE) == WAIT_OBJECT_0;
                    if (terminate) CloseHandle(terminate);
                }
            }
            CloseHandle(process);
        }
        if (!ok) break;
        more = Process32NextW(snapshot, &entry);
    }
    if (ok && !more && GetLastError() != ERROR_NO_MORE_FILES) ok = false;
    CloseHandle(snapshot); return ok;
}
inline bool reset_tasks(MSIHANDLE install) {
    const HRESULT initialized = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    if (FAILED(initialized) && initialized != RPC_E_CHANGED_MODE) {
        diagnostic(install, L"Task cleanup could not initialize COM; HRESULT=" + std::to_wstring(initialized));
        return false;
    }
    struct Context { MSIHANDLE install; bool succeeded; } context{install, true};
    const auto report = [](void* opaque, oink_task_cleanup::Event event, const wchar_t* object,
                           const wchar_t* operation, DWORD code) {
        auto& state = *static_cast<Context*>(opaque);
        if (event == oink_task_cleanup::Event::found) return;
        if (event == oink_task_cleanup::Event::failed) state.succeeded = false;
        diagnostic(state.install, std::wstring(L"Task cleanup: ") + operation + L"; object=" + object +
            L"; Windows code=" + std::to_wstring(code));
    };
    const auto program = root();
    if (program.empty()) {
        diagnostic(install, L"Task cleanup could not resolve the fixed Program Files product path.");
        context.succeeded = false;
    } else {
        oink_task_cleanup::remove(program, false, report, &context);
    }
    if (SUCCEEDED(initialized)) CoUninitialize();
    return context.succeeded;
}

struct Tree {
    bool widened = false;
    unsigned checked = 0;
    MSIHANDLE install;
    bool visit(const std::wstring& path, bool maintenance_tree, bool top = false) {
        HANDLE handle = CreateFileW(path.c_str(), READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_DATA | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, nullptr, OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
        if (handle == INVALID_HANDLE_VALUE) {
            const auto error = GetLastError();
            diagnostic(install, L"Cannot open recovery object: " + path + L"; Windows error=" + std::to_wstring(error));
            return false;
        }
        BY_HANDLE_FILE_INFORMATION info{};
        bool ok = GetFileInformationByHandle(handle, &info) && !(info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
            ((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) || info.nNumberOfLinks == 1) && opened_as(handle, path);
        if (!ok) {
            diagnostic(install, L"Recovery refused redirected, multiply-linked or noncanonical path: " + path);
            CloseHandle(handle); return false;
        }
        ++checked;
        const bool safe = protected_handle(handle);
        widened = widened || !safe;
        if (!safe) diagnostic(install, L"Recovery discards untrusted maintenance state after repairing: " + path);
        const auto acl = maintenance_tree && !top ? private_acl : top ? public_acl : product_acl;
        // Also give existing maintenance roots Users list/read, without inheriting
        // that grant into SYSTEM-only staging trees (Explorer's Continue trap).
        ok = set_acl(handle, acl);
        if (ok && (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY)) {
            WIN32_FIND_DATAW entry{};
            HANDLE search = FindFirstFileW((path + L"\\*").c_str(), &entry);
            if (search == INVALID_HANDLE_VALUE) ok = GetLastError() == ERROR_FILE_NOT_FOUND;
            else {
                do {
                    if (wcscmp(entry.cFileName, L".") == 0 || wcscmp(entry.cFileName, L"..") == 0) continue;
                    if (!literal_entry(entry.cFileName)) {
                        diagnostic(install, L"Recovery refused ambiguous Win32 entry: " + path + L"\\" + entry.cFileName);
                        ok = false; break;
                    }
                    const auto child = path + L"\\" + entry.cFileName;
                    if (_wcsicmp(child.c_str(), maintenance::lock_path().c_str()) == 0) continue;
                    const bool is_maintenance = _wcsicmp(child.c_str(), maintenance::directory().c_str()) == 0;
                    if (!visit(child, maintenance_tree || is_maintenance, is_maintenance)) { ok = false; break; }
                } while (FindNextFileW(search, &entry));
                if (ok && GetLastError() != ERROR_NO_MORE_FILES) ok = false;
                FindClose(search);
            }
        }
        CloseHandle(handle); return ok;
    }
};

struct Parents {
    std::vector<HANDLE> handles;
    ~Parents() { for (auto handle : handles) CloseHandle(handle); }
};
inline bool pin_ancestors(MSIHANDLE install, Parents& parents, bool approved = false,
                          std::wstring* question = nullptr) {
    const auto directory = root();
    if (directory.size() < 4 || directory[1] != L':' || directory[2] != L'\\') {
        failure_code = 3;
        diagnostic(install, L"Cannot pin install ancestors: " + directory + L"; Windows error=" + std::to_wstring(ERROR_INVALID_NAME));
        return false;
    }
    size_t end = 3;
    for (;;) {
        const auto parent = directory.substr(0, end);
        Boundary pinned;
        // A Yes only covers an observed owner/DACL issue. Opening, pinning,
        // canonical name and reparse checks stay mandatory in every action.
        failure_code = 26;
        if (!pinned.check_parent(parent, approved, question, [&](HANDLE file, bool& loose) {
                const bool ok = protected_handle(file, end == 3, &loose);
                if (!ok) diagnostic(install, L"Oink setup check 26: " + parent + (loose ? L"; loose permissions" : L"; unverifiable"));
                return ok;
            })) {
            const auto error = GetLastError();
            diagnostic(install, L"Cannot pin install ancestor: " + parent + L"; Windows error=" + std::to_wstring(error));
            return false;
        }
        parents.handles.push_back(pinned.handle);
        pinned.handle = INVALID_HANDLE_VALUE;
        end = directory.find(L'\\', end == 3 ? end : end + 1);
        if (end == std::wstring::npos) break;
    }
    return true;
}

inline bool current_boot(const std::wstring& tx) {
    // Same volatile key as worker.rs::boot_changed. No timestamps or
    // elapsed-time heuristics, including for rollback_awaiting_reboot.
    const auto key = L"Software\\Oink\\UpdateBoot\\" + tx;
    HKEY marker = nullptr;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, key.c_str(), 0, KEY_READ | KEY_WOW64_64KEY, &marker) != ERROR_SUCCESS)
        return false;
    RegCloseKey(marker);
    return true;
}

// Either the automatic broker or the transaction's boot task can relaunch
// the worker. Neither is used as authority to execute anything from the MSI.
inline bool automatic_recovery(const std::wstring& tx, const std::wstring& worker) {
    namespace task = oink_task_cleanup::detail;
    const task::Service manager{OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT)};
    const task::Service broker{manager.handle ? OpenServiceW(manager.handle, ID_SERVICE, SERVICE_QUERY_CONFIG) : nullptr};
    std::vector<BYTE> buffer(8192);
    auto config = reinterpret_cast<QUERY_SERVICE_CONFIGW*>(buffer.data());
    DWORD needed = 0;
    const auto image = root() + L"\\" ID_SERVICE_EXE;
    if (broker.handle && QueryServiceConfigW(broker.handle, config, static_cast<DWORD>(buffer.size()), &needed) &&
        config->dwStartType == SERVICE_AUTO_START && config->dwServiceType == SERVICE_WIN32_OWN_PROCESS &&
        config->lpServiceStartName && !_wcsicmp(config->lpServiceStartName, L"LocalSystem") &&
        config->lpBinaryPathName && task::equal(config->lpBinaryPathName, L"\"" + image + L"\"") &&
        !maintenance::absent(image) && protected_path(image)) return true;

    const HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    if (FAILED(hr) && hr != RPC_E_CHANGED_MODE) return false;
    struct Apartment { HRESULT status; ~Apartment() { if (SUCCEEDED(status)) CoUninitialize(); } } apartment{hr};
    task::Com<ITaskService> service;
    task::Com<ITaskFolder> folder;
    task::Com<IRegisteredTask> registered;
    task::Com<ITaskDefinition> definition;
    task::Com<IActionCollection> actions;
    task::Com<IAction> action;
    task::Com<IExecAction> execute;
    task::String path(L"\\"), name((task::prefix + tx).c_str()), command, arguments;
    VARIANT empty{};
    VARIANT_BOOL enabled = VARIANT_FALSE;
    return path.handle && name.handle &&
        SUCCEEDED(CoCreateInstance(__uuidof(TaskScheduler), nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&service.handle))) &&
        SUCCEEDED(service->Connect(empty, empty, empty, empty)) && SUCCEEDED(service->GetFolder(path.handle, &folder.handle)) &&
        SUCCEEDED(folder->GetTask(name.handle, &registered.handle)) && SUCCEEDED(registered->get_Enabled(&enabled)) && enabled &&
        SUCCEEDED(registered->get_Definition(&definition.handle)) && SUCCEEDED(definition->get_Actions(&actions.handle)) &&
        SUCCEEDED(actions->get_Item(1, &action.handle)) && SUCCEEDED(action->QueryInterface(IID_PPV_ARGS(&execute.handle))) &&
        SUCCEEDED(execute->get_Path(&command.handle)) && task::equal(command.text(), worker) &&
        SUCCEEDED(execute->get_Arguments(&arguments.handle)) && arguments.text() == tx;
}

inline bool recovery_files(const admission::Object& journal, const std::wstring& tx) {
    const auto transactions = maintenance::directory() + L"\\transactions";
    const auto directory = transactions + L"\\" + tx;
    Boundary parent, transaction;
    if (!protected_path(root()) || !protected_path(maintenance::directory()) ||
        !parent.pin(transactions, true) || !protected_handle(parent.handle) ||
        !transaction.pin(directory, true) || !protected_handle(transaction.handle)) return false;
    const auto path = directory + L"\\plan.json";
    using oink_task_cleanup::detail::File;
    File file(CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    LARGE_INTEGER size{};
    if (file.handle == INVALID_HANDLE_VALUE || !protected_handle(file.handle) || !opened_as(file.handle, path) ||
        !GetFileSizeEx(file.handle, &size) || size.QuadPart <= 0 || size.QuadPart > 1024 * 1024) return false;
    std::string bytes(static_cast<size_t>(size.QuadPart), '\0');
    DWORD count = 0;
    RecoveryPlan plan;
    if (!ReadFile(file.handle, bytes.data(), static_cast<DWORD>(bytes.size()), &count, nullptr) ||
        count != bytes.size() || !read_plan(bytes, journal, plan)) return false;
    const auto validate = [](HANDLE handle) { return protected_handle(handle); };
    const auto worker = directory + L"\\worker.exe";
    if (!matches_payload(worker, plan.worker, 0, validate) || !automatic_recovery(tx, worker)) return false;
    const auto hash = admission::get(journal, "packageSha256");
    // Legacy workers staged candidate.msi inside the transaction. New workers
    // pin a release-named MSI under cache/<build> before publishing the plan.
    const auto legacy = directory + L"\\candidate.msi";
    if (!maintenance::absent(legacy)) return matches_payload(legacy, hash, plan.length, validate);
    uint64_t old_build = 0;
    if (!admission::unsigned_value(journal, "oldBuild", old_build) || old_build < 308000) return false;
    const auto cache = maintenance::directory() + L"\\cache";
    const auto build = cache + L"\\" + maintenance::wide(journal.at("newBuild").text);
    Boundary cached, release;
    return cached.pin(cache, true) && protected_handle(cached.handle) &&
        release.pin(build, true) && protected_handle(release.handle) &&
        matches_payload(build + L"\\Oink-" + maintenance::wide(plan.version) + L"-windows-x64.msi", hash, plan.length, validate);
}

inline bool can_supersede_journal(MSIHANDLE install) {
    const auto path = maintenance::directory() + L"\\pending.json";
    if (maintenance::absent(path)) return true;
    admission::Object journal;
    const bool parsed = maintenance::read_record(path, journal, true);
    if (parsed && terminal_journal(journal)) return true;
    bool alive = false;
    if (!workers(false, alive)) { failure_code = 32; return false; }
    if (alive) { failure_code = 35; return false; }
    if (parsed && replaceable_journal(journal)) return true;
    if (parsed && valid_journal(journal)) {
        const auto tx = maintenance::wide(admission::get(journal, "transaction"));
        const bool armed = current_boot(tx);
        if (wait_for_reboot(journal, armed, armed && recovery_files(journal, tx))) {
            failure_code = 47;
            diagnostic(install, L"Preserving armed recovery through the next restart: " + path);
            return false;
        }
    }
    diagnostic(install, L"Idle update has no usable recovery armed for this boot; setup can supersede " + path);
    return true;
}

// Refuse a competing MSI before StopServices can interrupt a real transaction.
// A free lock authorizes no record: cleanup/admission happen only after the old
// reader has stopped. Pre-commit held-lock admission retains the exact
// SYSTEM/package tuple. A protected terminal journal has no remaining install.
inline bool live_guard(MSIHANDLE install, const std::string& code, const std::string& hash,
                       const std::string& remove, const std::string& remove_hash, bool system_caller, bool& worker, bool approved) {
    worker = false;
    failure_code = 5;
    Parents parents;
    if (!pin_ancestors(install, parents, approved)) return false;
    failure_code = 27;
    if (!privilege(SE_BACKUP_NAME) || !privilege(SE_RESTORE_NAME)) return false;
    if (cleanup::absent(root())) return true;
    Boundary product, maintenance_root;
    failure_code = 4;
    if (!product.pin(root(), true)) { diagnostic(install, L"Recovery refused redirected/inaccessible product root: " + root()); return false; }
    failure_code = 5;
    if (cleanup::absent(maintenance::directory())) return true;
    if (!maintenance_root.pin(maintenance::directory(), true)) {
        diagnostic(install, L"Recovery refused redirected/inaccessible maintenance root: " + maintenance::directory()); return false;
    }
    failure_code = 28;
    HANDLE lock = CreateFileW(maintenance::lock_path().c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
        OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    if (lock != INVALID_HANDLE_VALUE) {
        const bool ok = maintenance::lock_handle(lock);
        if (!ok) diagnostic(install, L"Recovery refused redirected/multiply-linked maintenance lock: " + maintenance::lock_path());
        const bool admitted = ok && can_supersede_journal(install);
        CloseHandle(lock); return admitted;
    }
    const DWORD error = GetLastError();
    if (error == ERROR_FILE_NOT_FOUND) return can_supersede_journal(install);
    if (error != ERROR_SHARING_VIOLATION) {
        diagnostic(install, L"Recovery could not inspect maintenance lock: " + maintenance::lock_path() + L", error=" + std::to_wstring(error)); return false;
    }
    failure_code = 6;
    diagnostic(install, L"Maintenance lock held: " + maintenance::lock_path() + L"; Windows error=" + std::to_wstring(error));
    admission::Object record;
    // A legacy service can repeatedly inherit this lock into an already
    // committed worker which immediately rejects its rewritten plan. Stopping
    // that service ends the restart loop; it does not interrupt a live install.
    // No record or process is discarded here while a lock owner remains alive.
    if (!protected_path(root())) { failure_code = 4; return false; }
    if (!protected_path(maintenance::directory())) { failure_code = 5; return false; }
    if (maintenance::read_record(maintenance::directory() + L"\\pending.json", record, true) && terminal_journal(record)) {
        diagnostic(install, L"Completed transaction permits stopping the legacy service before stale-state recovery."); return true;
    }
    if (!system_caller) {
        diagnostic(install, L"Live maintenance lock refused a competing non-SYSTEM MSI.");
        return false;
    }
    if (!maintenance::read_record(maintenance::directory() + L"\\msi-authorization.json", record) || !admission::worker_shape(record)) {
        failure_code = 36; return false;
    }
    if (!admission::matches(record, code, hash, remove, remove_hash)) {
        failure_code = 37; return false;
    }
    diagnostic(install, L"Live transaction admitted the exact SYSTEM MSI tuple.");
    worker = true;
    return true;
}

inline std::wstring archive_name(const std::wstring& nonce) {
    if (nonce.size() != 36 || admission::guid(maintenance::narrow(nonce)) != maintenance::narrow(nonce)) return {};
    return L"superseded-" + nonce;
}

struct TransferLog {
    MSIHANDLE install;
    const wchar_t* action;
    bool operator()(const wchar_t* step, const std::wstring& path, DWORD error) const {
        diagnostic(install, std::wstring(L"Interrupted update ") + action + L": " + step +
            L"; path=" + path + L"; Windows error=" + std::to_wstring(error));
        return false;
    }
    bool pin(Boundary& object, const std::wstring& path) const {
        if (!object.pin(path, true)) return (*this)(L"pin directory", path, GetLastError());
        return protected_handle(object.handle) || (*this)(L"verify directory ACL", path, ERROR_ACCESS_DENIED);
    }
};

// MSI schedules this before the deferred move. A rollback restores only
// this MSI's private archive, before StopServices restarts the old broker.
inline bool restore_update(MSIHANDLE install, const std::wstring& nonce, bool rollback, bool approved) {
    const TransferLog report{install, rollback ? L"restore" : L"commit"};
    const auto leaf = archive_name(nonce);
    const auto storage = maintenance::directory();
    if (leaf.empty()) return report(L"invalid archive name", storage, ERROR_INVALID_NAME);
    Parents parents;
    if (!pin_ancestors(install, parents, approved)) return false; // logs the failing ancestor
    Boundary product, maintenance_root, archive;
    if (!report.pin(product, root()) || !report.pin(maintenance_root, storage)) return false;
    const auto path = storage + L"\\" + leaf;
    if (maintenance::absent(path)) return true;
    if (!report.pin(archive, path)) return false;
    const auto lock_path = maintenance::lock_path();
    oink_task_cleanup::detail::File lock(CreateFileW(lock_path.c_str(), GENERIC_READ | GENERIC_WRITE,
        0, nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    if (lock.handle == INVALID_HANDLE_VALUE) return report(L"open lock", lock_path, GetLastError());
    if (!maintenance::lock_handle(lock.handle) || !protected_handle(lock.handle))
        return report(L"verify lock", lock_path, ERROR_ACCESS_DENIED);
    const auto pending = storage + L"\\pending.json";
    if (GetFileAttributesW(pending.c_str()) != INVALID_FILE_ATTRIBUTES)
        return report(L"refuse to replace journal", pending, ERROR_ALREADY_EXISTS);
    const auto error = GetLastError();
    if (error != ERROR_FILE_NOT_FOUND) return report(L"inspect journal", pending, error);
    if (!rollback) return reset_tasks(install);
    bool alive = false;
    if (!workers(false, alive)) return report(L"inspect workers", storage, GetLastError());
    if (alive) return report(L"worker still active", storage, ERROR_BUSY);
    if (!move_update(path, storage, archive, maintenance_root, report)) return false;
    CloseHandle(archive.handle);
    archive.handle = INVALID_HANDLE_VALUE;
    if (!RemoveDirectoryW(path.c_str())) return report(L"remove empty archive", path, GetLastError());
    diagnostic(install, L"Restored interrupted update from " + path);
    return true;
}

// Cleanup must run after StopServices but before old product removal: legacy
// readers deny delete sharing, and the old nested uninstall rejects stale state.
inline bool prepare(MSIHANDLE install, bool uninstall, const std::wstring& nonce, bool approved) {
    failure_code = 5;
    Parents parents;
    if (!pin_ancestors(install, parents, approved)) return false;
    failure_code = 27;
    if (!privilege(SE_RESTORE_NAME) || !privilege(SE_BACKUP_NAME)) return false;
    failure_code = 4;
    // Pin each boundary before looking up any child, even when its ACL is
    // untrusted. In particular never create a lock through a maintenance junction.
    if (cleanup::absent(root())) {
        // On an approved loose parent, never let a fresh product directory
        // inherit its ACL, even briefly before MSI applies PermissionEx.
        if (!approved) return true;
        if (!maintenance::ensure_directory(root(), product_acl)) return false;
    }
    Boundary product, maintenance_root;
    failure_code = 4;
    if (!product.pin(root(), true)) { diagnostic(install, L"Recovery refused redirected product root: " + root()); return false; }
    failure_code = 5;
    if (cleanup::absent(maintenance::directory())) {
        // Seal the existing product boundary before creating a new child.
        Tree seal{false, 0, install};
        if (!seal.visit(root(), false) || !maintenance::ensure_directory(maintenance::directory(), public_acl)) return false;
    }
    if (!maintenance_root.pin(maintenance::directory(), true)) { diagnostic(install, L"Recovery refused redirected maintenance root: " + maintenance::directory()); return false; }
    failure_code = 28;
    HANDLE lock = CreateFileW(maintenance::lock_path().c_str(), GENERIC_READ | GENERIC_WRITE | READ_CONTROL | WRITE_DAC | WRITE_OWNER, 0, nullptr,
        OPEN_ALWAYS, FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    if (lock == INVALID_HANDLE_VALUE) {
        // The normal authenticated worker admission handles a held lock. Never
        // alter ACLs, records or worker processes while a live owner holds it.
        return GetLastError() == ERROR_SHARING_VIOLATION;
    }
    Tree tree{false, 0, install};
    // Recheck under the lock after StopServices, before touching ACLs or recovery files.
    bool ok = maintenance::lock_handle(lock) && can_supersede_journal(install);
    if (ok) { failure_code = 33; ok = tree.visit(root(), false); }
    if (ok) {
        failure_code = 29;
        tree.widened = tree.widened || !protected_handle(lock);
        ok = set_acl(lock, private_acl);
    }
    bool alive = false;
    if (ok) { failure_code = 32; ok = workers(false, alive); }
    admission::Object journal;
    const bool parsed = !tree.widened && maintenance::read_record(maintenance::directory() + L"\\pending.json", journal, true);
    const bool terminal = parsed && terminal_journal(journal);
    if (ok && disposition(false, tree.widened, uninstall, alive, terminal) == Disposition::refuse) {
        failure_code = 35; diagnostic(install, L"Recovery refused: transaction worker still running without its lock."); ok = false;
    }
    if (ok && alive) { failure_code = 32; ok = workers(true, alive); }
    const auto storage = maintenance::directory();
    // RepairRequired also retains its transaction for a manual repair.
    const bool archive_update_needed = ok && !terminal && !maintenance::absent(storage + L"\\pending.json");
    // Keep the old scheduled recovery until commit. Its fixed worker path
    // disappears with the rename, and is restored with the journal on rollback.
    if (ok && (!archive_update_needed || tree.widened)) { failure_code = 30; ok = reset_tasks(install); }
    if (ok) diagnostic(install, L"Recovery restored owner/ACL on entries=" + std::to_wstring(tree.checked) +
        L", widened protection=" + std::to_wstring(tree.widened));
    if (ok) {
        failure_code = 31;
        std::wstring keep;
        if (archive_update_needed) {
            keep = archive_name(nonce);
            const auto archive = storage + L"\\" + keep;
            Boundary pinned;
            // Require a new, private sibling. Never restore executable or
            // authorization data that was writable before ACL repair.
            const TransferLog report{install, L"archive"};
            if (keep.empty()) ok = report(L"invalid archive name", storage, ERROR_INVALID_NAME);
            else if (!maintenance::ensure_directory(archive, private_acl, true))
                ok = report(L"create private directory", archive, GetLastError());
            else ok = report.pin(pinned, archive) &&
                move_update(storage, archive, maintenance_root, pinned, report, tree.widened);
            if (ok) diagnostic(install, L"Archived interrupted update in " + archive);
        }
        if (ok && tree.widened) ok = discard_contents(storage, ID_MAINTENANCE_LOCK, protected_path, keep);
        else if (ok && !archive_update_needed) {
            const auto transactions = storage + L"\\transactions";
            if (!cleanup::absent(transactions)) ok = discard_contents(transactions, L"", protected_path);
            for (const auto name : {L"pending.json", L"msi-authorization.json", L"startup-switching"}) {
                const auto path = storage + L"\\" + name;
                if (!cleanup::absent(path) && (!protected_path(path) || !DeleteFileW(path.c_str()))) ok = false;
            }
        }
        diagnostic(install, ok ? L"Recovery: free lock; stale state retired before old product removal." : L"Recovery: cleanup failed.");
    }
    CloseHandle(lock); return ok;
}
}
