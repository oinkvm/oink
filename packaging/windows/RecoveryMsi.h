#pragma once
#include <windows.h>
#include <msi.h>
#include <msiquery.h>
#include <propidl.h>
#include <string>
#include <iterator>

namespace recovery_msi {
struct Handle {
    MSIHANDLE value{};
    ~Handle() { if (value) MsiCloseHandle(value); }
};

struct Identity {
    std::wstring product;
    std::wstring package;
};

inline Identity identity(const std::wstring& source) {
    Handle db, view, row, info;
    if (MsiOpenDatabaseW(source.c_str(), MSIDBOPEN_READONLY, &db.value) != ERROR_SUCCESS ||
        MsiDatabaseOpenViewW(db.value, L"SELECT `Value` FROM `Property` WHERE `Property`='ProductCode'", &view.value) != ERROR_SUCCESS ||
        MsiViewExecute(view.value, 0) != ERROR_SUCCESS || MsiViewFetch(view.value, &row.value) != ERROR_SUCCESS ||
        MsiGetSummaryInformationW(db.value, nullptr, 0, &info.value) != ERROR_SUCCESS) return {};
    wchar_t product[39]{}, package[39]{};
    DWORD product_size = static_cast<DWORD>(std::size(product));
    DWORD package_size = static_cast<DWORD>(std::size(package));
    UINT type = 0;
    // PID_REVNUMBER in the MSI Summary Information stream is PackageCode.
    if (MsiRecordGetStringW(row.value, 1, product, &product_size) != ERROR_SUCCESS || product_size != 38 ||
        MsiSummaryInfoGetPropertyW(info.value, 9, &type, nullptr, nullptr, package, &package_size) != ERROR_SUCCESS ||
        type != VT_LPSTR || package_size != 38) return {};
    return {std::wstring(product, product_size), std::wstring(package, package_size)};
}

inline DWORD copy(HANDLE source, const std::wstring& destination) {
    LARGE_INTEGER beginning{};
    if (!SetFilePointerEx(source, beginning, nullptr, FILE_BEGIN)) return GetLastError();
    const HANDLE file = CreateFileW(destination.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH, nullptr);
    if (file == INVALID_HANDLE_VALUE) return GetLastError();
    const auto result = [&]() -> DWORD {
        char buffer[65536];
        for (;;) {
            DWORD read = 0, written = 0;
            if (!ReadFile(source, buffer, sizeof(buffer), &read, nullptr)) return GetLastError();
            if (!read) break;
            if (!WriteFile(file, buffer, read, &written, nullptr)) return GetLastError();
            if (written != read) return ERROR_WRITE_FAULT;
        }
        return FlushFileBuffers(file) ? ERROR_SUCCESS : GetLastError();
    }();
    CloseHandle(file);
    if (result != ERROR_SUCCESS) DeleteFileW(destination.c_str());
    return result;
}

inline DWORD invoke(const std::wstring& input, bool remove, const std::wstring& properties = {},
                    const std::wstring& log = {}) {
    wchar_t system[MAX_PATH]{};
    const auto count = GetSystemDirectoryW(system, static_cast<UINT>(std::size(system)));
    if (!count || count >= std::size(system)) return ERROR_PATH_NOT_FOUND;
    const std::wstring system_path(system, count);
    const auto msi = system_path + L"\\msiexec.exe";
    std::wstring command = L"\"" + msi + L"\"" + (remove ? L" /x " : L" /i ") + L"\"" + input +
        L"\" /qn /norestart MSIRESTARTMANAGERCONTROL=Disable";
    if (!properties.empty()) command += L" " + properties;
    if (!log.empty()) command += L" /L*v \"" + log + L"\"";
    STARTUPINFOW startup{sizeof(startup)};
    PROCESS_INFORMATION process{};
    if (!CreateProcessW(msi.c_str(), command.data(), nullptr, nullptr, FALSE, 0, nullptr,
        system_path.c_str(), &startup, &process)) return GetLastError();
    CloseHandle(process.hThread);
    DWORD status = ERROR_INSTALL_FAILURE;
    if (WaitForSingleObject(process.hProcess, INFINITE) != WAIT_OBJECT_0 ||
        !GetExitCodeProcess(process.hProcess, &status)) status = GetLastError();
    CloseHandle(process.hProcess);
    return status;
}
}
