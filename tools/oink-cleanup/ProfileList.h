#pragma once
#include "CleanupOwnership.h"
#include <windows.h>
#include <sddl.h>
#include <functional>
#include <iterator>

namespace cleanup_profiles {
inline constexpr wchar_t registry_path[] = L"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList";
using Report = std::function<void(const std::wstring&, const wchar_t*, DWORD)>;

inline bool failed(const Report& report, const std::wstring& path, const wchar_t* operation, DWORD code) {
    if (report) report(path, operation, code);
    return false;
}

struct Key {
    HKEY value = nullptr;
    ~Key() { if (value) RegCloseKey(value); }
};

inline bool local_path(std::wstring_view path) {
    if (path.size() < 4 || cleanup_ownership::ascii_lower(path[0]) < L'a' ||
        cleanup_ownership::ascii_lower(path[0]) > L'z' || path[1] != L':' || path[2] != L'\\' ||
        path.find_first_of(L"/:*?", 2) != std::wstring_view::npos) return false;
    for (size_t start = 3;;) {
        const auto next = path.find(L'\\', start);
        const auto part = path.substr(start, next == std::wstring_view::npos ? next : next - start);
        if (part.empty() || part.back() == L'.' || part.back() == L' ') return false;
        if (next == std::wstring_view::npos) return true;
        start = next + 1;
    }
}

template<class Visit>
bool visit_keys(HKEY profiles, Visit visit, const Report& report) {
    std::vector<std::wstring> names;
    for (DWORD i = 0;; ++i) {
        wchar_t name[256]{};
        DWORD size = static_cast<DWORD>(std::size(name));
        const auto status = RegEnumKeyExW(profiles, i, name, &size, nullptr, nullptr, nullptr, nullptr);
        if (status == ERROR_NO_MORE_ITEMS) break;
        if (status != ERROR_SUCCESS) return failed(report, registry_path, L"RegEnumKeyEx(ProfileList)", status);
        names.emplace_back(name, size);
    }

    bool ok = true;
    for (const auto& profile : cleanup_ownership::profile_keys(names)) {
        PSID sid = nullptr;
        if (!ConvertStringSidToSidW(profile.sid.c_str(), &sid)) continue;
        const bool canonical_service = IsWellKnownSid(sid, WinLocalSystemSid) || IsWellKnownSid(sid, WinLocalServiceSid) ||
            IsWellKnownSid(sid, WinNetworkServiceSid);
        LocalFree(sid);
        if (canonical_service) continue;
        Key key;
        const auto opened = RegOpenKeyExW(profiles, profile.key.c_str(), REG_OPTION_OPEN_LINK, KEY_QUERY_VALUE, &key.value);
        if (opened != ERROR_SUCCESS) {
            ok = failed(report, profile.key, L"RegOpenKeyEx(Profile)", opened);
            continue;
        }
        wchar_t path[32768]{};
        DWORD bytes = sizeof(path), type = 0;
        const auto read = RegQueryValueExW(key.value, L"ProfileImagePath", nullptr, &type,
            reinterpret_cast<BYTE*>(path), &bytes);
        if (read != ERROR_SUCCESS || (type != REG_SZ && type != REG_EXPAND_SZ) || bytes < sizeof(wchar_t) ||
            bytes % sizeof(wchar_t) || path[bytes / sizeof(wchar_t) - 1] != L'\0') {
            ok = failed(report, profile.key, L"ProfileImagePath", read == ERROR_SUCCESS ? ERROR_INVALID_DATA : read);
            continue;
        }
        const size_t chars = wcslen(path);
        if (!chars || std::any_of(path + chars, path + bytes / sizeof(wchar_t), [](wchar_t c) { return c != L'\0'; })) {
            ok = failed(report, profile.key, L"ProfileImagePath", ERROR_INVALID_DATA);
            continue;
        }
        wchar_t expanded[32768]{};
        const DWORD length = ExpandEnvironmentStringsW(path, expanded, static_cast<DWORD>(std::size(expanded)));
        if (!length || length > std::size(expanded) || !local_path(expanded)) {
            ok = failed(report, profile.key, L"expand local ProfileImagePath", ERROR_INVALID_NAME);
            continue;
        }
        ok = visit(profile, std::wstring(expanded)) && ok;
    }
    return ok;
}

template<class Visit>
bool visit(Visit take, const Report& report = {}) {
    Key key;
    const auto opened = RegOpenKeyExW(HKEY_LOCAL_MACHINE, registry_path, 0, KEY_READ | KEY_WOW64_64KEY, &key.value);
    if (opened != ERROR_SUCCESS) return failed(report, registry_path, L"RegOpenKeyEx(ProfileList)", opened);
    return visit_keys(key.value, take, report);
}
}
