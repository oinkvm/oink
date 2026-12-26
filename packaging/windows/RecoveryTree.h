#pragma once
#include <windows.h>
#include <string>
#include <vector>
namespace recovery {
inline constexpr auto public_acl = L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;GRGX;;;BU)";
inline constexpr auto product_acl = L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)";
inline constexpr auto private_acl = L"O:SYG:SYD:P(A;OICI;FA;;;SY)";

// For diagnostics only. Walk from the drive down, never through a junction.
// Admission always pins and checks the opened objects independently.
inline std::wstring redirected_path(const std::wstring& path) {
    if (path.size() < 3 || path[1] != L':' || path[2] != L'\\') return {};
    for (size_t end = 3;;) {
        const auto part = path.substr(0, end);
        const auto attributes = GetFileAttributesW(part.c_str());
        if (attributes == INVALID_FILE_ATTRIBUTES) return {};
        if (attributes & FILE_ATTRIBUTE_REPARSE_POINT) return part;
        if (end == path.size()) return {};
        end = path.find(L'\\', end == 3 ? end : end + 1);
        if (end == std::wstring::npos) end = path.size();
    }
}

inline bool literal_entry(const std::wstring& name) {
    // NTFS permits names created through the extended namespace which Win32
    // trims or interprets as another path. Never turn an enumerated name into
    // a parent traversal, alternate stream or alias during privileged repair.
    return !name.empty() && name != L"." && name != L".." && name.back() != L'.' && name.back() != L' ' &&
        name.find_first_of(L"\\/:") == std::wstring::npos;
}
inline bool opened_as(HANDLE handle, const std::wstring& requested) {
    wchar_t path[32768]{};
    const DWORD length = GetFinalPathNameByHandleW(handle, path, 32768, FILE_NAME_NORMALIZED);
    if (!length || length >= 32768) return false;
    std::wstring actual(path, length);
    if (actual.rfind(L"\\\\?\\", 0) == 0) actual.erase(0, 4);
    return _wcsicmp(actual.c_str(), requested.c_str()) == 0;
}
struct Boundary {
    Boundary() = default;
    Boundary(const Boundary&) = delete;
    Boundary& operator=(const Boundary&) = delete;
    HANDLE handle = INVALID_HANDLE_VALUE;
    ~Boundary() { if (handle != INVALID_HANDLE_VALUE) CloseHandle(handle); }
    bool pin(const std::wstring& path, bool deny_write = false) {
        // Windows metadata-only handles do not enforce delete sharing. The
        // native directory-rename regression fails without LIST_DIRECTORY;
        // request real directory data access to keep every ancestor pinned.
        // Product-tree pins also exclude data writers: a previously opened
        // writable directory could otherwise acquire a reparse point after
        // validation. Refuse that handle before any ACL change or traversal.
        // Read owner and DACL on this same pinned object. Querying security
        // through a list/attributes-only handle fails with access denied.
        handle = CreateFileW(path.c_str(), READ_CONTROL | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, FILE_SHARE_READ | (deny_write ? 0 : FILE_SHARE_WRITE),
            nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
        BY_HANDLE_FILE_INFORMATION info{};
        if (handle == INVALID_HANDLE_VALUE || !GetFileInformationByHandle(handle, &info)) return false;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) { SetLastError(ERROR_REPARSE_TAG_INVALID); return false; }
        if (!(info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY)) { SetLastError(ERROR_DIRECTORY); return false; }
        if (!opened_as(handle, path)) { SetLastError(ERROR_INVALID_NAME); return false; }
        return true;
    }

    template<class Inspect>
    bool check_parent(const std::wstring& path, bool approved, std::wstring* question, Inspect inspect) {
        if (!pin(path)) return false;
        bool loose = false;
        if (inspect(handle, loose)) return true;
        if (!loose || (!approved && !question)) { SetLastError(ERROR_ACCESS_DENIED); return false; }
        if (question && question->empty()) *question = path;
        return true;
    }
};

