#include "cleanup.h"
#include "inventory.h"
#include "../../packaging/windows/UninstallRebootSchedule.h"
#include "../../packaging/windows/ManualRecoveryStorage.h"
#include <aclapi.h>
#include <winternl.h>
#include <cfapi.h>
#include <cstddef>
#include <restartmanager.h>
#include <sddl.h>

namespace {
Text apiPath(const Text& path) { return L"\\\\?\\" + path; }

bool allowedPath(const Text& path) {
    return path.size() > 3 && path[1] == L':' && path[2] == L'\\' &&
        GetDriveTypeW(path.substr(0, 3).c_str()) == DRIVE_FIXED &&
        path.find_first_of(L":/?*", 2) == Text::npos &&
        path.find(L"\\.\\") == Text::npos && path.find(L"\\..\\") == Text::npos &&
        (path.size() < 2 || path.back() != L'.');
}

bool fileInfo(HANDLE handle, FILE_ATTRIBUTE_TAG_INFO& info) {
    return GetFileInformationByHandleEx(handle, FileAttributeTagInfo, &info, sizeof(info)) != FALSE;
}

bool isCloud(DWORD tag) { return (tag & ~0x0000f000u) == IO_REPARSE_TAG_CLOUD; }

std::vector<RM_PROCESS_INFO> fileHolders(const Text& path) {
    // An attribute-only handle does not enforce sharing. Request data access
    // to pin the name against renames during the path-based diagnostic call.
    // This opens only the entry itself and never reads its contents.
    auto pin = openMetadata(path, FILE_READ_DATA | FILE_READ_ATTRIBUTES);
    BY_HANDLE_FILE_INFORMATION info{};
    const auto safeFile = [&] {
        return GetFileInformationByHandle(pin, &info) && info.nNumberOfLinks == 1 &&
            !(info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT));
    };
    if (!pin || !safeFile()) return {};

    DWORD handle = 0;
    wchar_t key[CCH_RM_SESSION_KEY + 1]{};
    if (RmStartSession(&handle, 0, key) != ERROR_SUCCESS) return {};
    struct Session {
        DWORD handle;
        ~Session() { RmEndSession(handle); }
    } session{handle};
    // The Restart Manager list is per session, with no file-to-app mapping.
    // Register one blocked path at a time so each name and PID maps to that
    // path. These calls only query holders and never request their shutdown.
    const wchar_t* resource = path.c_str();
    if (RmRegisterResources(handle, 1, &resource, 0, nullptr, 0, nullptr) != ERROR_SUCCESS) return {};
    UINT needed = 0, count = 0;
    DWORD reboot = 0;
    if (RmGetList(handle, &needed, &count, nullptr, &reboot) != ERROR_MORE_DATA || !needed) return {};
    std::vector<RM_PROCESS_INFO> holders(needed);
    count = needed;
    if (RmGetList(handle, &needed, &count, holders.data(), &reboot) != ERROR_SUCCESS || !safeFile()) return {};
    holders.resize(count);
    return holders;
}
}

void fileFailure(Report& report, const Text& path, const wchar_t* action, DWORD code) {
    report.failure(path, action, code);
    if (report.dry || code != ERROR_SHARING_VIOLATION) return;

    Text item = Text(tr(Message::heldFile)) + L"  " + path + L"\r\n";
    if (std::any_of(report.filesInUse.begin(), report.filesInUse.end(),
            [&](const auto& known) { return starts(known, item); })) return;
    const auto headerSize = item.size();
    for (const auto& holder : fileHolders(path)) {
        const auto pid = holder.Process.dwProcessId;
        if (!pid || pid == GetCurrentProcessId()) continue;
        const auto* name = *holder.strAppName ? holder.strAppName : holder.strServiceShortName;
        item += L"    ";
        if (*name) item += Text(name) + L" ";
        item += L"[PID " + std::to_wstring(pid) + L"]\r\n";
    }
    if (item.size() == headerSize) item += Text(L"    ") + tr(Message::unknownHolder) + L"\r\n";
    report.filesInUse.push_back(std::move(item));
}

