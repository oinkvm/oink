#pragma once
#include "ManualRecoveryStorage.h"
#include "RecoveryMsi.h"

namespace manual_recovery {
inline DWORD stage(HMODULE module, const std::wstring& base, const std::wstring& name,
                   const std::wstring& source, const std::string& hash, const std::string& intent) {
    cloud_cleanup::Handles parents;
    if (!uninstall_reboot::pin_program_files(base, parents)) return ERROR_ACCESS_DENIED;
    const auto found = FindResourceW(module, MAKEINTRESOURCEW(resource_id), RT_RCDATA);
    if (!found) return GetLastError();
    const auto size = SizeofResource(module, found);
    const auto resource = LoadResource(module, found);
    const auto image = resource ? LockResource(resource) : nullptr;
    if (!size || !image) return ERROR_RESOURCE_DATA_NOT_FOUND;

    const bool removing = intent == removal_intent;
    cloud_cleanup::Handles source_parents;
    if (removing) {
        const auto parent = source.find_last_of(L'\\');
        if (parent == std::wstring::npos || !uninstall_reboot::pin_program_files(source.substr(0, parent), source_parents))
            return ERROR_ACCESS_DENIED;
    }
    // During /x the Installer still has the protected cached database open.
    // Allow its existing share mode and compare the copied bytes to the same
    // authenticated source handle. The boot runner checks the saved package.
    uninstall::File original(source, GENERIC_READ | (removing ? READ_CONTROL : 0),
        removing ? FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE : FILE_SHARE_READ);
    if (original.handle == INVALID_HANDLE_VALUE) return GetLastError();
    if (removing ? !owned_file(source, original.handle) : !uninstall::safe(source, original.handle, false, {}))
        return ERROR_FILE_INVALID;
    const auto source_hash = installer_hash::sha256(original.handle);
    if (source_hash.empty() || source_hash != hash) return ERROR_FILE_INVALID;
    const auto dir = base + L"\\" + name;
    PSECURITY_DESCRIPTOR acl = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
        L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", SDDL_REVISION_1, &acl, nullptr)) return GetLastError();
    SECURITY_ATTRIBUTES permissions{sizeof(permissions), acl, FALSE};
    const auto created = CreateDirectoryW(dir.c_str(), &permissions);
    const auto last = GetLastError();
    LocalFree(acl);
    if (!created) return last;

    const auto result = [&]() -> DWORD {
        recovery::Boundary pin;
        if (!pin.pin(dir) || !uninstall_reboot::trusted_program_parent(pin.handle, false)) return ERROR_ACCESS_DENIED;
        const auto copy = dir + L"\\" + media;
        // Copy from the validated handle so the new file inherits the
        // private destination ACL and does not reopen the caller's name.
        if (const auto copied = recovery_msi::copy(original.handle, copy); copied != ERROR_SUCCESS) return copied;
        {
            uninstall::File file(copy, GENERIC_READ | READ_CONTROL);
            if (!owned_file(copy, file.handle) || installer_hash::sha256(file.handle) != source_hash) return ERROR_FILE_INVALID;
        }
        const auto record = source_hash + intent;
        auto status = uninstall_reboot::save(dir + L"\\" + receipt, record.data(), static_cast<DWORD>(record.size()));
        if (status != ERROR_SUCCESS) return status;
        status = uninstall_reboot::save(dir + L"\\" + executable, image, size);
        if (status != ERROR_SUCCESS) return status;
        // Force the same volume's namespace and the protected bytes to disk
        // before arming SCM. A later InstallFiles interruption must retain
        // both the exact approved media and its auto-start registration.
        status = flush_volume(dir);
        if (status != ERROR_SUCCESS) return status;
        Service manager(OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CREATE_SERVICE));
        if (!manager.handle) return GetLastError();
        Service service(CreateServiceW(manager.handle, name.c_str(), name.c_str(), DELETE | WRITE_DAC, SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START, SERVICE_ERROR_IGNORE, command(dir).c_str(), nullptr, nullptr, nullptr, nullptr, nullptr));
        if (!service.handle) return GetLastError();
        if (removing) {
            PSECURITY_DESCRIPTOR descriptor = nullptr;
            // An interactive Installer client may notify the protected
            // runner after InstallFinalize. Same-boot entry only retires a
            // completed removal; it cannot run a new MSI operation.
            if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
                L"D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;CCRP;;;IU)", SDDL_REVISION_1, &descriptor, nullptr)) {
                status = GetLastError();
            } else {
                const auto ok = SetServiceObjectSecurity(service.handle, DACL_SECURITY_INFORMATION, descriptor);
                status = ok ? ERROR_SUCCESS : GetLastError();
                LocalFree(descriptor);
            }
        }
        if (status == ERROR_SUCCESS) status = mark_boot(name);
        if (status == ERROR_SUCCESS) status = flush_system();
        if (status != ERROR_SUCCESS && !DeleteService(service.handle)) return ERROR_IO_PENDING;
        return status;
    }();
    if (result != ERROR_SUCCESS && result != ERROR_IO_PENDING) remove_directory(dir, false);
    return result;
}
}
