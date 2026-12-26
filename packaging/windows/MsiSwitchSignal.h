#pragma once
#include "MsiSignalObjects.h"
#include <array>
#include <cstring>

namespace msi_switch {

inline constexpr auto name = L"Oink.MSI.StartupSwitching.v1";
inline constexpr auto active_name = L"Oink.MSI.StartupSwitching.v1\\Active";
inline constexpr auto private_acl = L"O:SYG:SYD:P(A;;GA;;;SY)";
inline constexpr auto image_share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
inline constexpr std::array image_roles{ID_UI, ID_AGENT, ID_SERVICE_EXE, ID_CRASH_COLLECTOR};

struct RoleImage {
    FILE_ID_INFO file{};
    BOOL present = FALSE;
};
using Images = std::array<RoleImage, image_roles.size()>;

struct Handle {
    HANDLE value;
    explicit Handle(HANDLE handle = nullptr) : value(handle) {}
    ~Handle() { if (value) CloseHandle(value); }
    Handle(const Handle&) = delete;
    Handle& operator=(const Handle&) = delete;
};

inline std::wstring control_name(const wchar_t* role, const std::wstring& nonce) {
    return std::wstring(name) + L"\\" + role + L"." + nonce;
}

inline bool system_owner(HANDLE object) {
    PSID owner = nullptr;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    const DWORD result = GetSecurityInfo(object, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION,
        &owner, nullptr, nullptr, nullptr, &descriptor);
    const bool system = result == ERROR_SUCCESS && owner && IsWellKnownSid(owner, WinLocalSystemSid);
    if (descriptor) LocalFree(descriptor);
    return system;
}

inline bool same_image(const FILE_ID_INFO& first, const FILE_ID_INFO& second) {
    return first.VolumeSerialNumber == second.VolumeSerialNumber &&
        std::memcmp(first.FileId.Identifier, second.FileId.Identifier, sizeof(first.FileId.Identifier)) == 0;
}

inline DWORD capture_images(const std::wstring& directory, Images& images, cloud_cleanup::Handles& image_pins,
                            const cloud_cleanup::Report& report) {
    if (directory.empty()) return ERROR_PATH_NOT_FOUND;
    cloud_cleanup::Handles ancestors;
    if (!uninstall::parents(directory + L"\\" + image_roles.front(), ancestors, report)) {
        if (GetFileAttributesW(directory.c_str()) == INVALID_FILE_ATTRIBUTES && cloud_cleanup::missing(GetLastError()))
            return ERROR_SUCCESS;
        return ERROR_ACCESS_DENIED;
    }
    for (size_t index = 0; index < image_roles.size(); ++index) {
        const auto path = directory + L"\\" + image_roles[index];
        // Metadata-only access does not participate in Windows read/write/delete
        // share checks. Keep the file ID alive without reserving the name or
        // preventing MSI from reopening the image for replacement or rollback.
        uninstall::File file(path, READ_CONTROL | FILE_READ_ATTRIBUTES, image_share);
        if (file.handle == INVALID_HANDLE_VALUE) {
            const DWORD error = GetLastError();
            if (cloud_cleanup::missing(error)) continue;
            return error;
        }
        if (!uninstall::safe(path, file.handle, false, report) || !protected_handle(file.handle))
            return ERROR_ACCESS_DENIED;
        auto& image = images[index];
        if (!GetFileInformationByHandleEx(file.handle, FileIdInfo, &image.file, sizeof(image.file)))
            return GetLastError();
        image.present = TRUE;
        image_pins.values.push_back(file.release());
    }
    return ERROR_SUCCESS;
}

inline DWORD read_images(const std::wstring& nonce, Images& images) {
    Boundary boundary(name);
    if (!boundary.system()) return GetLastError();
    const Namespace space{OpenPrivateNamespaceW(boundary.value, name), 0};
    if (!space.value) return GetLastError();
    const Handle mapping(OpenFileMappingW(FILE_MAP_READ | READ_CONTROL, FALSE, control_name(L"Images", nonce).c_str()));
    if (!mapping.value) return GetLastError();
    if (!system_owner(mapping.value)) return ERROR_ACCESS_DENIED;
    const auto view = MapViewOfFile(mapping.value, FILE_MAP_READ, 0, 0, sizeof(images));
    if (!view) return GetLastError();
    std::memcpy(&images, view, sizeof(images));
    UnmapViewOfFile(view);
    return ERROR_SUCCESS;
}

inline DWORD host(const wchar_t* arguments) {
    std::wistringstream input(arguments);
    std::wstring nonce, extra;
    UINT_PTR ready_value = 0, transaction_value = 0;
    if (!(input >> nonce >> ready_value >> transaction_value) || input >> extra || !ready_value || !transaction_value ||
        admission::guid(maintenance::narrow(nonce)) != maintenance::narrow(nonce) || nonce.size() != 36)
        return ERROR_INVALID_PARAMETER;
    if (!maintenance::system_process(GetCurrentProcess())) return ERROR_ACCESS_DENIED;
    const Handle ready(reinterpret_cast<HANDLE>(ready_value)), transaction(reinterpret_cast<HANDLE>(transaction_value));
    if (WaitForSingleObject(transaction.value, 0) != WAIT_TIMEOUT) return ERROR_PROCESS_ABORTED;
    Security directory_permissions(directory_acl);
    Security active_permissions(active_acl);
    Security control_acl(private_acl);
    Boundary boundary(name);
    if (!directory_permissions.attributes.lpSecurityDescriptor || !active_permissions.attributes.lpSecurityDescriptor ||
        !control_acl.attributes.lpSecurityDescriptor || !boundary.system()) return GetLastError();
    // The alias alone does not identify a private namespace. Windows also
    // requires the boundary SID for creation, so a user's same-name object
    // cannot capture the SYSTEM event. Readers open the namespace read-only.
    Namespace space{CreatePrivateNamespaceW(&directory_permissions.attributes, boundary.value, name), PRIVATE_NAMESPACE_FLAG_DESTROY};
    if (!space.value) return GetLastError();
    Images originals{};
    cloud_cleanup::Handles image_pins;
    const DWORD capture = capture_images(root(), originals, image_pins,
        [](const std::wstring&, const wchar_t*, DWORD) {});
    if (capture != ERROR_SUCCESS) return capture;
    const Handle images(CreateFileMappingW(INVALID_HANDLE_VALUE, &control_acl.attributes, PAGE_READWRITE,
        0, static_cast<DWORD>(sizeof(originals)), control_name(L"Images", nonce).c_str()));
    if (!images.value) return GetLastError();
    if (GetLastError() == ERROR_ALREADY_EXISTS) return ERROR_ALREADY_EXISTS;
    const auto view = MapViewOfFile(images.value, FILE_MAP_WRITE, 0, 0, sizeof(originals));
    if (!view) return GetLastError();
    std::memcpy(view, &originals, sizeof(originals));
    UnmapViewOfFile(view);
    const Handle release(CreateEventW(&control_acl.attributes, TRUE, FALSE, control_name(L"Release", nonce).c_str()));
    if (!release.value) return GetLastError();
    const Handle lifetime(CreateMutexW(&control_acl.attributes, TRUE, control_name(L"Lifetime", nonce).c_str()));
    if (!lifetime.value) return GetLastError();
    DWORD result = ERROR_SUCCESS;
    {
        const Handle active(CreateEventW(&active_permissions.attributes, TRUE, FALSE, active_name));
        if (!active.value) return GetLastError();
        if (!SetEvent(ready.value)) return GetLastError();
        const HANDLE finish[]{release.value, transaction.value};
        if (WaitForMultipleObjects(static_cast<DWORD>(std::size(finish)), finish, FALSE, INFINITE) == WAIT_FAILED)
            result = GetLastError();
    }
    // Release first drops Active, then hands off the lifetime mutex. A commit
    // can therefore reopen Oink without racing the old gate. Forced exit
    // abandons the mutex and closes the namespace and event in the kernel.
    ClosePrivateNamespace(space.value, space.flags);
    space.value = nullptr;
    ReleaseMutex(lifetime.value);
    return result;
}

inline DWORD release(const std::wstring& nonce) {
    Boundary boundary(name);
    if (!boundary.system()) return GetLastError();
    const Namespace space{OpenPrivateNamespaceW(boundary.value, name), 0};
    if (!space.value) {
        const DWORD error = GetLastError();
        return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND ? ERROR_SUCCESS : error;
    }
    const Handle signal(OpenEventW(EVENT_MODIFY_STATE | READ_CONTROL, FALSE, control_name(L"Release", nonce).c_str()));
    if (!signal.value) {
        const DWORD error = GetLastError();
        return error == ERROR_FILE_NOT_FOUND ? ERROR_SUCCESS : error;
    }
    if (!system_owner(signal.value)) return ERROR_ACCESS_DENIED;
    const Handle lifetime(OpenMutexW(SYNCHRONIZE | MUTEX_MODIFY_STATE, FALSE, control_name(L"Lifetime", nonce).c_str()));
    if (!lifetime.value) {
        const DWORD error = GetLastError();
        return error == ERROR_FILE_NOT_FOUND ? ERROR_SUCCESS : error;
    }
    if (!SetEvent(signal.value)) return GetLastError();
    const DWORD result = WaitForSingleObject(lifetime.value, INFINITE);
    if (result == WAIT_FAILED) return GetLastError();
    ReleaseMutex(lifetime.value);
    return ERROR_SUCCESS;
}

struct ChildAttributes {
    std::vector<BYTE> bytes;
    LPPROC_THREAD_ATTRIBUTE_LIST value = nullptr;
    bool inherit(HANDLE (&handles)[2]) {
        SIZE_T length = 0;
        InitializeProcThreadAttributeList(nullptr, 1, 0, &length);
        bytes.resize(length);
        auto list = reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(bytes.data());
        if (!length || !InitializeProcThreadAttributeList(list, 1, 0, &length)) return false;
        value = list;
        return UpdateProcThreadAttribute(value, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles, sizeof(handles), nullptr, nullptr) != FALSE;
    }
    ~ChildAttributes() { if (value) DeleteProcThreadAttributeList(value); }
};

inline DWORD begin(MSIHANDLE install, const std::wstring& nonce) {
    // On RESUME, Windows Installer can replay CLIENTPROCESSID from the
    // interrupted invocation. A new client's live PID is lost on this path.
    // https://learn.microsoft.com/windows/win32/msi/resume
    // Bind the holder to the SYSTEM custom-action host actually executing
    // this deferred action. The helper needs only SYNCHRONIZE on that object.
    const HANDLE execution_host = GetCurrentProcess();
    if (!maintenance::system_process(execution_host)) return ERROR_ACCESS_DENIED;
    HANDLE inherited = nullptr;
    if (!DuplicateHandle(execution_host, execution_host, execution_host, &inherited,
                         SYNCHRONIZE, TRUE, 0)) return GetLastError();
    const Handle transaction(inherited);
    SECURITY_ATTRIBUTES inheritable{sizeof(inheritable), nullptr, TRUE};
    const Handle ready(CreateEventW(&inheritable, TRUE, FALSE, nullptr));
    if (!ready.value) return GetLastError();
    HANDLE transfer[]{ready.value, transaction.value};
    ChildAttributes attributes;
    if (!attributes.inherit(transfer)) return GetLastError();
    // Run this exact Windows Installer Binary-table DLL, which MSI has
    // expanded before replacing any files. No program-directory executable
    // or service is needed and there is no extra package file to retire.
    static int module_anchor;
    HMODULE module = nullptr;
    wchar_t binary[32768], system[MAX_PATH];
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                            reinterpret_cast<LPCWSTR>(&module_anchor), &module)) return GetLastError();
    const DWORD length = GetModuleFileNameW(module, binary, static_cast<DWORD>(std::size(binary)));
    if (!length || length >= std::size(binary)) return GetLastError();
    auto report = [&](const std::wstring& path, const wchar_t* operation, DWORD error) {
        diagnostic(install, path + L": " + operation + L"; Windows error=" + std::to_wstring(error));
    };
    cloud_cleanup::Handles module_parents;
    if (!uninstall::parents(binary, module_parents, report)) return ERROR_ACCESS_DENIED;
    // Unlike a metadata-only file handle, FILE_READ_DATA enforces sharing
    // against replacement until the child has mapped this exact DLL.
    const uninstall::File module_file(binary, READ_CONTROL | FILE_READ_DATA | FILE_READ_ATTRIBUTES);
    if (module_file.handle == INVALID_HANDLE_VALUE) return GetLastError();
    if (!uninstall::safe(binary, module_file.handle, false, report) || !protected_handle(module_file.handle))
        return ERROR_ACCESS_DENIED;
    const UINT system_length = GetSystemDirectoryW(system, static_cast<UINT>(std::size(system)));
    if (!system_length || system_length >= std::size(system)) return GetLastError();
    const auto launcher = std::wstring(system) + L"\\rundll32.exe";
    auto command = L"\"" + launcher + L"\" \"" + binary + L"\",MsiSwitchSignalHost " + nonce + L" " +
        std::to_wstring(reinterpret_cast<UINT_PTR>(ready.value)) + L" " + std::to_wstring(reinterpret_cast<UINT_PTR>(transaction.value));
    STARTUPINFOEXW startup{};
    startup.StartupInfo.cb = sizeof(startup);
    startup.lpAttributeList = attributes.value;
    PROCESS_INFORMATION child{};
    if (!CreateProcessW(launcher.c_str(), command.data(), nullptr, nullptr, TRUE,
        EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW, nullptr, system, &startup.StartupInfo, &child)) return GetLastError();
    const Handle helper(child.hProcess), thread(child.hThread);
    const HANDLE started[]{ready.value, helper.value};
    const DWORD result = WaitForMultipleObjects(static_cast<DWORD>(std::size(started)), started, FALSE, INFINITE);
    if (result == WAIT_OBJECT_0 && WaitForSingleObject(helper.value, 0) == WAIT_TIMEOUT) {
        diagnostic(install, L"MSI startup signal ready; holder PID=" + std::to_wstring(child.dwProcessId) +
            L"; installer execution host PID=" + std::to_wstring(GetCurrentProcessId()));
        return ERROR_SUCCESS;
    }
    if (result == WAIT_FAILED) return GetLastError();
    DWORD exit_code = 0;
    if (GetExitCodeProcess(helper.value, &exit_code) && exit_code != ERROR_SUCCESS && exit_code != STILL_ACTIVE) return exit_code;
    return ERROR_PROCESS_ABORTED;
}

}