namespace {
bool ownQuarantine(HANDLE handle) {
    FILE_ATTRIBUTE_TAG_INFO attributes{};
    if (!handle || !fileInfo(handle, attributes) || !(attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) ||
        (attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT)) return false;
    PSID owner = nullptr;
    PACL acl = nullptr;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    if (GetSecurityInfo(handle, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &owner, nullptr, &acl, nullptr, &descriptor) != ERROR_SUCCESS) return false;
    struct Security {
        PSECURITY_DESCRIPTOR memory;
        ~Security() { LocalFree(memory); }
    } security{descriptor};
    SECURITY_DESCRIPTOR_CONTROL control{};
    DWORD revision = 0;
    if (!owner || !IsWellKnownSid(owner, WinBuiltinAdministratorsSid) || !acl || acl->AceCount != 2 ||
        !GetSecurityDescriptorControl(descriptor, &control, &revision) || !(control & SE_DACL_PROTECTED)) return false;
    bool system = false, administrators = false;
    for (DWORD index = 0; index < acl->AceCount; ++index) {
        void* raw = nullptr;
        if (!GetAce(acl, index, &raw)) return false;
        const auto* ace = static_cast<ACCESS_ALLOWED_ACE*>(raw);
        if (ace->Header.AceType != ACCESS_ALLOWED_ACE_TYPE ||
            ace->Header.AceFlags != (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) ||
            ace->Mask != FILE_ALL_ACCESS) return false;
        auto* sid = const_cast<DWORD*>(&ace->SidStart);
        system |= IsWellKnownSid(sid, WinLocalSystemSid) != FALSE;
        administrators |= IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != FALSE;
    }
    return system && administrators;
}

constexpr auto quarantinePrefix = L"OinkCleanup-";

bool makeQuarantine(Report& report) {
    if (!report.quarantine.empty()) return true;
    const auto data = folder(FOLDERID_ProgramData);
    std::vector<File> pins;
    if (!pinPath(report, data, pins)) return false;
    const auto path = join(data, quarantinePrefix + newId());
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
            L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", SDDL_REVISION_1, &descriptor, nullptr)) {
        report.failure(path, L"ConvertStringSecurityDescriptorToSecurityDescriptor", GetLastError());
        return false;
    }
    SECURITY_ATTRIBUTES security{sizeof(security), descriptor, FALSE};
    const bool created = CreateDirectoryW(apiPath(path).c_str(), &security) != FALSE;
    const auto error = GetLastError();
    LocalFree(descriptor);
    if (!created) {
        report.failure(path, L"CreateDirectory", error);
        return false;
    }
    report.quarantine = path;
    return true;
}

bool defer(Report& report, const Text& path, HANDLE handle) {
    if (!report.scheduleReboot || !makeQuarantine(report)) return false;
    const auto target = join(report.quarantine, newId());
    const auto extended = apiPath(target);
    const auto size = extended.size() * sizeof(wchar_t);
    // Win32 expects the complete trailing UTF-16 name buffer. Its length
    // field excludes the terminator, but the supplied buffer includes it.
    std::vector<BYTE> buffer(offsetof(FILE_RENAME_INFO, FileName) + size + sizeof(wchar_t));
    auto* rename = reinterpret_cast<FILE_RENAME_INFO*>(buffer.data());
    rename->FileNameLength = static_cast<DWORD>(size);
    memcpy(rename->FileName, extended.c_str(), size + sizeof(wchar_t));
    if (!SetFileInformationByHandle(handle, FileRenameInfo, rename, static_cast<DWORD>(buffer.size()))) {
        fileFailure(report, path, L"FileRenameInfo", GetLastError());
        return false;
    }
    // Queue the unique quarantine path only. Queueing the original path
    // could delete the newly installed copy after the user's next restart.
    if (!MoveFileExW(target.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT)) {
        report.failure(target, L"MoveFileEx(MOVEFILE_DELAY_UNTIL_REBOOT)", GetLastError());
        return false;
    }
    report.line(Message::deferred, path + L" → " + target);
    return true;
}

