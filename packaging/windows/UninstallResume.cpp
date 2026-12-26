#include "UninstallReboot.h"
#include "CleanupPrivileges.h"
#include <shlobj.h>

namespace {
std::wstring name;
std::wstring directory;

DWORD consume() {
    using namespace uninstall_reboot;
    user_cleanup::Privileges privileges;
    if (!privileges.active()) return privileges.error();
    const auto queue_path = directory + L"\\" + queue_name;
    cloud_cleanup::Handles pins;
    DWORD failed = ERROR_FILE_NOT_FOUND;
    if (!uninstall::parents(queue_path, pins, [&](const auto&, const auto*, DWORD error) { failed = error; }))
        return failed;
    {
        uninstall::File queue(queue_path, FILE_READ_DATA | FILE_READ_ATTRIBUTES);
        if (queue.handle == INVALID_HANDLE_VALUE) {
            failed = GetLastError();
            if (!cloud_cleanup::missing(failed)) return failed;
            // A previous start already finished all entries and removed the
            // queue, but had not yet removed its service.
        } else {
            if (!uninstall::safe(queue_path, queue.handle, false, {})) return ERROR_FILE_INVALID;
            LARGE_INTEGER size{};
            if (!GetFileSizeEx(queue.handle, &size)) return GetLastError();
            if (size.QuadPart <= 0 || size.QuadPart > queue_limit) return ERROR_INVALID_DATA;
            std::vector<BYTE> bytes(static_cast<size_t>(size.QuadPart));
            DWORD read = 0;
            if (!ReadFile(queue.handle, bytes.data(), static_cast<DWORD>(bytes.size()), &read, nullptr))
                return GetLastError();
            std::vector<Entry> entries;
            if (read != bytes.size() || !decode(bytes, entries)) return ERROR_INVALID_DATA;

            // Attempt every entry. Leave the same immutable queue and a
            // stopped auto-start service if any object is still unavailable.
            DWORD pending = ERROR_SUCCESS;
            for (const auto& entry : entries) {
                const auto result = uninstall_reboot::remove(entry);
                if (result != ERROR_SUCCESS) pending = result;
            }
            if (pending != ERROR_SUCCESS) return pending;
        }
    }
    uninstall::File queue(queue_path, DELETE | FILE_READ_ATTRIBUTES);
    if (queue.handle != INVALID_HANDLE_VALUE) {
        if (!uninstall::safe(queue_path, queue.handle, false, {})) return ERROR_FILE_INVALID;
        if (!cloud_cleanup::erase(queue.handle)) return GetLastError();
    } else if (!cloud_cleanup::missing(GetLastError())) return GetLastError();

    SC_HANDLE manager = OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT);
    if (!manager) return GetLastError();
    SC_HANDLE service = OpenServiceW(manager, name.c_str(), DELETE);
    const auto opened = service ? ERROR_SUCCESS : GetLastError();
    const auto removed = !service ? opened : (DeleteService(service) ? ERROR_SUCCESS : GetLastError());
    if (service) CloseServiceHandle(service);
    CloseServiceHandle(manager);
    if (removed != ERROR_SUCCESS && removed != ERROR_SERVICE_MARKED_FOR_DELETE) return removed;

    // Only the unique privately staged image can be queued by name. This
    // executable is still mapped while servicing the first boot.
    const auto image = directory + L"\\" + runner_name;
    if (!MoveFileExW(image.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT)) return GetLastError();
    return MoveFileExW(directory.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT) ? ERROR_SUCCESS : GetLastError();
}

void WINAPI control(DWORD) {}

void WINAPI run(DWORD, LPWSTR*) {
    const auto handle = RegisterServiceCtrlHandlerW(name.c_str(), control);
    if (!handle) return;
    SERVICE_STATUS state{SERVICE_WIN32_OWN_PROCESS, SERVICE_RUNNING};
    SetServiceStatus(handle, &state);
    state.dwWin32ExitCode = consume();
    state.dwCurrentState = SERVICE_STOPPED;
    SetServiceStatus(handle, &state);
}

bool init() {
    using namespace uninstall_reboot;
    PWSTR program_files = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_ProgramFilesX64, 0, nullptr, &program_files))) return false;
    const std::wstring root(program_files);
    CoTaskMemFree(program_files);
    wchar_t module[32768]{};
    const DWORD size = GetModuleFileNameW(nullptr, module, static_cast<DWORD>(std::size(module)));
    if (!size || size >= std::size(module)) return false;
    const std::wstring path(module, size);
    const auto image = path.find_last_of(L'\\');
    if (image == std::wstring::npos || path.substr(image + 1) != runner_name || !canonical(path)) return false;
    directory = path.substr(0, image);
    const auto slash = directory.find_last_of(L'\\');
    if (slash == std::wstring::npos || _wcsicmp(directory.substr(0, slash).c_str(), root.c_str()) != 0) return false;
    name = directory.substr(slash + 1);
    if (name.rfind(prefix, 0) != 0) return false;
    const auto suffix = name.substr(std::size(prefix) - 1);
    GUID id{};
    wchar_t canonical_guid[39];
    return suffix.size() == 38 && SUCCEEDED(CLSIDFromString(suffix.c_str(), &id)) &&
        StringFromGUID2(id, canonical_guid, static_cast<int>(std::size(canonical_guid))) &&
        _wcsicmp(suffix.c_str(), canonical_guid) == 0;
}
}

int wmain() {
    if (!init()) return ERROR_INVALID_NAME;
    SERVICE_TABLE_ENTRYW table[] = {{name.data(), run}, {nullptr, nullptr}};
    return StartServiceCtrlDispatcherW(table) ? ERROR_SUCCESS : static_cast<int>(GetLastError());
}
