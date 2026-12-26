#include "cleanup.h"

namespace {
Text registryPath(HKEY hive, const Text& path) {
    return (hive == HKEY_LOCAL_MACHINE ? L"HKLM\\" : hive == HKEY_USERS ? L"HKU\\" : L"") + path;
}
}

LONG openRegistry(HKEY root, const Text& path, REGSAM access, Key& key, bool* finalLink) {
    // Open one segment at a time so an offline profile's registry links do
    // not redirect an elevated delete into a different hive.
    if (path.empty()) return RegOpenKeyExW(root, L"", 0, access, key.address());
    std::vector<Key> parents;
    size_t offset = 0;
    for (;;) {
        const auto end = path.find(L'\\', offset);
        const bool last = end == Text::npos;
        const auto part = path.substr(offset, last ? end : end - offset);
        if (part.empty()) return ERROR_INVALID_NAME;
        Key next;
        const auto status = RegOpenKeyExW(root, part.c_str(), REG_OPTION_OPEN_LINK,
            (last ? access : KEY_READ) | KEY_QUERY_VALUE | KEY_WOW64_64KEY, next.address());
        if (status != ERROR_SUCCESS) return status;
        DWORD type = 0;
        const bool link = !RegQueryValueExW(next, L"SymbolicLinkValue", nullptr, &type, nullptr, nullptr) && type == REG_LINK;
        if (link && (!last || !finalLink)) return ERROR_INVALID_DATA;
        if (last) {
            if (finalLink) *finalLink = link;
            *key.address() = *next.address();
            *next.address() = nullptr;
            return ERROR_SUCCESS;
        }
        root = next;
        parents.push_back(std::move(next));
        offset = end + 1;
    }
}

Text registryString(HKEY root, const Text& path, const wchar_t* name) {
    Key key;
    if (openRegistry(root, path, KEY_QUERY_VALUE, key) != ERROR_SUCCESS) return {};
    DWORD bytes = 0, type = 0;
    if (RegQueryValueExW(key, name, nullptr, &type, nullptr, &bytes) != ERROR_SUCCESS ||
        (type != REG_SZ && type != REG_EXPAND_SZ) || bytes < sizeof(wchar_t) ||
        bytes % sizeof(wchar_t) || bytes > 65536) return {};
    Text value(bytes / sizeof(wchar_t), L'\0');
    if (RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<BYTE*>(value.data()), &bytes) != ERROR_SUCCESS)
        return {};
    value.erase(std::find(value.begin(), value.end(), L'\0'), value.end());
    return value;
}

std::vector<Text> registryNames(Report& report, HKEY root, const Text& path, bool values) {
    std::vector<Text> names;
    Key key;
    const auto opened = openRegistry(root, path, KEY_READ, key);
    if (opened != ERROR_SUCCESS) {
        if (!missing(opened)) report.failure(registryPath(root, path), L"RegOpenKeyEx", opened);
        return names;
    }
    std::vector<wchar_t> buffer(values ? 16384 : 256);
    for (DWORD index = 0;; ++index) {
        DWORD length = static_cast<DWORD>(buffer.size());
        const auto status = values ? RegEnumValueW(key, index, buffer.data(), &length, nullptr, nullptr, nullptr, nullptr) :
            RegEnumKeyExW(key, index, buffer.data(), &length, nullptr, nullptr, nullptr, nullptr);
        if (status == ERROR_NO_MORE_ITEMS) break;
        if (status != ERROR_SUCCESS) {
            report.failure(registryPath(root, path), values ? L"RegEnumValue" : L"RegEnumKeyEx", status);
            break;
        }
        names.emplace_back(buffer.data(), length);
    }
    return names;
}

void registryValue(Report& report, HKEY root, const Text& path, const Text& name) {
    const auto object = registryPath(root, join(path, name));
    Key key;
    auto status = openRegistry(root, path, KEY_QUERY_VALUE | (report.dry ? 0 : KEY_SET_VALUE), key);
    if (status == ERROR_SUCCESS) status = RegQueryValueExW(key, name.c_str(), nullptr, nullptr, nullptr, nullptr);
    if (status != ERROR_SUCCESS) {
        if (!missing(status)) report.failure(object, L"RegQueryValueEx", status);
    } else if (report.dry) report.line(Message::found, object);
    else result(report, object, L"RegDeleteValue", RegDeleteValueW(key, name.c_str()));
}

namespace {
void eraseRegistryKey(Report& report, HKEY root, const Text& path, const Text& object) {
    Key key;
    bool link = false;
    const auto opened = openRegistry(root, path, KEY_READ | (report.dry ? 0 : DELETE), key, &link);
    if (opened != ERROR_SUCCESS) {
        if (!missing(opened)) report.failure(object, L"RegOpenKeyEx", opened);
        return;
    }
    if (report.dry) {
        report.line(Message::found, object);
        return;
    }
    const auto before = report.errors;
    if (!link) {
        for (const auto& child : registryNames(report, key, L""))
            eraseRegistryKey(report, key, child, join(object, child));
    }
    if (report.errors != before) return;
    // RegDeleteKeyEx re-resolves a path. NtDeleteKey (the user-mode name
    // documented for ZwDeleteKey) deletes the same validated key handle
    // even if a user races to substitute a registry symbolic link.
    using Delete = LONG(NTAPI*)(HANDLE);
    const auto remove = reinterpret_cast<Delete>(reinterpret_cast<void*>(
        GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtDeleteKey")));
    if (!remove) report.failure(object, L"GetProcAddress(NtDeleteKey)", ERROR_PROC_NOT_FOUND);
    else {
        const auto status = remove(key);
        if (status >= 0) report.line(Message::removed, object);
        else report.failure(object, L"NtDeleteKey (NTSTATUS)", static_cast<DWORD>(status));
    }
}
}

void registryKey(Report& report, HKEY root, const Text& path) {
    eraseRegistryKey(report, root, path, registryPath(root, path));
}

bool enablePrivilege(Report& report, const wchar_t* name) {
    HANDLE raw = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &raw)) {
        report.failure(name, L"OpenProcessToken", GetLastError());
        return false;
    }
    File token(raw);
    TOKEN_PRIVILEGES privileges{};
    privileges.PrivilegeCount = 1;
    privileges.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
    if (!LookupPrivilegeValueW(nullptr, name, &privileges.Privileges[0].Luid)) {
        report.failure(name, L"LookupPrivilegeValue", GetLastError());
        return false;
    }
    const bool adjusted = AdjustTokenPrivileges(token, FALSE, &privileges, 0, nullptr, nullptr) != FALSE;
    const auto status = GetLastError();
    if (!adjusted || status != ERROR_SUCCESS) {
        report.failure(name, L"AdjustTokenPrivileges", status);
        return false;
    }
    return true;
}