bool captureForReboot(Report& report, std::vector<uninstall_reboot::Entry>& entries,
                      const Text& path, HANDLE handle, bool directory, bool cloud = false) {
    uninstall_reboot::Entry entry{path, {}, directory, cloud};
    const auto code = uninstall_reboot::canonical(path) ?
        uninstall_reboot::identify(handle, path, directory, entry.identity, cloud) : ERROR_INVALID_NAME;
    if (code != ERROR_SUCCESS) {
        report.failure(path, L"capture reboot cleanup identity", code);
        return false;
    }
    entries.push_back(std::move(entry));
    return true;
}

bool stageRebootCleanup(Report& report, const std::vector<uninstall_reboot::Entry>& entries) {
    if (entries.empty()) return true;
    cloud_cleanup::Handles program_pins;
    const auto program = folder(FOLDERID_ProgramFilesX64);
    if (!uninstall_reboot::pin_program_files(program, program_pins)) {
        report.failure(program, L"verify Program Files for reboot cleanup", ERROR_ACCESS_DENIED);
        return false;
    }
    Text name;
    const auto status = uninstall_reboot::stage(GetModuleHandleW(nullptr), program, entries, name,
        [&](const Text& target, const wchar_t* op, DWORD code) { fileFailure(report, target, op, code); });
    if (status != ERROR_SUCCESS) {
        for (const auto& entry : entries)
            report.failure(entry.path, L"register identity-bound reboot cleanup", status);
        return false;
    }
    for (const auto& entry : entries) report.line(Message::deferred, entry.path);
    return true;
}

