#pragma once
#include "ManualRecoveryState.h"
#include "ManualRecoveryStorage.h"

namespace manual_recovery {
inline bool suffix(std::wstring_view text, std::wstring_view tail) {
    return text.size() >= tail.size() && _wcsnicmp(text.data() + text.size() - tail.size(), tail.data(), tail.size()) == 0;
}

inline bool script_path(const std::wstring& path) {
    constexpr std::wstring_view middle = L":\\Config.Msi\\";
    constexpr size_t first = 1 + middle.size(), extension = 4;
    if (path.size() <= first + extension || _wcsnicmp(path.c_str() + 1, middle.data(), middle.size()) != 0 ||
        !suffix(path, L".rbs") || GetDriveTypeW(path.substr(0, 3).c_str()) != DRIVE_FIXED) return false;
    const std::wstring_view name(path.data() + first, path.size() - first - extension);
    return name.find_first_not_of(L"0123456789abcdefABCDEF") == std::wstring_view::npos;
}

inline Suspension read_in_progress() {
    HKEY key = nullptr;
    const auto result = RegOpenKeyExW(HKEY_LOCAL_MACHINE,
        L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Installer\\InProgress",
        0, KEY_QUERY_VALUE | KEY_WOW64_64KEY, &key);
    if (key) RegCloseKey(key);
    return result == ERROR_FILE_NOT_FOUND ? Suspension::none : Suspension::unverified;
}

inline Suspension read_suspension(const wchar_t* product, const wchar_t* package = nullptr) {
    // A new MSI can undo another product's suspended install before doing any
    // of its own work. Observe only the protected primary script registered
    // by Installer and require its exact ProductInfo; do not infer ownership
    // from the installed product or from the presence of our boot service.
    HKEY key = nullptr;
    auto result = RegOpenKeyExW(HKEY_LOCAL_MACHINE,
        L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Installer\\Rollback\\Scripts",
        0, KEY_READ | KEY_WOW64_64KEY, &key);
    if (result == ERROR_FILE_NOT_FOUND) return read_in_progress();
    if (result != ERROR_SUCCESS) return Suspension::unverified;
    struct Close { HKEY key; ~Close() { RegCloseKey(key); } } close{key};
    DWORD values = 0, subkeys = 0;
    if (RegQueryInfoKeyW(key, nullptr, nullptr, nullptr, &subkeys, nullptr, nullptr,
        &values, nullptr, nullptr, nullptr, nullptr) != ERROR_SUCCESS) return Suspension::unverified;
    if (!subkeys && !values) return read_in_progress();
    if (subkeys || values != 2) return Suspension::unverified;
    std::wstring script, low;
    for (DWORD index = 0; index != values; ++index) {
        wchar_t path[MAX_PATH]{};
        DWORD length = MAX_PATH, count = sizeof(DWORD), kind = 0, stamp = 0;
        if (RegEnumValueW(key, index, path, &length, nullptr, &kind, reinterpret_cast<BYTE*>(&stamp), &count)
            != ERROR_SUCCESS || kind != REG_DWORD || count != sizeof(stamp)) return Suspension::unverified;
        const std::wstring name(path, length);
        if (script_path(name)) script = name;
        else if (suffix(name, L"Low") && script_path(name.substr(0, name.size() - 3))) low = name;
        else return Suspension::unverified;
    }
    if (script.empty() || _wcsicmp((script + L"Low").c_str(), low.c_str()) != 0) return Suspension::unverified;
    cloud_cleanup::Handles parents;
    if (!uninstall_reboot::pin_program_files(script.substr(0, script.find_last_of(L'\\')), parents))
        return Suspension::unverified;
    uninstall::File file(script, GENERIC_READ | READ_CONTROL);
    if (!owned_file(script, file.handle)) return Suspension::unverified;
    char head[4096];
    DWORD length = 0;
    if (!ReadFile(file.handle, head, sizeof(head), &length, nullptr)) return Suspension::unverified;
    const auto info = oink_installer_rollback::productInfo(std::string_view(head, length));
    const std::wstring identity(info.code.begin(), info.code.end());
    const std::wstring package_code(info.package_code.begin(), info.package_code.end());
    if (_wcsicmp(identity.c_str(), product) != 0 || (package && _wcsicmp(package_code.c_str(), package) != 0))
        return Suspension::unverified;
    return Suspension::this_package;
}
}
