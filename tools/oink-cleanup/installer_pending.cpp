#include "cleanup.h"
#include "InstallerRollback.h"
#include "InstallerBarrier.h"
#include <aclapi.h>
#include <msi.h>

namespace {
constexpr auto scriptsKey = L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Installer\\Rollback\\Scripts";

using installer_barrier::Ownership;

struct Pending {
    Ownership ownership;
    Text item;
    DWORD error = ERROR_SUCCESS;
};

bool scriptPath(const Text& path) {
    constexpr auto directory = L":\\Config.Msi\\";
    constexpr size_t first = 14;
    if (path.size() <= first + 4 || !equal(path.substr(1, first - 1), directory) ||
        !equal(path.substr(path.size() - 4), L".rbs")) return false;
    const auto name = path.substr(first, path.size() - first - 4);
    return hex(name, name.size()) && GetDriveTypeW(path.substr(0, 3).c_str()) == DRIVE_FIXED;
}

bool protectedScriptObject(HANDLE handle) {
    PSID owner = nullptr;
    PACL dacl = nullptr;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    const auto error = GetSecurityInfo(handle, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        &owner, nullptr, &dacl, nullptr, &descriptor);
    struct Free {
        PSECURITY_DESCRIPTOR value;
        ~Free() { LocalFree(value); }
    } release{descriptor};
    const auto trusted = [](PSID sid) {
        return sid && (IsWellKnownSid(sid, WinLocalSystemSid) || IsWellKnownSid(sid, WinBuiltinAdministratorsSid));
    };
    if (error || !trusted(owner) || !dacl) return false;
    constexpr auto changes = FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_WRITE_EA | FILE_DELETE_CHILD |
        FILE_WRITE_ATTRIBUTES | DELETE | WRITE_DAC | WRITE_OWNER;
    GENERIC_MAPPING mapping{FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_GENERIC_EXECUTE, FILE_ALL_ACCESS};
    for (DWORD index = 0; index < dacl->AceCount; ++index) {
        void* raw = nullptr;
        if (!GetAce(dacl, index, &raw)) return false;
        const auto* ace = static_cast<const ACCESS_ALLOWED_ACE*>(raw);
        if (ace->Header.AceType == ACCESS_DENIED_ACE_TYPE) continue;
        if (ace->Header.AceType != ACCESS_ALLOWED_ACE_TYPE) return false;
        auto mask = ace->Mask;
        MapGenericMask(&mask, &mapping);
        if ((mask & changes) && !trusted(const_cast<DWORD*>(&ace->SidStart))) return false;
    }
    return true;
}

Pending inspectPendingInstaller() {
    Key key;
    const auto opened = openRegistry(HKEY_LOCAL_MACHINE, scriptsKey, KEY_READ, key);
    if (missing(opened)) return {Ownership::none, {}};
    if (opened != ERROR_SUCCESS) return {Ownership::unknown, scriptsKey, static_cast<DWORD>(opened)};
    DWORD subkeys = 0, values = 0;
    const auto counts = RegQueryInfoKeyW(key, nullptr, nullptr, nullptr, &subkeys, nullptr, nullptr,
        &values, nullptr, nullptr, nullptr, nullptr);
    if (counts != ERROR_SUCCESS) return {Ownership::unknown, scriptsKey, static_cast<DWORD>(counts)};
    if (!subkeys && !values) return {Ownership::none, {}};
    if (subkeys || values != 2) return {Ownership::unknown, scriptsKey, ERROR_INVALID_DATA};

    Text primary, lower;
    for (DWORD index = 0; index < values; ++index) {
        wchar_t buffer[MAX_PATH]{};
        DWORD length = ARRAYSIZE(buffer), type = 0, timestamp = 0, bytes = sizeof(timestamp);
        const auto status = RegEnumValueW(key, index, buffer, &length, nullptr, &type,
            reinterpret_cast<BYTE*>(&timestamp), &bytes);
        if (status != ERROR_SUCCESS) return {Ownership::unknown, scriptsKey, static_cast<DWORD>(status)};
        if (type != REG_DWORD || bytes != sizeof(timestamp))
            return {Ownership::unknown, scriptsKey, ERROR_INVALID_DATA};
        const Text path(buffer, length);
        if (scriptPath(path)) primary = path;
        else if (path.size() > 3 && equal(path.substr(path.size() - 3), L"Low") &&
                 scriptPath(path.substr(0, path.size() - 3))) lower = path;
        else return {Ownership::unknown, scriptsKey, ERROR_INVALID_DATA};
    }
    if (primary.empty() || !equal(lower, primary + L"Low"))
        return {Ownership::unknown, scriptsKey, ERROR_INVALID_DATA};

    // Pin the exact registered script while reading it. The engine owns both
    // the registry and the filesystem entries, so this probe only reads.
    Report probe(true, false);
    std::vector<File> pins;
    if (!plainFile(probe, primary, pins, FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL, FILE_SHARE_READ))
        return {Ownership::unknown, primary, ERROR_CANT_ACCESS_FILE};
    const auto directory = primary.substr(0, primary.find_last_of(L'\\'));
    const auto parent = openMetadata(directory, READ_CONTROL, FILE_SHARE_READ);
    if (!parent || !protectedScriptObject(parent) || !protectedScriptObject(pins.back()))
        return {Ownership::unknown, primary, ERROR_ACCESS_DENIED};

    char header[4096];
    DWORD length = 0;
    if (!ReadFile(pins.back(), header, sizeof(header), &length, nullptr))
        return {Ownership::unknown, primary, GetLastError()};
    const auto product = oink_installer_rollback::productInfo(std::string_view(header, length));
    if (product.code.empty()) return {Ownership::unknown, primary, ERROR_INVALID_DATA};
    const Text code(product.code.begin(), product.code.end());
    bool owned = false;
    const auto matched = matchInstallerProductCode(code, product.build, owned);
    if (matched != ERROR_SUCCESS) return {Ownership::unknown, primary, matched};
    return {owned ? Ownership::oink : Ownership::other, primary};
}

void pendingFailure(Report& report, const Pending& pending, InstallerOutcome outcome, Message label,
                    const wchar_t* operation, DWORD status) {
    report.installerOutcome = outcome;
    report.line(Message::retained, tr(label));
    report.failure(pending.item, operation, status, false);
}

// _MSIExecute covers active execute sequences. A suspended transaction may
// have released it while retaining InProgress or rollback scripts. Never
// start MSI to probe that state: even a failed /x can replay a rollback.
DWORD executionStatus() {
    File mutex(OpenMutexW(SYNCHRONIZE | MUTEX_MODIFY_STATE, FALSE, L"Global\\_MSIExecute"));
    if (mutex) {
        const DWORD waited = WaitForSingleObject(mutex, 0);
        if (waited == WAIT_TIMEOUT) return ERROR_INSTALL_ALREADY_RUNNING;
        if (waited == WAIT_FAILED) return GetLastError();
        if (!ReleaseMutex(mutex)) return GetLastError();
        if (waited != WAIT_OBJECT_0) return ERROR_INSTALL_SUSPEND;
    } else if (const auto error = GetLastError(); error != ERROR_FILE_NOT_FOUND) {
        return error;
    }
    Key key;
    const auto opened = openRegistry(HKEY_LOCAL_MACHINE,
        L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Installer\\InProgress", KEY_READ, key);
    if (missing(opened)) return ERROR_SUCCESS;
    return opened == ERROR_SUCCESS ? ERROR_INSTALL_SUSPEND : static_cast<DWORD>(opened);
}
}

bool installerIdle(Report& report) {
    const auto status = executionStatus();
    using installer_barrier::Execution;
    const bool busy = status == ERROR_INSTALL_ALREADY_RUNNING;
    const auto execution = status == ERROR_SUCCESS ? Execution::idle : busy ? Execution::busy : Execution::unknown;
    const auto pending = execution == Execution::idle ? inspectPendingInstaller() : Pending{Ownership::unknown, L"Windows Installer"};
    if (installer_barrier::can_clean(execution, pending.ownership)) return true;
    if (execution != Execution::idle) {
        pendingFailure(report, pending,
            busy ? InstallerOutcome::busy : InstallerOutcome::unknown,
            busy ? Message::installerBusy : Message::installerUnknown, L"Check installer execution", status);
        return false;
    }
    const auto label = pending.ownership == Ownership::oink ? Message::installerUnfinished :
        pending.ownership == Ownership::other ? Message::installerForeign : Message::installerUnknown;
    pendingFailure(report, pending, InstallerOutcome::unfinished, label,
        L"Windows Installer Rollback Scripts", pending.error ? pending.error : ERROR_INSTALL_SUSPEND);
    return false;
}