bool eraseNode(Report& report, const Text& path, const std::vector<Text>& preserve, bool top,
               std::vector<uninstall_reboot::Entry>* reboot = nullptr) {
    if (std::any_of(report.blockedTrees.begin(), report.blockedTrees.end(),
            [&](const auto& blocked) { return equal(path, blocked); })) return false;
    if (std::any_of(report.deferredCloudRoots.begin(), report.deferredCloudRoots.end(),
            [&](const auto& queued) { return equal(path, queued); })) return true;
    auto handle = openMetadata(path, (report.dry ? 0 : DELETE) | FILE_READ_ATTRIBUTES);
    if (!handle) {
        const auto error = GetLastError();
        if (missing(error)) return true;
        if (report.dry && error == ERROR_SHARING_VIOLATION) {
            report.line(Message::found, path);
            return true;
        }
        if (reboot && cloud_cleanup::held(error)) {
            // A reader may deny DELETE (including rename). An attribute-only
            // handle with all sharing still exposes the actual NTFS identity.
            // A directory we could not enumerate needs immediate diagnostics.
            auto held = openMetadata(path, FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
            FILE_ATTRIBUTE_TAG_INFO attributes{};
            if (held && fileInfo(held, attributes) && !(attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) &&
                captureForReboot(report, *reboot, path, held, false)) return true;
        }
        fileFailure(report, path, L"CreateFile(delete/metadata)", error);
        return false;
    }

    FILE_ATTRIBUTE_TAG_INFO info{};
    if (!fileInfo(handle, info)) {
        report.failure(path, L"FileAttributeTagInfo", GetLastError());
        return false;
    }
    const bool directory = (info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
    const bool reparse = (info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    if (reparse && isCloud(info.ReparseTag)) {
        report.failure(path, L"Cloud Files registration or placeholder still present", ERROR_CLOUD_FILE_INVALID_REQUEST);
        return false;
    }
    if (report.dry) {
        if (top) report.line(Message::found, path);
        return true;
    }
    const auto previous_deferred = reboot ? reboot->size() : 0;
    bool ok = true;
    bool kept = false;
    if (directory && !reparse) {
        // The deletion handle pins the directory. Open a second handle for
        // enumeration with backup intent so a damaged DACL on the directory
        // does not make path-based FindFirstFile stop the whole walk.
        File listing(CreateFileW(apiPath(path).c_str(), FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
        if (!listing) {
            report.failure(path, L"CreateFile(FILE_LIST_DIRECTORY)", GetLastError());
            ok = false;
        } else {
            // The listing handle denies write sharing. Check again after it
            // opens in case a writer set a reparse tag between the first
            // attribute check and the acquisition of that sharing mode.
            if (!fileInfo(listing, info)) {
                report.failure(path, L"FileAttributeTagInfo(directory)", GetLastError());
                return false;
            }
            if (info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) {
                report.failure(path, L"FileAttributeTagInfo(directory reparse race)", ERROR_REPARSE_TAG_INVALID);
                return false;
            }
            constexpr DWORD bytes = 65536;
            std::vector<std::max_align_t> buffer(bytes / sizeof(std::max_align_t));
            auto infoClass = FileIdBothDirectoryRestartInfo;
            while (GetFileInformationByHandleEx(listing, infoClass, buffer.data(), bytes)) {
                infoClass = FileIdBothDirectoryInfo;
                const auto* position = reinterpret_cast<const BYTE*>(buffer.data());
                for (;;) {
                    const auto& entry = *reinterpret_cast<const FILE_ID_BOTH_DIR_INFO*>(position);
                    const Text name(entry.FileName, entry.FileNameLength / sizeof(wchar_t));
                    if (name != L"." && name != L"..") {
                        const auto child = join(path, name);
                        if (std::any_of(preserve.begin(), preserve.end(), [&](const Text& v) { return equal(v, name); })) {
                            report.line(Message::retained, child);
                            kept = true;
                        } else if (!eraseNode(report, child, {}, false, reboot)) {
                            ok = false;
                        }
                    }
                    if (!entry.NextEntryOffset) break;
                    position += entry.NextEntryOffset;
                }
            }
            const auto error = GetLastError();
            if (error != ERROR_NO_MORE_FILES && error != ERROR_FILE_NOT_FOUND) {
                report.failure(path, L"FileIdBothDirectoryInfo", error);
                ok = false;
            }
        }
    }
    if (!ok || kept) return ok;

    // Use the entry's handle, including for reparse entries and aliases with
    // multiple hard links. This unlinks just the opened name and avoids
    // attribute or ACL changes which would affect every hard-link name.
    FILE_DISPOSITION_INFO_EX disposition{FILE_DISPOSITION_FLAG_DELETE |
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE};
    if (SetFileInformationByHandle(handle, FileDispositionInfoEx, &disposition, sizeof(disposition))) {
        if (top) report.line(Message::removed, path);
        return true;
    }
    const auto error = GetLastError();
    if (reboot && !reparse && ((!directory && cloud_cleanup::held(error)) ||
        (directory && error == ERROR_DIR_NOT_EMPTY && reboot->size() > previous_deferred)) &&
        captureForReboot(report, *reboot, path, handle, directory)) return true;
    if (directory && error == ERROR_DIR_NOT_EMPTY &&
        std::any_of(report.deferredCloudRoots.begin(), report.deferredCloudRoots.end(),
            [&](const auto& queued) { return starts(queued, path + L"\\"); })) return true;
    if (!directory && error != ERROR_ACCESS_DENIED && error != ERROR_SHARING_VIOLATION &&
        error != ERROR_USER_MAPPED_FILE) {
        report.failure(path, L"FileDispositionInfoEx", error);
        return false;
    }
    if (defer(report, path, handle)) return true;
    fileFailure(report, path, L"FileDispositionInfoEx", error);
    return false;
}
}

File openMetadata(const Text& path, DWORD access, DWORD sharing) {
    return File(CreateFileW(apiPath(path).c_str(), access, sharing, nullptr,
        OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
}

bool pinPath(Report& report, const Text& path, std::vector<File>& pins) {
    if (!allowedPath(path)) {
        report.failure(path, L"local absolute path", ERROR_INVALID_NAME);
        return false;
    }
    // Deny delete and write sharing while a directory is used as an
    // ancestor, preventing rename or reparse-tag changes to that entry.
    // Opening only the final entry as metadata would still follow an
    // ancestor junction and reach files outside the inventory.
    for (size_t end = path.find(L'\\', 3);; end = path.find(L'\\', end + 1)) {
        const auto part = path.substr(0, end);
        // Attribute-only opens do not participate in sharing checks.
        auto handle = openMetadata(part, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, FILE_SHARE_READ);
        if (!handle) {
            const auto error = GetLastError();
            if (!missing(error)) report.failure(part, L"CreateFile(pin)", error);
            return false;
        }
        FILE_ATTRIBUTE_TAG_INFO info{};
        if (!fileInfo(handle, info)) {
            report.failure(part, L"FileAttributeTagInfo", GetLastError());
            return false;
        }
        if (!(info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) || (info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT)) {
            report.failure(part, L"directory containment", ERROR_REPARSE_TAG_INVALID);
            return false;
        }
        pins.push_back(std::move(handle));
        if (end == Text::npos) return true;
    }
}

bool plainFile(Report& report, const Text& path, std::vector<File>& pins, DWORD access, DWORD sharing) {
    if (!allowedPath(path) || !pinPath(report, path.substr(0, path.find_last_of(L'\\')), pins)) return false;
    auto handle = openMetadata(path, access, sharing);
    if (!handle) {
        const auto error = GetLastError();
        if (!missing(error)) {
            if (access & DELETE) fileFailure(report, path, L"CreateFile(pin file)", error);
            else report.failure(path, L"CreateFile(pin file)", error);
        }
        return false;
    }
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandle(handle, &info)) {
        report.failure(path, L"GetFileInformationByHandle", GetLastError());
        return false;
    }
    if ((info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) || info.nNumberOfLinks != 1) {
        report.failure(path, L"file containment", ERROR_INVALID_DATA);
        return false;
    }
    pins.push_back(std::move(handle));
    return true;
}

File openVerifiedDeletion(Report& report, const Text& path, File& verifiedReader) {
    // The first read handle denies both write and delete sharing. Acquire
    // an overlapping reader which still denies writes but permits DELETE.
    // Keep it until the deletion handle has been checked against that object.
    const auto access = FILE_READ_DATA | FILE_READ_ATTRIBUTES;
    auto proof = openMetadata(path, access, FILE_SHARE_READ | FILE_SHARE_DELETE);
    if (!proof) {
        report.failure(path, L"CreateFile(verified identity)", GetLastError());
        return {};
    }
    verifiedReader = File{};
    auto removal = openMetadata(path, DELETE | FILE_READ_ATTRIBUTES, FILE_SHARE_READ);
    if (!removal) {
        const auto error = GetLastError();
        if (!missing(error)) fileFailure(report, path, L"CreateFile(verified deletion)", error);
        return {};
    }
    FILE_ID_INFO before{}, after{};
    BY_HANDLE_FILE_INFORMATION info{};
    if (!GetFileInformationByHandleEx(proof, FileIdInfo, &before, sizeof(before)) ||
        !GetFileInformationByHandleEx(removal, FileIdInfo, &after, sizeof(after)) ||
        !GetFileInformationByHandle(removal, &info)) {
        report.failure(path, L"GetFileInformationByHandle(verified deletion)", GetLastError());
        return {};
    }
    if (before.VolumeSerialNumber != after.VolumeSerialNumber || memcmp(&before.FileId, &after.FileId, sizeof(before.FileId)) ||
        info.nNumberOfLinks != 1 || (info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))) {
        report.failure(path, L"Verified file changed before removal", ERROR_INVALID_DATA);
        return {};
    }
    return removal;
}

bool eraseFileHandle(Report& report, const Text& path, HANDLE handle) {
    if (report.dry) {
        report.line(Message::found, path);
        return true;
    }
    FILE_DISPOSITION_INFO_EX disposition{FILE_DISPOSITION_FLAG_DELETE |
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE};
    if (SetFileInformationByHandle(handle, FileDispositionInfoEx, &disposition, sizeof(disposition))) {
        report.line(Message::removed, path);
        return true;
    }
    const auto error = GetLastError();
    if (defer(report, path, handle)) return true;
    fileFailure(report, path, L"FileDispositionInfoEx", error);
    return false;
}

bool eraseTree(Report& report, const Text& path, const std::vector<Text>& preserve) {
    std::vector<File> pins;
    const auto parent = path.substr(0, path.find_last_of(L'\\'));
    const auto before = report.errors;
    if (!pinPath(report, parent, pins)) return report.errors == before;
    return eraseNode(report, path, preserve, true);
}

void eraseDataTree(Report& report, const Text& path, const std::vector<Text>& preserve) {
    std::vector<uninstall_reboot::Entry> entries;
    {
        std::vector<File> pins;
        if (!pinPath(report, path.substr(0, path.find_last_of(L'\\')), pins)) return;
        eraseNode(report, path, preserve, true, report.scheduleReboot && !report.dry ? &entries : nullptr);
    }
    stageRebootCleanup(report, entries);
}

bool prepareQuarantine(Report& report) { return makeQuarantine(report); }

bool pinQuarantine(Report& report, std::vector<File>& pins) {
    if (!pinPath(report, report.quarantine, pins)) return false;
    // ProgramData permits users to create unrelated directories at its root.
    // Only the newly created private quarantine must have the product ACL.
    return ownQuarantine(openMetadata(report.quarantine, READ_CONTROL, FILE_SHARE_READ | FILE_SHARE_WRITE));
}

void finishQuarantine(Report& report) {
    if (report.quarantine.empty()) return;
    if (report.dry) {
        // RegLoadKey can create extra transaction files next to a copied
        // hive (observed on Windows 11). The scratch tree is ours, even
        // when the new filenames were chosen by the registry manager.
        Report scratch(false, false);
        scratch.scheduleReboot = false;
        if (!eraseTree(scratch, report.quarantine)) {
            report.errors += scratch.errors;
            report.body += scratch.body;
        }
        return;
    }
    if (RemoveDirectoryW(report.quarantine.c_str())) return;
    const auto error = GetLastError();
    if (error == ERROR_DIR_NOT_EMPTY && report.deferred) {
        if (!MoveFileExW(report.quarantine.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT))
            report.failure(report.quarantine, L"MoveFileEx(MOVEFILE_DELAY_UNTIL_REBOOT)", GetLastError());
    } else report.failure(report.quarantine, L"RemoveDirectory", error);
}

namespace {
template<class Visit>
void scanQuarantines(Report& report, const Text& parent, const Text& prefix, Visit visit) {
    std::vector<File> pins;
    if (!pinPath(report, parent, pins)) return;
    WIN32_FIND_DATAW entry{};
    const auto search = FindFirstFileW(join(apiPath(parent), prefix + L"*").c_str(), &entry);
    if (search == INVALID_HANDLE_VALUE) {
        const auto error = GetLastError();
        if (!missing(error)) report.failure(parent, L"FindFirstFile(quarantine)", error);
        return;
    }
    do {
        const Text name = entry.cFileName;
        if (starts(name, prefix)) visit(join(parent, name), name.substr(prefix.size()));
    } while (FindNextFileW(search, &entry));
    const auto error = GetLastError();
    FindClose(search);
    if (error != ERROR_NO_MORE_FILES) report.failure(parent, L"FindNextFile(quarantine)", error);
}

bool setupPayloadOnly(Report& report, const Text& path) {
    WIN32_FIND_DATAW entry{};
    const auto search = FindFirstFileW(join(apiPath(path), L"*").c_str(), &entry);
    if (search == INVALID_HANDLE_VALUE) {
        const auto error = GetLastError();
        if (error == ERROR_FILE_NOT_FOUND) return true;
        report.failure(path, L"FindFirstFile(MSI retirement)", error);
        return false;
    }
    bool valid = true;
    do {
        const Text name = entry.cFileName;
        if (name == L"." || name == L".." || equal(name, own::setupRetiredFile)) continue;
        report.failure(join(path, name), L"MSI retirement contents", ERROR_INVALID_DATA);
        valid = false;
    } while (FindNextFileW(search, &entry));
    const auto error = GetLastError();
    FindClose(search);
    if (error != ERROR_NO_MORE_FILES) report.failure(path, L"FindNextFile(MSI retirement)", error);
    return valid && error == ERROR_NO_MORE_FILES;
}
}

bool cancelManualUpgradeRecovery(Report& report, const Text& programFiles, bool eraseMedia) {
    bool safe = true;
    const auto errors = report.errors;
    scanQuarantines(report, programFiles, manual_recovery::prefix, [&](const Text& path, const Text& guid) {
        const auto name = manual_recovery::prefix + guid;
        if (!manual_recovery::service_name(name)) return;
        {
            cloud_cleanup::Handles pins;
            if (!uninstall_reboot::pin_program_files(path, pins)) return;
            const auto runner = join(path, manual_recovery::executable);
            uninstall::File image(runner, FILE_READ_ATTRIBUTES | READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
            if (!manual_recovery::owned_file(runner, image.handle)) return;
        }
        const auto result = eraseMedia ? manual_recovery::retire(name, path, false, report.dry) :
            manual_recovery::disarm(name, path, false, report.dry);
        if (result != ERROR_SUCCESS) {
            report.failure(path, L"Cancel manual Oink upgrade recovery", result);
            safe = false;
        } else if (report.dry || eraseMedia) report.line(report.dry ? Message::found : Message::removed, path);
    });
    return safe && report.errors == errors;
}

void cleanOldQuarantines(Report& report, const Text& data) {
    scanQuarantines(report, data, quarantinePrefix, [&](const Text& path, const Text& guid) {
        GUID id{};
        if (guid.size() != 36 || FAILED(CLSIDFromString((L"{" + guid + L"}").c_str(), &id))) return;
        // A previous run may have been killed after the handle rename but
        // before posting the reboot deletion. Require the same private DACL.
        if (equal(path, report.quarantine) || !ownQuarantine(openMetadata(path, READ_CONTROL | FILE_READ_ATTRIBUTES))) return;
        eraseTree(report, path);
    });
}

void cleanSetupRetirements(Report& report, const Text& programFiles) {
    scanQuarantines(report, programFiles, Text(own::product) + own::setupRetirementSuffix,
        [&](const Text& path, const Text& guid) {
        GUID id{};
        if (guid.size() != 38 || guid.front() != L'{' || guid.back() != L'}' ||
            FAILED(CLSIDFromString(guid.c_str(), &id))) return;
        const DWORD access = (report.dry ? 0 : DELETE) | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL;
        auto directory = openMetadata(path, access, FILE_SHARE_READ);
        if (!directory) {
            const auto error = GetLastError();
            if (!missing(error)) report.failure(path, L"CreateFile(MSI retirement)", error);
            return;
        }
        if (!ownQuarantine(directory)) {
            report.failure(path, L"MSI retirement owner/DACL", ERROR_INVALID_DATA);
            return;
        }
        if (!setupPayloadOnly(report, path)) return;
        const auto target = join(path, own::setupRetiredFile);
        auto payload = openMetadata(target, FILE_READ_ATTRIBUTES | (report.dry ? 0 : DELETE));
        if (payload) {
            BY_HANDLE_FILE_INFORMATION info{};
            if (!GetFileInformationByHandle(payload, &info)) {
                report.failure(target, L"GetFileInformationByHandle(MSI retirement)", GetLastError());
                return;
            }
            if (info.nNumberOfLinks != 1 || (info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT))) {
                report.failure(target, L"MSI retirement file identity", ERROR_INVALID_DATA);
                return;
            }
            if (!eraseFileHandle(report, target, payload)) return;
            payload = File{};
        } else {
            const auto error = GetLastError();
            if (!missing(error)) {
                fileFailure(report, target, L"CreateFile(MSI retired payload)", error);
                return;
            }
        }
        if (report.dry) report.line(Message::found, path);
        else {
            FILE_DISPOSITION_INFO_EX disposition{FILE_DISPOSITION_FLAG_DELETE};
            const bool removed = SetFileInformationByHandle(directory, FileDispositionInfoEx, &disposition, sizeof(disposition));
            result(report, path, L"FileDispositionInfoEx(MSI retirement)", removed ? ERROR_SUCCESS : GetLastError());
        }
    });
}

namespace {
void removeCloudRoots(Report& report, const Text& path) {
    const auto cache = join(path, L"Cache");
    std::vector<File> pins;
    if (!pinPath(report, cache, pins)) return;
    std::vector<uninstall_reboot::Entry> entries;
    std::vector<Text> roots;
    const auto log = [&](const Text& target, const wchar_t* op, DWORD code) { fileFailure(report, target, op, code); };
    const auto capture = [&](const Text& target, HANDLE handle, bool directory, bool cloud) {
        return captureForReboot(report, entries, target, handle, directory, cloud);
    };
    const auto unregister = [&](LPCWSTR target) {
        const auto status = cloud_cleanup::unregister_root(target);
        if (SUCCEEDED(status)) report.line(Message::removed, Text(target) + L" (CFAPI)");
        return status;
    };
    for (const auto* suffix : own::cloud) {
        const auto root = join(path, suffix);
        const auto count = entries.size();
        if (!cloud_cleanup::root(root, unregister, true, log,
                report.scheduleReboot ? cloud_cleanup::Defer(capture) : cloud_cleanup::Defer{}))
            report.blockedTrees.push_back(root);
        else if (entries.size() != count)
            roots.push_back(root);
    }
    if (entries.empty()) return;

    // The profile walker will remove the other Local/Roaming data. Bind
    // these two directories while they are still pinned and let the runner
    // remove them only if the same directories are empty at reboot.
    if (pins.size() < 2 || !capture(cache, pins.back(), true, false) ||
        !capture(path, pins[pins.size() - 2], true, false)) {
        report.failure(path, L"capture Cloud Files parent identities", ERROR_FILE_INVALID);
        return;
    }
    if (!stageRebootCleanup(report, entries)) return;
    report.deferredCloudRoots.insert(report.deferredCloudRoots.end(), roots.begin(), roots.end());
}
}

void cloudRoots(Report& report, const Text& path) {
    if (!report.dry) {
        removeCloudRoots(report, path);
        return;
    }
    for (const auto* suffix : own::cloud) {
        const auto root = join(path, suffix);
        std::vector<File> pins;
        if (!pinPath(report, root.substr(0, root.find_last_of(L'\\')), pins)) continue;
        auto handle = openMetadata(root, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES);
        if (!handle) {
            const auto error = GetLastError();
            if (!missing(error)) report.failure(root, L"CreateFile(sync root)", error);
            continue;
        }
        FILE_ATTRIBUTE_TAG_INFO info{};
        if (!fileInfo(handle, info)) {
            report.failure(root, L"FileAttributeTagInfo", GetLastError());
            continue;
        }
        if (!(info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) ||
            ((info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) && !isCloud(info.ReparseTag))) continue;

        HMODULE cloud = LoadLibraryExW(L"cldapi.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (!cloud) {
            report.failure(root, L"LoadLibrary(cldapi)", GetLastError());
            continue;
        }
        using Query = decltype(&CfGetSyncRootInfoByHandle);
        const auto query = reinterpret_cast<Query>(reinterpret_cast<void*>(GetProcAddress(cloud, "CfGetSyncRootInfoByHandle")));
        CF_SYNC_ROOT_PROVIDER_INFO provider{};
        DWORD size = 0;
        auto status = query ? query(handle, CF_SYNC_ROOT_INFO_PROVIDER, &provider, sizeof(provider), &size) :
            HRESULT_FROM_WIN32(ERROR_PROC_NOT_FOUND);
        if (SUCCEEDED(status)) {
            if (!equal(provider.ProviderName, own::product)) {
                report.failure(root, L"Cloud Files provider ownership", ERROR_INVALID_DATA);
                report.blockedTrees.push_back(root);
            } else {
                report.line(Message::found, root + L" (CFAPI)");
            }
        } else if (status != HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_SYNC_ROOT) &&
                   status != HRESULT_FROM_WIN32(ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT) &&
                   status != HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_FILE)) {
            report.failure(root, L"CfGetSyncRootInfoByHandle", static_cast<DWORD>(status));
            report.blockedTrees.push_back(root);
        }
        FreeLibrary(cloud);
    }
}
