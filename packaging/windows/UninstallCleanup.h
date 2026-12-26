#pragma once
#include "CloudFilesCleanup.h"
#include "RecoveryTree.h"
#include <algorithm>
#include <cstddef>

namespace uninstall {

struct File {
    HANDLE handle;
    explicit File(const std::wstring& path, DWORD access, DWORD share = FILE_SHARE_READ)
        : handle(CreateFileW(cloud_cleanup::extended(path).c_str(), access, share, nullptr,
              OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr)) {}
    ~File() { if (handle != INVALID_HANDLE_VALUE) CloseHandle(handle); }
    HANDLE release() { const auto value = handle; handle = INVALID_HANDLE_VALUE; return value; }
    File(const File&) = delete;
    File& operator=(const File&) = delete;
};

inline bool safe(const std::wstring& path, HANDLE handle, bool directory, const cloud_cleanup::Report& report) {
    using cloud_cleanup::failed;
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandle(handle, &info))
        return failed(report, path, L"read file metadata", GetLastError());
    if ((info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) || !recovery::opened_as(handle, path))
        return failed(report, path, L"redirected path", ERROR_REPARSE_TAG_INVALID);
    if (((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) != directory)
        return failed(report, path, L"unexpected file type", ERROR_INVALID_DATA);
    if (!directory && info.nNumberOfLinks != 1)
        return failed(report, path, L"multiply-linked file", ERROR_TOO_MANY_LINKS);
    return true;
}

// Pin all ancestors from the volume down. A check after opening the leaf alone
// would already have followed any intermediate junction. Directory access is
// required here for Windows to enforce delete sharing (see RecoveryTree.h).
inline bool parents(const std::wstring& path, cloud_cleanup::Handles& pins, const cloud_cleanup::Report& report) {
    if (path.size() < 4 || path[1] != L':' || path[2] != L'\\')
        return cloud_cleanup::failed(report, path, L"absolute path", ERROR_INVALID_NAME);
    for (auto end = path.find(L'\\', 3); end != std::wstring::npos; end = path.find(L'\\', end + 1)) {
        const auto part = path.substr(0, end);
        File directory(part, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES);
        if (directory.handle == INVALID_HANDLE_VALUE) {
            const DWORD error = GetLastError();
            if (!cloud_cleanup::missing(error)) cloud_cleanup::failed(report, part, L"pin directory", error);
            return false;
        }
        if (!safe(part, directory.handle, true, report)) return false;
        pins.values.push_back(directory.release());
    }
    return true;
}

using DeferMapped = std::function<bool(const std::wstring&, HANDLE)>;

inline bool same_file(HANDLE first, HANDLE second) {
    BY_HANDLE_FILE_INFORMATION a{}, b{};
    return GetFileInformationByHandle(first, &a) && GetFileInformationByHandle(second, &b) &&
        a.dwVolumeSerialNumber == b.dwVolumeSerialNumber &&
        a.nFileIndexHigh == b.nFileIndexHigh && a.nFileIndexLow == b.nFileIndexLow;
}

inline bool rename(HANDLE file, const std::wstring& target) {
    const auto bytes = static_cast<DWORD>(target.size() * sizeof(wchar_t));
    std::vector<BYTE> storage(offsetof(FILE_RENAME_INFO, FileName) + bytes + sizeof(wchar_t));
    auto data = reinterpret_cast<FILE_RENAME_INFO*>(storage.data());
    data->FileNameLength = bytes;
    std::copy(target.begin(), target.end(), data->FileName);
    return SetFileInformationByHandle(file, FileRenameInfo, data, static_cast<DWORD>(storage.size())) != FALSE;
}

inline void erase(const std::wstring& path, bool directory, const cloud_cleanup::Report& report,
                  const DeferMapped& defer = {}, const cloud_cleanup::Defer& defer_held = {},
                  bool pending_child = false) {
    cloud_cleanup::Handles pins;
    if (!parents(path, pins, report)) return;
    File file(path, DELETE | FILE_READ_ATTRIBUTES | (directory ? FILE_LIST_DIRECTORY : 0),
        FILE_SHARE_READ | (directory ? 0 : FILE_SHARE_WRITE));
    if (file.handle == INVALID_HANDLE_VALUE) {
        const DWORD error = GetLastError();
        if (cloud_cleanup::missing(error)) return;
        if (defer_held && cloud_cleanup::held(error)) {
            File held(path, FILE_READ_ATTRIBUTES | (directory ? FILE_LIST_DIRECTORY : 0),
                FILE_SHARE_READ | (directory ? 0 : FILE_SHARE_WRITE | FILE_SHARE_DELETE));
            if (held.handle != INVALID_HANDLE_VALUE && safe(path, held.handle, directory, report) &&
                defer_held(path, held.handle, directory, false)) return;
        }
        cloud_cleanup::failed(report, path, L"open for deletion", error);
        return;
    }
    if (!safe(path, file.handle, directory, report)) return;
    // An Explorer/LogonUI process may retain a mapped Oink DLL. NTFS unlinks
    // the package entry while those mappings remain valid until normal exit.
    FILE_DISPOSITION_INFO_EX disposition{
        FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE |
        static_cast<DWORD>(directory ? 0 : FILE_DISPOSITION_FLAG_POSIX_SEMANTICS)};
    if (SetFileInformationByHandle(file.handle, FileDispositionInfoEx, &disposition, sizeof(disposition))) return;
    const DWORD error = GetLastError();
    if (defer && !directory && (error == ERROR_SHARING_VIOLATION || error == ERROR_ACCESS_DENIED ||
        error == ERROR_USER_MAPPED_FILE) && defer(path, file.handle)) return;
    if (defer_held && (cloud_cleanup::held(error) || (directory && pending_child && error == ERROR_DIR_NOT_EMPTY)) &&
        defer_held(path, file.handle, directory, false)) return;
    cloud_cleanup::failed(report, path, L"delete by handle", error);
}
}
