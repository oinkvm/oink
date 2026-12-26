#pragma once
#include "UninstallCleanup.h"

namespace user_registration {

struct Key {
    HKEY value = nullptr;
    ~Key() { if (value) RegCloseKey(value); }
};

inline LONG open_one(HKEY parent, const std::wstring& name, REGSAM access, Key& key) {
    const LONG result = RegOpenKeyExW(parent, name.c_str(), REG_OPTION_OPEN_LINK, access | KEY_QUERY_VALUE, &key.value);
    if (result != ERROR_SUCCESS) return result;
    DWORD type = 0;
    const auto link = RegQueryValueExW(key.value, L"SymbolicLinkValue", nullptr, &type, nullptr, nullptr);
    return link == ERROR_SUCCESS && type == REG_LINK ? ERROR_ACCESS_DENIED : ERROR_SUCCESS;
}

inline LONG open(HKEY start, const std::wstring& path, REGSAM access, Key& output) {
    HKEY parent = start;
    Key previous;
    size_t offset = 0;
    for (;;) {
        const auto end = path.find(L'\\', offset);
        Key current;
        const auto result = open_one(parent, path.substr(offset, end == std::wstring::npos ? end : end - offset),
                                     end == std::wstring::npos ? access : KEY_ENUMERATE_SUB_KEYS, current);
        if (result != ERROR_SUCCESS) return result;
        if (end == std::wstring::npos) {
            output.value = current.value;
            current.value = nullptr;
            return ERROR_SUCCESS;
        }
        if (previous.value) RegCloseKey(previous.value);
        parent = previous.value = current.value;
        current.value = nullptr;
        offset = end + 1;
    }
}

inline void report_result(const cloud_cleanup::Report& report, const std::wstring& path, const wchar_t* operation, LONG result) {
    if (result != ERROR_SUCCESS && !cloud_cleanup::missing(result)) report(path, operation, result);
}

// Never recurse through a registry symbolic link. Delete the key through the
// specific parent that was opened without traversing any symbolic links.
inline bool erase_tree(HKEY parent, const std::wstring& name, const std::wstring& path, const cloud_cleanup::Report& report) {
    Key key;
    auto result = open_one(parent, name, KEY_ENUMERATE_SUB_KEYS | DELETE, key);
    if (result != ERROR_SUCCESS) {
        report_result(report, path, L"open owned registry key", result);
        return cloud_cleanup::missing(result);
    }
    bool ok = true;
    for (DWORD index = 0;;) {
        wchar_t child[256];
        DWORD size = static_cast<DWORD>(std::size(child));
        result = RegEnumKeyExW(key.value, index, child, &size, nullptr, nullptr, nullptr, nullptr);
        if (result == ERROR_NO_MORE_ITEMS) break;
        if (result != ERROR_SUCCESS) return cloud_cleanup::failed(report, path, L"enumerate owned registry key", result);
        if (!erase_tree(key.value, child, path + L"\\" + child, report)) { ++index; ok = false; }
    }
    if (!ok) return false;
    result = RegDeleteKeyExW(parent, name.c_str(), KEY_WOW64_64KEY, 0);
    report_result(report, path, L"delete owned registry key", result);
    return result == ERROR_SUCCESS || cloud_cleanup::missing(result);
}

inline void remove_at(HKEY hive, const std::wstring& path, const cloud_cleanup::Report& report) {
    const auto slash = path.find_last_of(L'\\');
    Key parent;
    const auto result = open(hive, path.substr(0, slash), KEY_ENUMERATE_SUB_KEYS, parent);
    if (result == ERROR_SUCCESS) erase_tree(parent.value, path.substr(slash + 1), path, report);
    else report_result(report, path, L"open registry parent", result);
}

inline void classes(HKEY hive, const std::wstring& prefix, const cloud_cleanup::Report& report) {
    for (const auto path : {L"Directory\\Background\\shell\\OinkPasteAsFile", L"Directory\\shell\\OinkPasteAsFile",
                            L"*\\shell\\OinkPasteAsFile", L"CLSID\\{87D83265-289B-446D-A5F9-E4B9DA83A875}"})
        remove_at(hive, prefix + path, report);
}

inline void login(HKEY hive, const std::wstring& expected, const cloud_cleanup::Report& report) {
    const std::wstring run_path = L"Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    Key run;
    LONG result = open(hive, run_path, KEY_SET_VALUE, run);
    if (result == ERROR_SUCCESS) {
        wchar_t command[32768];
        DWORD bytes = sizeof(command), type = 0;
        result = RegQueryValueExW(run.value, ID_RUN_VALUE, nullptr, &type, reinterpret_cast<BYTE*>(command), &bytes);
        if (result == ERROR_SUCCESS) {
            if (expected.empty() || type != REG_SZ || bytes != (expected.size() + 1) * sizeof(wchar_t) ||
                command[bytes / sizeof(wchar_t) - 1] != 0 || _wcsicmp(command, expected.c_str()) != 0) {
                report(run_path + L"\\" ID_RUN_VALUE, L"preserve a different login command", ERROR_INVALID_DATA);
                return;
            }
            result = RegDeleteValueW(run.value, ID_RUN_VALUE);
        }
    }
    report_result(report, run_path, L"remove Oink Run value", result);
    if (result != ERROR_SUCCESS && !cloud_cleanup::missing(result)) return;
    const std::wstring approval = L"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
    Key approved;
    result = open(hive, approval, KEY_SET_VALUE, approved);
    if (result == ERROR_SUCCESS) result = RegDeleteValueW(approved.value, ID_RUN_VALUE);
    report_result(report, approval, L"remove Oink StartupApproved value", result);
}

inline bool mounted_source(const std::wstring& name, HANDLE expected) {
    // Windows' documented hive list identifies the actual file opened by the
    // registry manager. A deterministic mount can survive process interruption:
    // adopt it only if it is backed by this exact profile file's NT path.
    wchar_t actual[32768], backing[32768];
    const DWORD count = GetFinalPathNameByHandleW(expected, actual, static_cast<DWORD>(std::size(actual)), VOLUME_NAME_NT);
    if (!count || count >= std::size(actual)) return false;
    const auto mount = L"\\REGISTRY\\USER\\" + name;
    DWORD size = sizeof(backing);
    return RegGetValueW(HKEY_LOCAL_MACHINE, L"SYSTEM\\CurrentControlSet\\Control\\hivelist",
        mount.c_str(), RRF_RT_REG_SZ, nullptr, backing, &size) == ERROR_SUCCESS && _wcsicmp(actual, backing) == 0;
}

template<class Visit>
void hive(const std::wstring& sid, bool use_loaded, const std::wstring& path, Visit visit, const cloud_cleanup::Report& report) {
    if (use_loaded) {
        Key loaded;
        const auto opened = open_one(HKEY_USERS, sid, KEY_READ, loaded);
        if (opened == ERROR_SUCCESS) { visit(loaded.value); return; }
        if (!cloud_cleanup::missing(opened)) { report_result(report, sid, L"open loaded user hive", opened); return; }
    }
    cloud_cleanup::Handles pins;
    if (!uninstall::parents(path, pins, report)) return;
    // A logged-in profile's Classes keys are in SID_Classes (UsrClass.dat).
    // On 22H2 RegLoadKey rejects even a read-only data handle to the source.
    // Inspect via an attributes-only handle while pinning the ancestors, then
    // check the actual mounted backing file and re-open the original entry
    // without following links before editing an offline hive.
    uninstall::File source(path, FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE);
    if (source.handle == INVALID_HANDLE_VALUE) { report_result(report, path, L"open offline hive file", GetLastError()); return; }
    if (!uninstall::safe(path, source.handle, false, report)) return;
    const auto name = L"Oink-Uninstall-" + sid;
    const auto result = RegLoadKeyW(HKEY_USERS, name.c_str(), path.c_str());
    if (!mounted_source(name, source.handle)) {
        if (result == ERROR_SUCCESS) report_result(report, path, L"unmount unexpected offline hive", RegUnLoadKeyW(HKEY_USERS, name.c_str()));
        // Windows may have loaded the user's hive since the first lookup.
        Key loaded;
        if (use_loaded && open_one(HKEY_USERS, sid, KEY_READ, loaded) == ERROR_SUCCESS) visit(loaded.value);
        else report(path, L"mount or verify offline hive", result == ERROR_SUCCESS ? ERROR_FILE_INVALID : result);
        return;
    }
    {
        uninstall::File current(path, FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE);
        if (current.handle == INVALID_HANDLE_VALUE || !uninstall::safe(path, current.handle, false, report) ||
            !uninstall::same_file(source.handle, current.handle)) {
            report(path, L"verify hive identity after mount", ERROR_FILE_INVALID);
        } else {
            Key mounted;
            const auto opened = open_one(HKEY_USERS, name, KEY_READ, mounted);
            if (opened == ERROR_SUCCESS) visit(mounted.value);
            else report_result(report, path, L"open mounted user hive", opened);
        }
    }
    report_result(report, path, L"unmount offline user hive", RegUnLoadKeyW(HKEY_USERS, name.c_str()));
}
}
