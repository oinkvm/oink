#pragma once
#include "Authorization.h"
#include "InstallerHash.h"

namespace maintenance {
using installer_hash::sha256;
inline std::string narrow(const std::wstring& value) {
    std::string result;
    for (wchar_t character : value) { if (character > 127) return {}; result.push_back(static_cast<char>(character)); }
    return result;
}
inline std::wstring wide(const std::string& value) { return std::wstring(value.begin(), value.end()); }
inline std::wstring directory() { return root() + L"\\" ID_MAINTENANCE; }
inline std::wstring lock_path() { return directory() + L"\\" ID_MAINTENANCE_LOCK; }
inline std::wstring image(HANDLE process) {
    wchar_t path[32768]; DWORD size = static_cast<DWORD>(std::size(path));
    return QueryFullProcessImageNameW(process, 0, path, &size) ? std::wstring(path, size) : std::wstring();
}

inline bool system_token(HANDLE token) {
    DWORD bytes = 0; GetTokenInformation(token, TokenUser, nullptr, 0, &bytes);
    std::vector<BYTE> data(bytes);
    bool ok = GetTokenInformation(token, TokenUser, data.data(), bytes, &bytes) != FALSE;
    PSID system = nullptr;
    if (ok) ok = ConvertStringSidToSidW(L"S-1-5-18", &system) &&
        EqualSid(reinterpret_cast<TOKEN_USER*>(data.data())->User.Sid, system);
    if (system) LocalFree(system);
    return ok;
}

inline bool system_process(HANDLE process) {
    HANDLE token = nullptr;
    if (!OpenProcessToken(process, TOKEN_QUERY, &token)) return false;
    bool ok = system_token(token);
    CloseHandle(token);
    return ok;
}

inline bool lock_handle(HANDLE handle) {
    if (GetFileType(handle) != FILE_TYPE_DISK) return false;
    wchar_t path[32768];
    DWORD size = GetFinalPathNameByHandleW(handle, path, static_cast<DWORD>(std::size(path)), FILE_NAME_NORMALIZED);
    if (!size || size >= std::size(path)) return false;
    std::wstring value(path, size);
    if (value.rfind(L"\\\\?\\", 0) == 0) value.erase(0, 4);
    BY_HANDLE_FILE_INFORMATION info{};
    return _wcsicmp(value.c_str(), lock_path().c_str()) == 0 && GetFileInformationByHandle(handle, &info) &&
        !(info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) && info.nNumberOfLinks == 1;
}

inline bool read_record(const std::wstring& path, admission::Object& object, bool journal_literals = false) {
    if (!protected_path(path)) return false;
    HANDLE file = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (file == INVALID_HANDLE_VALUE) return false;
    LARGE_INTEGER size{}; bool ok = GetFileSizeEx(file, &size) && size.QuadPart > 0 && size.QuadPart <= 8192;
    std::string text(ok ? static_cast<size_t>(size.QuadPart) : 0, '\0');
    DWORD count = 0;
    if (ok) ok = ReadFile(file, text.data(), static_cast<DWORD>(text.size()), &count, nullptr) && count == text.size();
    CloseHandle(file);
    return ok && admission::parse(text, object, journal_literals);
}

inline bool ensure_directory(const std::wstring& path, const wchar_t* acl, bool require_new = false) {
    if (!require_new && !protected_path(path)) return false;
    PSECURITY_DESCRIPTOR sd = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(acl, SDDL_REVISION_1, &sd, nullptr)) return false;
    SECURITY_ATTRIBUTES attributes{sizeof(attributes), sd, FALSE};
    const DWORD error = CreateDirectoryW(path.c_str(), &attributes) ? ERROR_SUCCESS : GetLastError();
    LocalFree(sd);
    if (error && (require_new || error != ERROR_ALREADY_EXISTS)) {
        SetLastError(error);
        return false;
    }
    // A new archive is validated by handle directly after creation.
    return require_new || protected_path(path);
}

inline bool absent(const std::wstring& path) {
    if (GetFileAttributesW(path.c_str()) != INVALID_FILE_ATTRIBUTES) return false;
    return GetLastError() == ERROR_FILE_NOT_FOUND;
}

// Windows Installer serializes MSI execution. The worker retains the exclusive
// maintenance lock through MSI, health and recovery; no guardian or lock copies
// are needed to defend against trusted administrators or SYSTEM.
inline int admit(const std::string& code, const std::string& hash, const std::string& remove, const std::string& remove_hash, bool system_caller) {
    if (!ensure_directory(root(), L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)")) return 4;
    if (!ensure_directory(directory(), L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;GRGX;;;BU)")) return 5;
    HANDLE lock = CreateFileW(lock_path().c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
        OPEN_ALWAYS, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (lock == INVALID_HANDLE_VALUE) {
        if (GetLastError() != ERROR_SHARING_VIOLATION) return 28;
        if (!system_caller) return 6;
        admission::Object record;
        if (!read_record(directory() + L"\\msi-authorization.json", record) || !admission::worker_shape(record)) return 36;
        if (!admission::matches(record, code, hash, remove, remove_hash)) return 37;
        return 0;
    }
    const bool valid = lock_handle(lock) && protected_handle(lock);
    // Keep the lock through both observations. Stale records still present
    // after recovery cannot authorize a new installation.
    int reason = 0;
    if (!valid) reason = 28;
    else if (!absent(directory() + L"\\pending.json")) reason = 38;
    else if (!absent(directory() + L"\\msi-authorization.json")) reason = 39;
    CloseHandle(lock);
    return reason;
}
}
