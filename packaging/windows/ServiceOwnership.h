#pragma once
#include <windows.h>
#include <msi.h>
#include <string>

namespace service_owner {
inline bool configured(DWORD type, const wchar_t* account, const wchar_t* image, const std::wstring& expected) {
    return type == SERVICE_WIN32_OWN_PROCESS && account && !_wcsicmp(account, L"LocalSystem") &&
        image && !_wcsicmp(image, expected.c_str());
}

inline bool broken(DWORD error, DWORD state, DWORD type) {
    return (error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND || error == ERROR_INVALID_DATA) &&
        state == SERVICE_STOPPED && type == SERVICE_WIN32_OWN_PROCESS;
}

template<class KnownProduct>
bool image_or_product(LSTATUS read, const wchar_t* image, DWORD size, const std::wstring& expected, KnownProduct known) {
    if (read == ERROR_SUCCESS && *image)
        return size == (wcslen(image) + 1) * sizeof(wchar_t) && !_wcsicmp(image, expected.c_str());
    if (read != ERROR_FILE_NOT_FOUND && read != ERROR_PATH_NOT_FOUND &&
        !(read == ERROR_SUCCESS && size <= sizeof(wchar_t))) return false;
    return known();
}

// #130: SCM can still enumerate a stopped service after its registry key
// disappears. Never substitute product registration for a conflicting image.
template<class Related>
bool registered(const std::wstring& service_key, const wchar_t* product_key, const std::wstring& directory,
                const std::wstring& expected, Related related) {
    wchar_t image[1024]{};
    DWORD size = sizeof(image);
    const auto read = RegGetValueW(HKEY_LOCAL_MACHINE, service_key.c_str(), L"ImagePath",
        RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND, nullptr, image, &size);
    return image_or_product(read, image, size, expected, [&] {
        wchar_t product[39]{};
        DWORD bytes = sizeof(product);
        if (RegGetValueW(HKEY_LOCAL_MACHINE, product_key, L"ProductCode",
                RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY, nullptr, product, &bytes) != ERROR_SUCCESS ||
            bytes != sizeof(product) || !related(product)) return false;
        wchar_t location[1024]{};
        DWORD chars = static_cast<DWORD>(std::size(location));
        if (MsiGetProductInfoExW(product, nullptr, MSIINSTALLCONTEXT_MACHINE, L"InstallLocation",
                location, &chars) != ERROR_SUCCESS || chars != wcslen(location)) return false;
        if (chars && location[chars - 1] == L'\\') location[chars - 1] = 0;
        return !_wcsicmp(location, directory.c_str());
    });
}

inline bool display_matches(SC_HANDLE manager, const wchar_t* name, const wchar_t* expected) {
    wchar_t display[256]{};
    DWORD length = static_cast<DWORD>(std::size(display));
    if (GetServiceDisplayNameW(manager, name, display, &length)) return !_wcsicmp(display, expected);
    const DWORD error = GetLastError();
    return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND;
}
}
