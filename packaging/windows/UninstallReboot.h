#pragma once
#include "UninstallCleanup.h"
#include <cstring>

namespace uninstall_reboot {
inline constexpr wchar_t prefix[] = L"OinkMsiUninstall-";
inline constexpr wchar_t runner_name[] = L"Resume.exe";
inline constexpr wchar_t queue_name[] = L"Queue.bin";
inline constexpr DWORD resource_id = 381;
inline constexpr DWORD queue_version = 1;
inline constexpr DWORD queue_limit = 16 * 1024 * 1024;

struct Identity {
    FILE_ID_INFO file{};
    FILETIME created{};
    wchar_t volume[50]{};
};

struct Entry {
    std::wstring path;
    Identity identity;
    bool directory;
    bool cloud = false;
};

inline DWORD identify(HANDLE handle, const std::wstring& path, bool directory, Identity& result, bool cloud = false) {
    FILE_ATTRIBUTE_TAG_INFO tag{};
    if (!cloud_cleanup::info(handle, tag)) return GetLastError();
    if (((tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0) != directory) return ERROR_INVALID_DATA;
    if (((tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) && (!cloud || !cloud_cleanup::cloud_tag(tag.ReparseTag))) ||
        !recovery::opened_as(handle, path)) return ERROR_REPARSE_TAG_INVALID;
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandle(handle, &info) ||
        !GetFileInformationByHandleEx(handle, FileIdInfo, &result.file, sizeof(result.file))) return GetLastError();
    if (!directory && info.nNumberOfLinks != 1) return ERROR_TOO_MANY_LINKS;
    result.created = info.ftCreationTime;
    wchar_t name[32768];
    const DWORD length = GetFinalPathNameByHandleW(handle, name, static_cast<DWORD>(std::size(name)),
                                                  FILE_NAME_OPENED | VOLUME_NAME_GUID);
    if (!length) return GetLastError();
    if (length >= std::size(name)) return ERROR_FILENAME_EXCED_RANGE;
    const std::wstring native(name, length);
    const auto end = native.find(L'}');
    if (native.rfind(L"\\\\?\\Volume{", 0) != 0 || end != 47 || native[end + 1] != L'\\') return ERROR_INVALID_DRIVE;
    std::copy_n(name, end + 2, result.volume);
    return ERROR_SUCCESS;
}

inline bool same(const Identity& first, const Identity& second) {
    return first.file.VolumeSerialNumber == second.file.VolumeSerialNumber &&
        std::memcmp(&first.file.FileId, &second.file.FileId, sizeof(first.file.FileId)) == 0 &&
        CompareFileTime(&first.created, &second.created) == 0 &&
        std::equal(std::begin(first.volume), std::end(first.volume), std::begin(second.volume));
}

inline bool canonical(const std::wstring& path) {
    if (path.size() < 4 || path[1] != L':' || path[2] != L'\\' ||
        !((path[0] >= L'A' && path[0] <= L'Z') || (path[0] >= L'a' && path[0] <= L'z')) ||
        path.find(L'\0') != std::wstring::npos) return false;
    for (size_t start = 3;;) {
        const auto next = path.find(L'\\', start);
        if (!recovery::literal_entry(path.substr(start, next == std::wstring::npos ? next : next - start))) return false;
        if (next == std::wstring::npos) return true;
        start = next + 1;
    }
}

template<class T>
inline void append(std::vector<BYTE>& bytes, const T& item) {
    const auto first = reinterpret_cast<const BYTE*>(&item);
    bytes.insert(bytes.end(), first, first + sizeof(item));
}

inline std::vector<BYTE> encode(const std::vector<Entry>& entries) {
    std::vector<BYTE> bytes;
    append(bytes, queue_version);
    for (const auto& entry : entries) {
        const auto length = static_cast<DWORD>(entry.path.size());
        if (!length || length >= 32768 || bytes.size() + sizeof(Identity) + 8 + length * sizeof(wchar_t) > queue_limit)
            return {};
        append(bytes, length);
        append(bytes, static_cast<DWORD>((entry.directory ? 1 : 0) | (entry.cloud ? 2 : 0)));
        append(bytes, entry.identity);
        const auto first = reinterpret_cast<const BYTE*>(entry.path.data());
        bytes.insert(bytes.end(), first, first + length * sizeof(wchar_t));
    }
    return bytes;
}

template<class T>
inline bool take(const BYTE*& pos, const BYTE* end, T& item) {
    if (static_cast<size_t>(end - pos) < sizeof(item)) return false;
    std::memcpy(&item, pos, sizeof(item));
    pos += sizeof(item);
    return true;
}

inline bool decode(const std::vector<BYTE>& bytes, std::vector<Entry>& entries) {
    if (bytes.size() <= sizeof(DWORD) || bytes.size() > queue_limit) return false;
    const BYTE* pos = bytes.data();
    const BYTE* end = pos + bytes.size();
    DWORD version = 0;
    if (!take(pos, end, version) || version != queue_version) return false;
    while (pos != end) {
        DWORD length = 0, flags = 0;
        Entry entry{};
        if (!take(pos, end, length) || !length || length >= 32768 ||
            !take(pos, end, flags) || flags > 3 || !take(pos, end, entry.identity) ||
            static_cast<size_t>(end - pos) < length * sizeof(wchar_t)) return false;
        entry.path.resize(length);
        std::memcpy(entry.path.data(), pos, length * sizeof(wchar_t));
        pos += length * sizeof(wchar_t);
        if (!canonical(entry.path)) return false;
        entry.directory = (flags & 1) != 0;
        entry.cloud = (flags & 2) != 0;
        entries.push_back(std::move(entry));
    }
    return true;
}

// Only the exact entry the CA saw is eligible. Child records precede parent
// records. A replacement, redirected path, or now nonempty directory is kept.
inline DWORD remove(const Entry& entry) {
    DWORD result = ERROR_SUCCESS;
    cloud_cleanup::Handles parents;
    if (!uninstall::parents(entry.path, parents, [&](const auto&, const auto*, DWORD error) { result = error; }))
        return result == ERROR_REPARSE_TAG_INVALID || result == ERROR_INVALID_DATA ? ERROR_SUCCESS : result;
    uninstall::File file(entry.path, DELETE | FILE_READ_ATTRIBUTES | (entry.directory ? FILE_LIST_DIRECTORY : 0),
        FILE_SHARE_READ | (entry.directory ? 0 : FILE_SHARE_WRITE));
    if (file.handle == INVALID_HANDLE_VALUE) {
        const DWORD error = GetLastError();
        return cloud_cleanup::missing(error) ? ERROR_SUCCESS : error;
    }
    Identity current{};
    const DWORD verified = identify(file.handle, entry.path, entry.directory, current, entry.cloud);
    if (verified == ERROR_REPARSE_TAG_INVALID || verified == ERROR_INVALID_DATA || verified == ERROR_TOO_MANY_LINKS)
        return ERROR_SUCCESS;
    if (verified != ERROR_SUCCESS) return verified;
    if (!same(current, entry.identity))
        return ERROR_SUCCESS;
    if (cloud_cleanup::erase(file.handle, true)) return ERROR_SUCCESS;
    const DWORD error = GetLastError();
    return entry.directory && error == ERROR_DIR_NOT_EMPTY ? ERROR_SUCCESS : error;
}
}
