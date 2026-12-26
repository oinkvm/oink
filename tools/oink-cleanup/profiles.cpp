#include "cleanup.h"
#include "inventory.h"
#include "ProfileList.h"
#include <sddl.h>

namespace {
constexpr auto currentVersion = L"Software\\Microsoft\\Windows\\CurrentVersion";
constexpr auto userClasses = L"Software\\Classes";

void shellKeys(Report& report, HKEY hive, const Text& classes) {
    registryKey(report, hive, join(classes, join(L"CLSID", own::paste)));
    for (const auto* item : {L"*", L"Directory", L"Directory\\Background"})
        registryKey(report, hive, join(classes, join(item, join(L"shell", own::pasteVerb))));
}

void loginKeys(Report& report, HKEY hive, const Text& profile, const Text& program) {
    const auto version = join(profile, currentVersion);
    const auto run = join(version, L"Run");
    const auto command = registryString(hive, run, own::product);
    const auto image = join(program, L"oink.exe");
    if (command.empty() || equal(command, L"\"" + image + L"\" --autostart") ||
        equal(command, L"\"" + image + L"\"") || equal(command, image + L" --autostart"))
        registryValue(report, hive, run, own::product);
    else {
        report.failure(join(run, own::product), L"Oink autostart command ownership", ERROR_INVALID_DATA);
        return;
    }
    registryValue(report, hive, join(version, L"Explorer\\StartupApproved\\Run"), own::product);
}

bool ownedMount(const Text& mount, HANDLE backing) {
    // RegLoadKey mounts outlive the process. Windows' hive list gives the
    // NT backing filename, which must match our pinned profile file before
    // we reuse or unload a recovery mount after an interruption.
    Key hiveList;
    if (RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SYSTEM\\CurrentControlSet\\Control\\hivelist",
            0, KEY_QUERY_VALUE, hiveList.address()) != ERROR_SUCCESS) return false;
    const auto value = L"\\REGISTRY\\USER\\" + mount;
    const auto actual = registryString(hiveList, L"", value.c_str());
    wchar_t path[32768];
    const auto length = GetFinalPathNameByHandleW(backing, path, ARRAYSIZE(path), VOLUME_NAME_NT | FILE_NAME_OPENED);
    return length && length < ARRAYSIZE(path) && equal(actual, Text(path, length));
}

bool sameHiveFile(Report& report, const Text& path, HANDLE original) {
    const auto before = report.errors;
    std::vector<File> reopened;
    if (!plainFile(report, path, reopened)) {
        if (report.errors == before) report.failure(path, L"CreateFile(hive after mount)", ERROR_FILE_NOT_FOUND);
        return false;
    }
    FILE_ID_INFO first{}, second{};
    if (!GetFileInformationByHandleEx(original, FileIdInfo, &first, sizeof(first)) ||
        !GetFileInformationByHandleEx(reopened.back(), FileIdInfo, &second, sizeof(second))) {
        report.failure(path, L"GetFileInformationByHandleEx(FileIdInfo)", GetLastError());
        return false;
    }
    if (first.VolumeSerialNumber == second.VolumeSerialNumber &&
        !memcmp(&first.FileId, &second.FileId, sizeof(first.FileId))) return true;
    report.failure(path, L"Registry hive changed while loading", ERROR_INVALID_DATA);
    return false;
}

