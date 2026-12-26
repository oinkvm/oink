#include "cleanup.h"
#include "inventory.h"
#include <bcrypt.h>
#include <setupapi.h>
#include <newdev.h>

namespace {
constexpr auto receipt = L"SOFTWARE\\Oink\\Microphone";
// SHA-256 of vbMmeCable64_win10.inf in the same hash-pinned Pack45 archive
// as the ownership receipt. No staged driver or vendor executable is required.
constexpr auto infHash = L"61c857be74831cc299d9be62f8d49d137f14063454fc54f859d5bc9b4b813daf";
constexpr auto version = L"3.3.1.7";

struct Devices {
    HDEVINFO value = SetupDiGetClassDevsW(nullptr, nullptr, nullptr, DIGCF_ALLCLASSES | DIGCF_PRESENT);
    ~Devices() { if (value != INVALID_HANDLE_VALUE) SetupDiDestroyDeviceInfoList(value); }
};

bool cableDevice(HDEVINFO devices, SP_DEVINFO_DATA& device, const Text& id) {
    if (starts(id, L"ROOT\\VBAUDIOVACWDM")) return true;
    wchar_t hardware[8192]{};
    DWORD type = 0;
    if (!SetupDiGetDeviceRegistryPropertyW(devices, &device, SPDRP_HARDWAREID, &type,
            reinterpret_cast<BYTE*>(hardware), sizeof(hardware), nullptr) || type != REG_MULTI_SZ) return false;
    for (auto* item = hardware; item < std::end(hardware) - 1 && *item; item += wcslen(item) + 1)
        if (equal(item, L"VBAudioVACWDM")) return true;
    return false;
}

bool hashMatches(Report& report, const Text& path) {
    File file(CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    if (!file) {
        report.failure(path, L"CreateFile(INF)", GetLastError());
        return false;
    }
    BYTE data[65536], hash[32];
    DWORD bytes = 0;
    if (!ReadFile(file, data, sizeof(data), &bytes, nullptr)) {
        report.failure(path, L"ReadFile(INF)", GetLastError());
        return false;
    }
    const auto status = BCryptHash(BCRYPT_SHA256_ALG_HANDLE, nullptr, 0, data, bytes, hash, sizeof(hash));
    if (status < 0) {
        report.failure(path, L"BCryptHash", static_cast<DWORD>(status));
        return false;
    }
    Text digest;
    for (const auto byte : hash) {
        constexpr auto alphabet = L"0123456789abcdef";
        digest += alphabet[byte >> 4];
        digest += alphabet[byte & 15];
    }
    if (bytes < sizeof(data) && equal(digest, infHash)) return true;
    report.failure(path, L"VB-CABLE INF SHA-256 ownership", ERROR_INVALID_DATA);
    return false;
}
}

bool cleanMicrophone(Report& report) {
    Key key;
    const auto opened = openRegistry(HKEY_LOCAL_MACHINE, receipt, KEY_READ, key);
    if (missing(opened)) return true;
    if (opened != ERROR_SUCCESS) {
        report.failure(receipt, L"RegOpenKeyEx", opened);
        return false;
    }
    const auto archive = registryString(HKEY_LOCAL_MACHINE, receipt, L"Archive");
    const auto id = registryString(HKEY_LOCAL_MACHINE, receipt, L"Device");
    const auto inf = registryString(HKEY_LOCAL_MACHINE, receipt, L"Inf");
    const auto driverVersion = registryString(HKEY_LOCAL_MACHINE, receipt, L"Version");
    if (!equal(archive, own::micArchive) || id.empty() || !equal(driverVersion, version) ||
        inf.size() < 8 || !starts(inf, L"oem") || !equal(inf.substr(inf.size() - 4), L".inf") ||
        inf.substr(3, inf.size() - 7).find_first_not_of(L"0123456789") != Text::npos) {
        report.failure(receipt, L"VB-CABLE ownership receipt", ERROR_INVALID_DATA);
        return false;
    }
    File operation(CreateMutexW(nullptr, FALSE, L"Global\\OinkMicrophoneInstaller"));
    if (!operation) {
        report.failure(receipt, L"CreateMutex(VB-CABLE)", GetLastError());
        return false;
    }
    const auto locked = WaitForSingleObject(operation, 0);
    if (locked != WAIT_OBJECT_0 && locked != WAIT_ABANDONED) {
        report.failure(receipt, L"WaitForSingleObject(VB-CABLE)", locked == WAIT_TIMEOUT ? ERROR_BUSY : GetLastError());
        return false;
    }
    struct Unlock {
        HANDLE handle;
        ~Unlock() { ReleaseMutex(handle); }
    } unlock{operation};
    Devices devices;
    if (devices.value == INVALID_HANDLE_VALUE) {
        report.failure(receipt, L"SetupDiGetClassDevs", GetLastError());
        return false;
    }
    SP_DEVINFO_DATA matched{};
    unsigned cables = 0;
    for (DWORD index = 0;; ++index) {
        SP_DEVINFO_DATA device{};
        device.cbSize = sizeof(device);
        if (!SetupDiEnumDeviceInfo(devices.value, index, &device)) {
            const auto error = GetLastError();
            if (error == ERROR_NO_MORE_ITEMS) break;
            report.failure(receipt, L"SetupDiEnumDeviceInfo", error);
            return false;
        }
        wchar_t instance[4096];
        if (!SetupDiGetDeviceInstanceIdW(devices.value, &device, instance, ARRAYSIZE(instance), nullptr)) {
            report.failure(receipt, L"SetupDiGetDeviceInstanceId", GetLastError());
            return false;
        }
        if (!cableDevice(devices.value, device, instance)) continue;
        ++cables;
        if (equal(id, instance)) matched = device;
    }
    if ((cables && !matched.cbSize) || cables > 1) {
        report.failure(receipt, L"VB-CABLE live device ownership", ERROR_INVALID_DATA);
        return false;
    }
    if (matched.cbSize) {
        Key driver;
        *driver.address() = SetupDiOpenDevRegKey(devices.value, &matched, DICS_FLAG_GLOBAL, 0, DIREG_DRV, KEY_QUERY_VALUE);
        if (*driver.address() == reinterpret_cast<HKEY>(INVALID_HANDLE_VALUE)) {
            *driver.address() = nullptr;
            report.failure(id, L"SetupDiOpenDevRegKey", GetLastError());
            return false;
        }
        if (!equal(inf, registryString(driver, L"", L"InfPath")) ||
            !equal(driverVersion, registryString(driver, L"", L"DriverVersion"))) {
            report.failure(id, L"VB-CABLE installed driver ownership", ERROR_INVALID_DATA);
            return false;
        }
    }
    wchar_t windows[MAX_PATH];
    if (!GetWindowsDirectoryW(windows, ARRAYSIZE(windows))) {
        report.failure(inf, L"GetWindowsDirectory", GetLastError());
        return false;
    }
    const auto published = join(join(windows, L"INF"), inf);
    {
        const auto errors = report.errors;
        std::vector<File> pins;
        if (!plainFile(report, published, pins)) {
            if (report.errors != errors) return false;
            if (!matched.cbSize) return true;
            report.failure(published, L"VB-CABLE published INF", ERROR_FILE_NOT_FOUND);
            return false;
        }
        if (!hashMatches(report, published)) return false;
    }
    if (report.dry) {
        report.line(Message::found, L"VB-CABLE " + id + L" / " + inf);
        return true;
    }
    BOOL reboot = FALSE;
    if (matched.cbSize) {
        if (!DiUninstallDevice(nullptr, devices.value, &matched, 0, &reboot)) {
            report.failure(id, L"DiUninstallDevice", GetLastError());
            return false;
        }
        report.line(reboot ? Message::deferred : Message::removed, id);
    }
    // A zero flag value lets SetupAPI retain the package if another device
    // still uses it. Do not force removal or run vendor code.
    if (!SetupUninstallOEMInfW(inf.c_str(), 0, nullptr)) {
        const auto error = GetLastError();
        if (!missing(error)) {
            report.failure(inf, L"SetupUninstallOEMInf", error);
            return false;
        }
    } else report.line(Message::removed, inf);
    return true;
}
