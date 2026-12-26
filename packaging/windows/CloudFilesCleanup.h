#pragma once
#include <windows.h>
#include <sddl.h>
#include <winternl.h>
#include <cfapi.h>
#include <algorithm>
#include <string>
#include <vector>
#include <functional>
#include "RecoveryTree.h"
#include "../../tools/oink-cleanup/ProfileList.h"

namespace cloud_cleanup {
using Report = std::function<void(const std::wstring&, const wchar_t*, DWORD)>;
using Defer = std::function<bool(const std::wstring&, HANDLE, bool, bool)>;
inline bool failed(const Report& report, const std::wstring& path, const wchar_t* operation, DWORD error) {
    if (report) report(path, operation, error);
    return false;
}
struct Handles {
    std::vector<HANDLE> values;
    ~Handles() { for (auto handle : values) CloseHandle(handle); }
};
// The MSI host need not be longPathAware. These paths have already been
// bounded to drive-qualified roots and literal enumerated children.
inline std::wstring extended(const std::wstring& path) { return L"\\\\?\\" + path; }
inline bool missing(DWORD error) { return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND; }
inline bool cloud_tag(DWORD tag) { return (tag & ~0x0000f000u) == 0x9000001au; }
inline bool info(HANDLE handle, FILE_ATTRIBUTE_TAG_INFO& attributes) {
    return GetFileInformationByHandleEx(handle, FileAttributeTagInfo, &attributes, sizeof(attributes)) != FALSE;
}
inline bool erase(HANDLE handle, bool posix = false) {
    // Microsoft Learn's SetFileInformationByHandle documentation
    // (https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-setfileinformationbyhandle)
    // lists the API as Windows Vista+. The Windows SDK 10.0.17763.0 WinBase.h
    // gates FILE_DISPOSITION_INFO_EX at RS1 (Windows 10 1607/build 14393) and
    // FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE at _WIN32_WINNT_WIN10_RS5
    // (Windows 10 1809/build 17763). This use therefore meets Oink's 17763
    // floor; it is not a Windows 10 22H2-only behavior. Clearing READONLY
    // would also change an unrelated hard link outside Oink.
    // With legacy disposition, a share-delete reader can keep the name in
    // the directory until its last handle closes. POSIX disposition removes
    // that name when our deletion handle closes while the reader keeps its data.
    FILE_DISPOSITION_INFO_EX disposition{FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE |
        static_cast<DWORD>(posix ? FILE_DISPOSITION_FLAG_POSIX_SEMANTICS : 0)};
    return SetFileInformationByHandle(handle, FileDispositionInfoEx, &disposition, sizeof(disposition)) != FALSE;
}
inline bool held(DWORD error, bool cloud = false) {
    return error == ERROR_SHARING_VIOLATION || error == ERROR_USER_MAPPED_FILE ||
        (cloud && error == ERROR_CLOUD_FILE_IN_USE);
}
inline HANDLE open_node(const std::wstring& path, bool directory, bool deleting) {
    return CreateFileW(extended(path).c_str(), FILE_READ_ATTRIBUTES |
        (directory ? FILE_LIST_DIRECTORY : 0) | (deleting ? DELETE : 0),
        FILE_SHARE_READ | (directory ? 0 : FILE_SHARE_WRITE) | (!directory && !deleting ? FILE_SHARE_DELETE : 0),
        nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
}
inline bool finish(const std::wstring& path, HANDLE handle, bool directory, bool cloud, bool can_delete, bool pending_child,
                   const Report& report, const Defer& defer, bool& deferred) {
    // The same delayed name removal can affect an empty sync root when
    // Explorer keeps a share-delete handle on the directory itself.
    if (can_delete && erase(handle, true)) return true;
    const auto error = can_delete ? GetLastError() : ERROR_SHARING_VIOLATION;
    if (defer && (held(error, cloud) || (pending_child && error == ERROR_DIR_NOT_EMPTY)) &&
        defer(path, handle, directory, cloud)) {
        deferred = true;
        return true;
    }
    return failed(report, path, can_delete ? L"FileDispositionInfoEx" : L"CreateFile(delete/metadata)", error);
}
inline bool delete_pending(HANDLE parent, std::wstring& leaf) {
    const auto native = reinterpret_cast<decltype(&NtOpenFile)>(
        reinterpret_cast<void*>(GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtOpenFile")));
    if (!native) return false;
    UNICODE_STRING name{};
    name.Length = name.MaximumLength = static_cast<USHORT>(leaf.size() * sizeof(wchar_t));
    name.Buffer = leaf.data();
    OBJECT_ATTRIBUTES attributes{};
    InitializeObjectAttributes(&attributes, &name, OBJ_CASE_INSENSITIVE, parent, nullptr);
    IO_STATUS_BLOCK io{};
    HANDLE result = nullptr;
    const auto status = native(&result, FILE_READ_ATTRIBUTES | SYNCHRONIZE, &attributes, &io,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT);
    if (status >= 0 && result) CloseHandle(result);
    return status == static_cast<NTSTATUS>(0xC0000056u); // STATUS_DELETE_PENDING
}
inline bool children(const std::wstring& path, HANDLE parent, const Report& report = {}, const wchar_t* skip = nullptr,
                     const Defer& defer = {}, bool* deferred_children = nullptr, bool cloud_tree = false,
                     const std::vector<std::wstring>& deferred_roots = {}) {
    WIN32_FIND_DATAW entry{};
    HANDLE search = FindFirstFileW(extended(path + L"\\*").c_str(), &entry);
    if (search == INVALID_HANDLE_VALUE) {
        const auto error = GetLastError();
        return error == ERROR_FILE_NOT_FOUND || failed(report, path, L"FindFirstFile", error);
    }
    bool ok = true;
    do {
        if (wcscmp(entry.cFileName, L".") == 0 || wcscmp(entry.cFileName, L"..") == 0 ||
            (skip && _wcsicmp(entry.cFileName, skip) == 0)) continue;
        std::wstring leaf(entry.cFileName);
        const auto child = path + L"\\" + leaf;
        if (std::any_of(deferred_roots.begin(), deferred_roots.end(), [&](const auto& root) {
            return _wcsicmp(root.c_str(), child.c_str()) == 0;
        })) {
            if (deferred_children) *deferred_children = true;
            continue;
        }
        if (!recovery::literal_entry(leaf)) {
            ok = failed(report, child, L"ambiguous file name", ERROR_INVALID_NAME);
            continue;
        }
        // OPEN_REPARSE_POINT never opens the target of a junction/symlink. Deny
        // delete sharing while using a directory's path, so it cannot be renamed
        // or substituted between enumeration and opening its children.
        const bool directory = (entry.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        HANDLE handle = open_node(child, directory, true);
        const bool can_delete = handle != INVALID_HANDLE_VALUE;
        const DWORD delete_error = can_delete ? ERROR_SUCCESS : GetLastError();
        if (!can_delete && defer && held(delete_error, cloud_tree)) {
            // DELETE covers rename as well. An attribute handle can still
            // identify a file whose holder denied that share, so record the
            // object for the reboot runner instead of queueing its reusable name.
            handle = open_node(child, directory, false);
        }
        if (handle == INVALID_HANDLE_VALUE) {
            const auto error = GetLastError();
            if (defer && deferred_children && (error == ERROR_DELETE_PENDING ||
                (error == ERROR_ACCESS_DENIED && delete_pending(parent, leaf)))) {
                // The filter or another owner already marked this name for
                // deletion. Its object is not openable. Only queue the still
                // identified parent, which the runner may delete once empty.
                // Win11 CreateFileW maps this NTFS state to access denied,
                // which also describes ACL failures. Check the native code
                // by opening relative to the pinned parent without recall.
                *deferred_children = true;
                continue;
            }
            if (!missing(error)) ok = failed(report, child, L"CreateFile(delete/metadata)", error);
            continue;
        }
        FILE_ATTRIBUTE_TAG_INFO attributes{};
        bool removed = info(handle, attributes);
        if (!removed) failed(report, child, L"FileAttributeTagInfo", GetLastError());
        if (removed && (((attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) != directory ||
            !recovery::opened_as(handle, child))) {
            removed = failed(report, child, L"changed directory entry", ERROR_FILE_INVALID);
        }
        const bool cloud_entry = (attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
            cloud_tree && cloud_tag(attributes.ReparseTag);
        if (removed && (attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) && !cloud_entry)
            removed = failed(report, child, L"non-cloud reparse point", ERROR_REPARSE_TAG_INVALID);
        if (removed && !(attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY)) {
            BY_HANDLE_FILE_INFORMATION details{};
            if (!GetFileInformationByHandle(handle, &details)) removed = failed(report, child, L"read file metadata", GetLastError());
            else if (details.nNumberOfLinks != 1) removed = failed(report, child, L"multiply-linked file", ERROR_TOO_MANY_LINKS);
        }
        bool pending_child = false;
        if (removed && directory && !(attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT))
            removed = children(child, handle, report, nullptr, defer, &pending_child, cloud_tree, deferred_roots);
        bool deferred = false;
        if (removed) removed = finish(child, handle, directory, cloud_tree, can_delete, pending_child, report, defer, deferred);
        if (deferred_children && (deferred || pending_child)) *deferred_children = true;
        CloseHandle(handle);
        ok = removed && ok;
    } while (FindNextFileW(search, &entry));
    const DWORD error = GetLastError();
    FindClose(search);
    if (error != ERROR_NO_MORE_FILES) ok = failed(report, path, L"FindNextFile", error);
    return ok;
}
using Unregister = std::function<HRESULT(LPCWSTR)>;
inline HRESULT WINAPI unregister_root(LPCWSTR path) {
    // The caller pins the actual root and its ancestry. Verify the provider
    // before asking CFAPI to traverse it: a path alone is not a provider ID.
    HANDLE root = CreateFileW(extended(path).c_str(), FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (root == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32(GetLastError());
    Handles handle{{root}};
    HMODULE library = LoadLibraryExW(L"cldapi.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!library) return HRESULT_FROM_WIN32(GetLastError());
    const auto query = reinterpret_cast<decltype(&CfGetSyncRootInfoByHandle)>(
        reinterpret_cast<void*>(GetProcAddress(library, "CfGetSyncRootInfoByHandle")));
    const auto unregister = reinterpret_cast<decltype(&CfUnregisterSyncRoot)>(
        reinterpret_cast<void*>(GetProcAddress(library, "CfUnregisterSyncRoot")));
    CF_SYNC_ROOT_PROVIDER_INFO provider{};
    DWORD size = 0;
    HRESULT result = query && unregister ? query(root, CF_SYNC_ROOT_INFO_PROVIDER, &provider, sizeof(provider), &size) :
        HRESULT_FROM_WIN32(ERROR_PROC_NOT_FOUND);
    if (SUCCEEDED(result)) {
        // A descendant of a different provider may also have sync-root info.
        // CfUnregisterSyncRoot still enforces that the exact path is its root.
        result = CompareStringOrdinal(provider.ProviderName, static_cast<int>(wcsnlen_s(
            provider.ProviderName, std::size(provider.ProviderName))), L"Oink", 4, TRUE) == CSTR_EQUAL ?
            unregister(path) : HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    }
    FreeLibrary(library);
    return result;
}
inline bool root(const std::wstring& path, Unregister unregister = unregister_root, bool allow_cloud_root = true,
                 const Report& report = {}, const Defer& defer = {}, const std::vector<std::wstring>& deferred_roots = {}) {
    if (path.size() < 4 || path[1] != L':' || path[2] != L'\\') return failed(report, path, L"absolute path", ERROR_INVALID_NAME);
    Handles pins;
    // ProfileList is machine-owned, but all descendants are user writable.
    // Pin every ancestor without delete sharing, rejecting all ancestor reparse
    // points. A lexical prefix check alone would allow SYSTEM traversal through
    // a user-controlled junction. The final root may carry only a cloud tag.
    bool can_delete = true;
    for (size_t end = path.find(L'\\', 3);; end = path.find(L'\\', end + 1)) {
        const bool last = end == std::wstring::npos;
        const auto part = last ? path : path.substr(0, end);
        HANDLE handle = open_node(part, true, last);
        if (last && handle == INVALID_HANDLE_VALUE && defer && held(GetLastError(), allow_cloud_root)) {
            can_delete = false;
            handle = open_node(part, true, false);
        }
        if (handle == INVALID_HANDLE_VALUE) {
            const auto error = GetLastError();
            return missing(error) || failed(report, part, L"CreateFile(pin)", error);
        }
        pins.values.push_back(handle);
        FILE_ATTRIBUTE_TAG_INFO attributes{};
        if (!info(handle, attributes)) return failed(report, part, L"FileAttributeTagInfo", GetLastError());
        if (!(attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) || !recovery::opened_as(handle, part))
            return failed(report, part, L"directory", ERROR_DIRECTORY);
        if ((attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) && (!last || !allow_cloud_root || !cloud_tag(attributes.ReparseTag)))
            return failed(report, part, L"reparse containment", ERROR_REPARSE_TAG_INVALID);
        if (last) break;
    }
    // The connected backend must already be stopped by MSI's quiescence gate.
    // This call is valid as SYSTEM for a per-user raw sync root (probed on
    // Windows 10 22H2 and Windows 11). It deletes unhydrated placeholders and
    // reverts hydrated ones; the handle-based pass removes the leftovers.
    HRESULT result = unregister(path.c_str());
    if (FAILED(result) && result != HRESULT_FROM_WIN32(ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT) &&
        result != HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_SYNC_ROOT) && result != HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_FILE))
        return failed(report, path, L"CfUnregisterSyncRoot HRESULT", static_cast<DWORD>(result));
    bool pending_child = false, deferred = false;
    FILE_ATTRIBUTE_TAG_INFO attributes{};
    if (!info(pins.values.back(), attributes)) return failed(report, path, L"read sync root after unregister", GetLastError());
    const bool cloud_entry = (attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) &&
        allow_cloud_root && cloud_tag(attributes.ReparseTag);
    if ((attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) && !cloud_entry)
        return failed(report, path, L"reparse containment after unregister", ERROR_REPARSE_TAG_INVALID);
    // A still tagged cloud directory is never traversed; the normal Windows
    // empty-directory rule still applies to its already pinned entry.
    if (!cloud_entry && !children(path, pins.values.back(), report, nullptr, defer, &pending_child,
            allow_cloud_root, deferred_roots)) return false;
    return finish(path, pins.values.back(), true, allow_cloud_root, can_delete, pending_child, report, defer, deferred);
}
template<class Visit>
inline bool profiles(Visit visit, const Report& report = {}) {
    return cleanup_profiles::visit([&](const auto&, const std::wstring& home) { return visit(home); }, report);
}
}
