#pragma once
#include "UninstallReboot.h"
#include <aclapi.h>

namespace uninstall_reboot {

inline bool trusted_program_parent(HANDLE directory, bool volume_root) {
    PSID owner = nullptr;
    PACL acl = nullptr;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    PSID installer = nullptr;
    struct Release {
        HLOCAL value;
        ~Release() { LocalFree(value); }
    };
    if (!ConvertStringSidToSidW(L"S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464", &installer))
        return false;
    Release installer_sid{installer};
    const auto trusted = [installer](PSID sid) {
        return sid && (IsWellKnownSid(sid, WinLocalSystemSid) || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) ||
            EqualSid(sid, installer));
    };
    const DWORD security = GetSecurityInfo(directory, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        &owner, nullptr, &acl, nullptr, &descriptor);
    Release security_descriptor{descriptor};
    if (security != ERROR_SUCCESS || !trusted(owner) || !acl) return false;
    constexpr DWORD changes = FILE_WRITE_DATA | FILE_WRITE_EA | FILE_DELETE_CHILD | FILE_WRITE_ATTRIBUTES |
        DELETE | WRITE_DAC | WRITE_OWNER;
    GENERIC_MAPPING mapping{FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_GENERIC_EXECUTE, FILE_ALL_ACCESS};
    for (DWORD i = 0; i < acl->AceCount; ++i) {
        void* item = nullptr;
        if (!GetAce(acl, i, &item)) return false;
        const auto ace = static_cast<ACCESS_ALLOWED_ACE*>(item);
        if ((ace->Header.AceFlags & INHERIT_ONLY_ACE) || ace->Header.AceType == ACCESS_DENIED_ACE_TYPE) continue;
        if (ace->Header.AceType != ACCESS_ALLOWED_ACE_TYPE) return false;
        DWORD mask = ace->Mask;
        MapGenericMask(&mask, &mapping);
        if ((mask & (changes | (volume_root ? 0 : FILE_APPEND_DATA))) && !trusted(&ace->SidStart)) return false;
    }
    return true;
}

inline bool pin_program_files(const std::wstring& path, cloud_cleanup::Handles& pins,
                              bool approved_volume = false) {
    if (!canonical(path)) return false;
    size_t end = 3;
    for (;;) {
        recovery::Boundary part;
        if (!part.pin(path.substr(0, end))) return false;
        if (!(approved_volume && end == 3) && !trusted_program_parent(part.handle, end == 3)) return false;
        pins.values.push_back(part.handle);
        part.handle = INVALID_HANDLE_VALUE;
        if (end == path.size()) return true;
        end = path.find(L'\\', end == 3 ? end : end + 1);
        if (end == std::wstring::npos) end = path.size();
    }
}

// The caller pins and verifies the Program Files ancestors until this returns.
// The identifier is fresh and its private DACL is applied at creation.
inline DWORD save(const std::wstring& path, const void* bytes, DWORD size) {
    HANDLE file = CreateFileW(path.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH, nullptr);
    if (file == INVALID_HANDLE_VALUE) return GetLastError();
    DWORD written = 0;
    DWORD result = ERROR_SUCCESS;
    if (!WriteFile(file, bytes, size, &written, nullptr) || !FlushFileBuffers(file)) result = GetLastError();
    else if (written != size) result = ERROR_WRITE_FAULT;
    CloseHandle(file);
    return result;
}

inline DWORD stage(HMODULE module, const std::wstring& base, const std::vector<Entry>& entries,
                   std::wstring& name, const cloud_cleanup::Report& report) {
    if (!module) return ERROR_MOD_NOT_FOUND;
    const auto found = FindResourceW(module, MAKEINTRESOURCEW(resource_id), RT_RCDATA);
    if (!found) return GetLastError();
    const auto size = SizeofResource(module, found);
    const auto resource = LoadResource(module, found);
    const auto image = resource ? LockResource(resource) : nullptr;
    if (!size || !image) return ERROR_RESOURCE_DATA_NOT_FOUND;
    const auto bytes = encode(entries);
    if (bytes.empty()) return ERROR_BUFFER_OVERFLOW;

    GUID id{};
    wchar_t guid[39];
    if (FAILED(CoCreateGuid(&id)) || !StringFromGUID2(id, guid, static_cast<int>(std::size(guid))))
        return ERROR_GEN_FAILURE;
    name = prefix + std::wstring(guid);
    const auto directory = base + L"\\" + name;
    PSECURITY_DESCRIPTOR acl = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
        L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", SDDL_REVISION_1, &acl, nullptr)) return GetLastError();
    SECURITY_ATTRIBUTES permissions{sizeof(permissions), acl, FALSE};
    const auto created = CreateDirectoryW(directory.c_str(), &permissions);
    const auto result = created ? ERROR_SUCCESS : GetLastError();
    LocalFree(acl);
    if (!created) return result;

    const auto runner = directory + L"\\" + runner_name;
    const auto queue = directory + L"\\" + queue_name;
    const auto staged = [&]() -> DWORD {
        recovery::Boundary pin;
        if (!pin.pin(directory)) return ERROR_ACCESS_DENIED;
        DWORD status = save(runner, image, size);
        if (status != ERROR_SUCCESS) return status;
        status = save(queue, bytes.data(), static_cast<DWORD>(bytes.size()));
        if (status != ERROR_SUCCESS) return status;
        SC_HANDLE manager = OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CREATE_SERVICE);
        if (!manager) return GetLastError();
        const auto command = L"\"" + runner + L"\"";
        SC_HANDLE service = CreateServiceW(manager, name.c_str(), name.c_str(), DELETE, SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START, SERVICE_ERROR_IGNORE, command.c_str(), nullptr, nullptr, nullptr, nullptr, nullptr);
        status = service ? ERROR_SUCCESS : GetLastError();
        if (service) {
            HKEY system = nullptr;
            status = static_cast<DWORD>(RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SYSTEM", 0, KEY_QUERY_VALUE, &system));
            if (status == ERROR_SUCCESS) {
                status = static_cast<DWORD>(RegFlushKey(system));
                RegCloseKey(system);
            }
            if (status != ERROR_SUCCESS && !DeleteService(service)) {
                cloud_cleanup::failed(report, name, L"retract unconfirmed reboot service", GetLastError());
                // There may still be a registered startup command. Leave
                // the protected image and its original queue intact.
                CloseServiceHandle(service);
                CloseServiceHandle(manager);
                return ERROR_IO_PENDING;
            }
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
        return status;
    }();
    if (staged != ERROR_SUCCESS && staged != ERROR_IO_PENDING) {
        DeleteFileW(queue.c_str());
        DeleteFileW(runner.c_str());
        RemoveDirectoryW(directory.c_str());
    }
    return staged;
}

}
