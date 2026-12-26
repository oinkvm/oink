#pragma once
#include "CloudFilesCleanup.h"
#include "CleanupPrivileges.h"
#include <shlobj.h>

namespace user_cleanup {
inline HRESULT WINAPI no_sync_root(LPCWSTR) { return HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_SYNC_ROOT); }
inline bool tree(const std::wstring& path, const cloud_cleanup::Report& report = {}, const cloud_cleanup::Defer& defer = {},
                 const std::vector<std::wstring>& deferred_roots = {}) {
    // All reads are metadata-only handles. Cloud Files must be unregistered by
    // profile() first. The existing pinned walker never follows reparse points
    // or reads placeholder contents, so deletion cannot trigger a download.
    return cloud_cleanup::root(path, no_sync_root, false, report, defer, deferred_roots);
}
inline bool profile(const std::wstring& home, const wchar_t* directory,
                    cloud_cleanup::Unregister unregister = cloud_cleanup::unregister_root,
                    const cloud_cleanup::Report& report = {}, const cloud_cleanup::Defer& defer = {}) {
    const auto local = home + L"\\AppData\\Local\\" + directory;
    // CloudFiles is the sole active root; tolerate an installed build 48's
    // abandoned CloudLinkedFiles registration during explicit uninstall only.
    // Explicit uninstall owns both; unregister each before deleting its files,
    // then remove the enclosing store only after both roots were cleaned.
    bool ok = true;
    std::vector<std::wstring> deferred_roots;
    for (const auto root : {L"CloudLinkedFiles", L"CloudFiles"}) {
        const auto path = local + L"\\Cache\\" + root;
        const auto capture = [&](const std::wstring& target, HANDLE handle, bool directory, bool cloud) {
            if (!defer(target, handle, directory, cloud)) return false;
            if (_wcsicmp(target.c_str(), path.c_str()) == 0) deferred_roots.push_back(path);
            return true;
        };
        ok = cloud_cleanup::root(path, unregister, true, report,
            defer ? cloud_cleanup::Defer(capture) : cloud_cleanup::Defer{}) && ok;
    }
    if (!ok) return false;
    for (const auto& path : {local, home + L"\\AppData\\Roaming\\" + directory})
        ok = tree(path, report, defer, deferred_roots) && ok;
    return ok;
}
inline bool profiles(const wchar_t* directory, const cloud_cleanup::Report& report = {}, const cloud_cleanup::Defer& defer = {}) {
    // This is a per-machine uninstall: clean fixed default stores for local,
    // domain and cloud user profiles, including signed-out users. Do not load
    // their registry hives, follow redirected roots or touch developer overrides.
    Privileges privileges;
    if (!privileges.active()) return cloud_cleanup::failed(report, directory, L"backup/restore privileges", privileges.error());
    bool ok = cloud_cleanup::profiles([&](const std::wstring& home) {
        return profile(home, directory, cloud_cleanup::unregister_root, report, defer);
    }, report);
    PWSTR common = nullptr;
    const auto folder = SHGetKnownFolderPath(FOLDERID_ProgramData, 0, nullptr, &common);
    if (FAILED(folder)) return cloud_cleanup::failed(report, directory, L"ProgramData HRESULT", static_cast<DWORD>(folder));
    ok = tree(std::wstring(common) + L"\\" + directory, report, defer) && ok;
    CoTaskMemFree(common);
    // OinkInput normally stores machine state only under its protected install
    // maintenance directory (cleaned separately). Remove its default SYSTEM
    // user store too if present; no Windows/service root itself is removed.
    wchar_t windows[32768];
    const auto length = GetWindowsDirectoryW(windows, static_cast<UINT>(std::size(windows)));
    if (!length || length >= std::size(windows)) return cloud_cleanup::failed(report, directory, L"GetWindowsDirectory", GetLastError());
    ok = profile(std::wstring(windows) + L"\\System32\\config\\systemprofile", directory, cloud_cleanup::unregister_root, report, defer) && ok;
    return ok;
}
}