template<class Clean>
void hive(Report& report, const Text& disk, const Text& loaded, bool activeProfile, Clean clean) {
    if (activeProfile) {
        Key key;
        const auto status = openRegistry(HKEY_USERS, loaded, KEY_READ, key);
        if (status == ERROR_SUCCESS) {
            clean(loaded);
            return;
        }
        if (!missing(status)) {
            report.failure(loaded, L"RegOpenKeyEx(profile)", status);
            return;
        }
    }

    std::vector<File> pins;
    // On Win10 22H2, retaining READ_DATA gives RegLoadKey a sharing
    // violation. READ_ATTRIBUTES permits the load, but is not a sharing
    // lock. Pin the no-reparse parents and compare the mounted NT path
    // and volume/file ID before writing any registry values.
    if (!plainFile(report, disk, pins, report.dry ? FILE_READ_DATA | FILE_READ_ATTRIBUTES : FILE_READ_ATTRIBUTES)) return;
    // RegLoadKey can replay the hive's transaction logs. During a dry run,
    // load a disposable copy of the hive and logs, leaving the real profile
    // and its pending transactions alone. The scratch directory is protected.
    auto source = disk;
    bool scratch = false;
    if (report.dry) {
        if (!prepareQuarantine(report)) return;
        source = join(report.quarantine, newId());
        const auto copy = [&](const Text& suffix) {
            std::vector<File> logPins;
            if (!suffix.empty() && !plainFile(report, disk + suffix, logPins, FILE_READ_DATA | FILE_READ_ATTRIBUTES)) return true;
            if (CopyFileW((disk + suffix).c_str(), (source + suffix).c_str(), TRUE)) return true;
            report.failure(disk + suffix, L"CopyFile(profile snapshot)", GetLastError());
            return false;
        };
        scratch = true;
        if (!copy(L"") || !copy(L".LOG1") || !copy(L".LOG2")) return;
    }
    auto mount = L"OinkCleanup-" + (scratch ? newId() : loaded);
    bool reuse = false;
    if (!scratch) {
        // An interrupted MSI uninstall can leave its own mount under a
        // different name. RegLoadKey cannot mount the same file a second
        // time, so adopt the verified backing file under either exact name.
        for (const auto& candidate : {mount, own::setupHivePrefix + loaded}) {
            Key previous;
            const auto opened = openRegistry(HKEY_USERS, candidate, KEY_READ, previous);
            if (missing(opened)) continue;
            if (opened != ERROR_SUCCESS) {
                report.failure(candidate, L"RegOpenKeyEx(previous mount)", opened);
                continue;
            }
            if (!ownedMount(candidate, pins.back())) {
                report.failure(candidate, L"Registry hive backing file", ERROR_INVALID_DATA);
                continue;
            }
            mount = candidate;
            reuse = true;
            break;
        }
    }
    const auto status = reuse ? ERROR_SUCCESS : RegLoadKeyW(HKEY_USERS, mount.c_str(), source.c_str());
    if (status == ERROR_SUCCESS) {
        if (!scratch && !ownedMount(mount, pins.back())) {
            // A successful load status does not prove which backing file
            // currently owns the shared alias. Unloading also acts by name.
            report.failure(mount, L"Registry hive backing file", ERROR_INVALID_DATA);
            return;
        }
        if (scratch || sameHiveFile(report, disk, pins.back())) clean(mount);
        if (!scratch && !ownedMount(mount, pins.back())) {
            report.failure(mount, L"Registry hive backing file before unload", ERROR_INVALID_DATA);
            return;
        }
        const auto unloaded = RegUnLoadKeyW(HKEY_USERS, mount.c_str());
        if (unloaded != ERROR_SUCCESS) report.failure(disk, L"RegUnLoadKey", unloaded);
    } else {
        // A sign-in may already have mounted this hive since the first check.
        Key key;
        if (!scratch && activeProfile && !openRegistry(HKEY_USERS, loaded, KEY_READ, key)) clean(loaded);
        else report.failure(disk, L"RegLoadKey", status);
    }
}

void profileData(Report& report, const Text& profile) {
    const std::vector<Text> keep = report.keep ?
        std::vector<Text>(std::begin(own::preserve), std::end(own::preserve)) : std::vector<Text>{};
    for (const auto* suffix : {L"AppData\\Local", L"AppData\\Roaming"}) {
        const auto root = join(join(profile, suffix), own::product);
        cloudRoots(report, root);
        eraseDataTree(report, root, keep);
    }
}
}

void cleanProfiles(Report& report, const Text& program) {
    cleanup_profiles::visit([&](const cleanup_ownership::ProfileKey& profile, const Text& path) {
        const auto& entry = profile.key;
        const auto& sid = profile.sid;
        const bool backup = profile.offline;
        const auto classes = entry + L"_Classes";
        Key classesKey;
        const auto status = backup ? ERROR_FILE_NOT_FOUND : openRegistry(HKEY_USERS, classes, KEY_READ, classesKey);
        hive(report, join(path, L"NTUSER.DAT"), entry, !backup, [&](const Text& mount) {
            loginKeys(report, HKEY_USERS, mount, program);
            // Loaded profiles route Software\\Classes through the separate
            // *_Classes hive. NTUSER.DAT can still contain historical keys.
            if (mount != sid || missing(status)) shellKeys(report, HKEY_USERS, join(mount, userClasses));
        });
        hive(report, join(path, L"AppData\\Local\\Microsoft\\Windows\\UsrClass.dat"), classes, !backup,
            [&](const Text& mount) { shellKeys(report, HKEY_USERS, mount); });
        cleanShortcuts(report, join(path, L"Desktop"), program);
        cleanShortcuts(report, join(path, L"AppData\\Roaming\\Microsoft\\Windows\\Start Menu"), program);
        profileData(report, path);
        return true;
    }, [&](const Text& path, const wchar_t* operation, DWORD error) { report.failure(path, operation, error); });
    wchar_t directory[MAX_PATH];
    if (GetSystemDirectoryW(directory, ARRAYSIZE(directory))) profileData(report, join(directory, L"config\\systemprofile"));
    else report.failure(L"systemprofile", L"GetSystemDirectory", GetLastError());
}