// MoveFileEx opens the destination directory for write access, even for
// a rename within one volume. Either endpoint can be the destination when
// undoing a prefix. Only after excluding old writers and sealing both ACLs,
// overlap the old and new pins so neither directory can ever be renamed.
inline bool share_destination(Boundary& pin, const std::wstring& path) {
    Boundary shared;
    if (!shared.pin(path)) return false;
    std::swap(pin.handle, shared.handle);
    return true;
}

// Publish the journal last. A failed move undoes the prefix without
// overwriting a newer file, including when restoring on MSI rollback.
template<class Report>
bool move_update(const std::wstring& from, const std::wstring& to, Boundary& source_pin, Boundary& target_pin,
                 Report report, bool journal_only = false) {
    if (!share_destination(source_pin, from)) return report(L"reopen source", from, GetLastError());
    if (!share_destination(target_pin, to)) return report(L"reopen destination", to, GetLastError());
    std::vector<std::pair<std::wstring, std::wstring>> moved;
    for (const auto name : {L"transactions", L"msi-authorization.json", L"startup-switching", L"pending.json"}) {
        if (journal_only && wcscmp(name, L"pending.json")) continue;
        const auto source = from + L"\\" + name;
        const auto destination = to + L"\\" + name;
        const auto error = GetFileAttributesW(source.c_str()) == INVALID_FILE_ATTRIBUTES ? GetLastError() : ERROR_SUCCESS;
        if (error == ERROR_FILE_NOT_FOUND && wcscmp(name, L"pending.json")) continue;
        if (error || !MoveFileExW(source.c_str(), destination.c_str(), MOVEFILE_WRITE_THROUGH)) {
            const auto code = error ? error : GetLastError();
            report(error ? L"inspect" : L"rename", source + L" -> " + destination, code);
            for (auto item = moved.rbegin(); item != moved.rend(); ++item) {
                if (!MoveFileExW(item->second.c_str(), item->first.c_str(), MOVEFILE_WRITE_THROUGH)) {
                    const auto undo = GetLastError();
                    report(L"undo rename", item->second + L" -> " + item->first, undo);
                }
            }
            return false;
        }
        moved.emplace_back(source, destination);
    }
    return true;
}

// Keep every directory on the recursion stack pinned against rename while
// enumerating children. An ACL reset cannot revoke already-open user handles;
// validating then closing a directory before recursion would follow a junction
// substituted through such a handle. Exclude data writers as well as deletion,
// and re-open each child with OPEN_REPARSE_POINT.
template<class Validate>
bool discard_contents(const std::wstring& path, const std::wstring& skip, Validate validate, const std::wstring& keep = {}) {
    Boundary pinned_directory;
    if (!pinned_directory.pin(path, true)) return false;
    WIN32_FIND_DATAW entry{};
    HANDLE search = FindFirstFileW((path + L"\\*").c_str(), &entry);
    if (search == INVALID_HANDLE_VALUE) return GetLastError() == ERROR_FILE_NOT_FOUND;
    bool ok = true;
    do {
        if (wcscmp(entry.cFileName, L".") == 0 || wcscmp(entry.cFileName, L"..") == 0 || entry.cFileName == skip || entry.cFileName == keep) continue;
        if (!literal_entry(entry.cFileName)) { ok = false; break; }
        const auto child = path + L"\\" + entry.cFileName;
        if ((entry.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) || !validate(child)) { ok = false; break; }
        ok = (entry.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) ?
            discard_contents(child, L"", validate) && RemoveDirectoryW(child.c_str()) : DeleteFileW(child.c_str()) != FALSE;
        if (!ok) break;
    } while (FindNextFileW(search, &entry));
    if (ok && GetLastError() != ERROR_NO_MORE_FILES) ok = false;
    FindClose(search); return ok;
}

}
