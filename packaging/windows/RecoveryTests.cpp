#include <windows.h>
#include <aclapi.h>
#include <sddl.h>
#include "RecoveryPolicy.h"
#include "SetupErrors.h"
#include "CleanupLink.h"
#include "RecoveryTree.h"
#include "RecoveryPlan.h"
#include <fstream>
#include <filesystem>
#include <winioctl.h>
#include <vector>
#include <cstring>
#include "Authorization.h"
#include <cassert>
#include <iostream>
static void junction(const std::filesystem::path& link, const std::filesystem::path& target) {
    std::filesystem::create_directory(link);
    HANDLE handle = CreateFileW(link.c_str(), GENERIC_WRITE, 0, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    assert(handle != INVALID_HANDLE_VALUE);
    struct MountPoint { DWORD tag; WORD length, reserved, sub_offset, sub_length, print_offset, print_length; wchar_t path[2048]; } data{};
    const auto native = std::wstring(L"\\??\\") + target.wstring();
    const auto print = target.wstring();
    data.tag = IO_REPARSE_TAG_MOUNT_POINT;
    data.sub_length = static_cast<WORD>(native.size() * sizeof(wchar_t));
    data.print_offset = static_cast<WORD>(data.sub_length + sizeof(wchar_t));
    data.print_length = static_cast<WORD>(print.size() * sizeof(wchar_t));
    const size_t bytes = data.print_offset + data.print_length + sizeof(wchar_t);
    assert(bytes <= sizeof(data.path));
    memcpy(data.path, native.c_str(), data.sub_length);
    memcpy(reinterpret_cast<BYTE*>(data.path) + data.print_offset, print.c_str(), data.print_length);
    data.length = static_cast<WORD>(8 + bytes);
    DWORD returned = 0;
    assert(DeviceIoControl(handle, FSCTL_SET_REPARSE_POINT, &data, 8 + data.length, nullptr, 0, &returned, nullptr));
    CloseHandle(handle);
}
// Keep the same overlapping handles as prepare and restore_update. Running
// each direction separately also exercises rollback if archiving fails.
static bool transfer_test(const std::filesystem::path& base, const std::string& text, const std::string& plan) {
    namespace fs = std::filesystem;
    using namespace recovery;
    bool passed = true;
    for (const std::string shape : {"empty", "truncated", "replacing", "recovering", "missing-plan", "broken-plan", "armed-missing"}) {
        const auto product = base / "product", storage = product / "maintenance", archive = storage / "superseded-test";
        const auto tx = fs::path("transactions") / std::string(32, 'a');
        const bool valid = shape != "empty" && shape != "truncated";
        const bool worker = shape == "missing-plan" || shape == "broken-plan";
        std::string record = shape == "empty" ? "" : R"({"schema":1,"stage":)";
        if (valid) {
            record = text;
            record.replace(record.find("committed"), 9, shape == "recovering" ? "recovering" : "replacing");
            if (shape == "recovering") record.replace(record.find("false"), 5, "true");
        }
        for (const bool rollback : {false, true}) {
            fs::create_directories(storage);
            if (rollback) fs::create_directory(archive);
            const auto from = rollback ? archive : storage, to = rollback ? storage : archive;
            std::ofstream(from / "pending.json") << record;
            if (valid) {
                fs::create_directories(from / tx);
                std::ofstream(from / tx / "candidate.msi") << "fixture";
                std::ofstream(from / tx / "manifest.json");
                if (worker) std::ofstream(from / tx / "worker.exe") << "fixture";
                if (shape != "missing-plan") std::ofstream(from / tx / "plan.json") << (shape == "broken-plan" ? "{" : plan);
            }
            admission::Object journal;
            assert(admission::parse(record, journal, true) == valid);
            if (valid) {
                RecoveryPlan verified;
                std::string bytes;
                std::ifstream input(from / tx / "plan.json");
                std::getline(input, bytes);
                const bool complete = read_plan(bytes, journal, verified) && fs::exists(from / tx / "worker.exe");
                assert(!wait_for_reboot(journal, shape == "armed-missing", complete));
            }
            const auto lock_path = storage / "maintenance.lock";
            std::ofstream(lock_path) << "lock";
            {
                Boundary volume, parent, app, store, saved;
                assert(volume.pin(base.root_path().wstring()) && parent.pin(base.wstring()));
                assert(app.pin(product.wstring(), true) && store.pin(storage.wstring(), true));
                if (rollback) assert(saved.pin(archive.wstring(), true));
                const auto lock = CreateFileW(lock_path.c_str(), GENERIC_READ | GENERIC_WRITE |
                    (rollback ? 0u : READ_CONTROL | WRITE_DAC | WRITE_OWNER), 0, nullptr, rollback ? OPEN_EXISTING : OPEN_ALWAYS,
                    FILE_FLAG_OPEN_REPARSE_POINT | (rollback ? 0u : FILE_FLAG_BACKUP_SEMANTICS), nullptr);
                assert(lock != INVALID_HANDLE_VALUE);
                if (!rollback) assert(CreateDirectoryW(archive.c_str(), nullptr) && saved.pin(archive.wstring(), true));
                DWORD error = 0;
                auto capture = [&](const wchar_t* step, const std::wstring& path, DWORD code) {
                    std::wcerr << step << L" " << path << L" error=" << code << L'\n';
                    error = code;
                    return false;
                };
                if (!move_update(from.wstring(), to.wstring(), rollback ? saved : store, rollback ? store : saved, capture)) {
                    std::cerr << shape << (rollback ? " restore" : " archive") << " failed error=" << error << '\n';
                    passed = false;
                } else {
                    std::string restored;
                    std::ifstream input(to / "pending.json");
                    assert(input && !fs::exists(from / "pending.json"));
                    std::getline(input, restored);
                    input.close();
                    assert(!MoveFileW(to.c_str(), (base / "moved").c_str()));
                    assert(!MoveFileW(from.c_str(), (base / "moved").c_str()));
                    assert(restored == record && fs::exists(to / tx / "candidate.msi") == valid);
                    assert(fs::exists(to / tx / "worker.exe") == worker);
                    assert(fs::exists(to / tx / "plan.json") == (valid && shape != "missing-plan"));
                    if (rollback) {
                        CloseHandle(saved.handle);
                        saved.handle = INVALID_HANDLE_VALUE;
                        assert(RemoveDirectoryW(archive.c_str()));
                    }
                }
                CloseHandle(lock);
            }
            fs::remove_all(product);
        }
    }
    return passed;
}

int main() {
    using namespace recovery;
    for (int code = 1; code <= 50; ++code) {
        if (code == 7 || code == 11 || code == 12 || code == 25 || (code >= 43 && code <= 45)) continue;
        assert(*setup::reason(code));
        const bool held = code == 6 || code == 35 || code == 36 || code == 37;
        const bool package = (code >= 13 && code <= 16) || code == 24;
        assert(setup::message(code, false) == (held ? 1 : package ? 5 : 2));
        assert(setup::message(code, true) == 4);
    }
    for (const auto policy : {product_acl, public_acl, private_acl}) {
        PSECURITY_DESCRIPTOR descriptor = nullptr;
        assert(ConvertStringSecurityDescriptorToSecurityDescriptorW(policy, SDDL_REVISION_1, &descriptor, nullptr));
        SECURITY_DESCRIPTOR_CONTROL flags{};
        DWORD revision = 0;
        assert(GetSecurityDescriptorControl(descriptor, &flags, &revision));
        assert((flags & SE_DACL_PROTECTED) && (flags & SE_DACL_PRESENT));
        BOOL present = FALSE, defaulted = FALSE;
        PACL acl = nullptr;
        assert(GetSecurityDescriptorDacl(descriptor, &present, &acl, &defaulted) && present && acl);
        for (DWORD i = 0; i < acl->AceCount; ++i) {
            void* raw = nullptr;
            assert(GetAce(acl, i, &raw));
            auto ace = static_cast<ACCESS_ALLOWED_ACE*>(raw);
            assert(ace->Header.AceType == ACCESS_ALLOWED_ACE_TYPE);
            if (IsWellKnownSid(&ace->SidStart, WinBuiltinUsersSid))
                assert(ace->Mask == (GENERIC_READ | GENERIC_EXECUTE));
            else assert(IsWellKnownSid(&ace->SidStart, WinLocalSystemSid) ||
                        IsWellKnownSid(&ace->SidStart, WinBuiltinAdministratorsSid));
        }
        LocalFree(descriptor);
    }
    assert(legacy_parent_check(L"0.4.44861"));
    for (const auto version : {L"0.0.93", L"0.0.100", L"0.0.108", L"0.0.113", L"0.4.43857",
                               L"0.4.45864", L"0.4.45880", L"0.4.45884", L"0.4.45885", L"0.3.7", L""})
        assert(!legacy_parent_check(version));
    unsigned checks = 11;
    for (const auto name : {L".", L"..", L".. ", L"cache.", L"cache ", L"a:b", L"a\\b", L"a/b"}) {
        assert(!literal_entry(name)); ++checks;
    }
    assert(literal_entry(L"plan.json") && literal_entry(L"maintenance")); checks += 2;
    admission::Object journal;
    const auto text = std::string("{\"schema\":1,\"transaction\":\"") + std::string(32, 'a') +
        "\",\"oldBuild\":1,\"newBuild\":2,\"packageSha256\":\"" + std::string(64, 'b') +
        "\",\"stage\":\"committed\",\"rollbackAttempted\":false,\"failure\":null}";
    assert(admission::parse(text, journal, true) && terminal_journal(journal));
    assert(replaceable_journal(journal));
    for (const auto stage : {"awaiting_reboot", "rollback_awaiting_reboot", "recovering", "replacing", "unknown"}) {
        auto waiting = journal;
        waiting["stage"].text = stage;
        assert(!replaceable_journal(waiting));
    }
    for (const auto stage : {"prepared", "stopping", "replacing", "starting", "health_check", "recovering",
                             "awaiting_reboot", "rollback_awaiting_reboot"}) {
        auto active = journal;
        active["stage"].text = stage;
        if (active["stage"].text == "rollback_awaiting_reboot") active["rollbackAttempted"].text = "true";
        assert(wait_for_reboot(active, true, true));
        assert(!wait_for_reboot(active, false, true)); // marker vanished on boot
        assert(!wait_for_reboot(active, true, false)); // unusable recovery files
    }
    for (const auto stage : {"unknown", "committed", "rolled_back", "repair_required"}) {
        auto inactive = journal;
        inactive["stage"].text = stage;
        assert(!wait_for_reboot(inactive, true, true));
    }
    assert(!wait_for_reboot({}, true, true));
    auto invalid = journal;
    invalid["stage"].text = "awaiting_reboot";
    invalid["failure"] = {"unknown"};
    assert(!wait_for_reboot(invalid, true, true));
    const auto plan = std::string(R"({"schema":1,"transaction":")") + std::string(32, 'a') +
        R"(","candidate":{"build":2,"version":"0.3.8","package":{"sha256":")" + std::string(64, 'b') +
        R"(","length":42}},"previous":{"build":1},"worker_sha256":")" + std::string(64, 'c') +
        R"(","reboot_marker_armed":true,"worker_pid":123,"lock_handle":"0000000000000004",)"
        R"("worker_created_filetime":"0000000000000001","sessions":[],)"
        R"("candidate_inventory":{"build":2,"hashes":{"x":"y"}},"previous_inventory":{"build":1,"hashes":{"oink-update-worker.exe":")" +
        std::string(64, 'c') + R"("}}})";
    RecoveryPlan verified;
    // Parse identical valid input in separate WinRT lifetimes. No outer
    // apartment should keep the first activation factory alive for the second.
    assert(read_plan(plan, journal, verified));
    assert(read_plan(plan, journal, verified));
    assert(verified.worker == std::string(64, 'c') && verified.version == "0.3.8");
    for (const auto& bad : {std::string(), plan.substr(0, plan.size() - 1),
            std::string(plan).replace(plan.find("0.3.8"), 5, "../xx"),
            std::string(plan).replace(plan.find(std::string(64, 'b')), 1, "a"),
            std::string(plan).replace(plan.find(std::string(64, 'c')), 1, "z"),
            std::string(plan).replace(plan.find("true"), 4, "false"),
            std::string(plan).replace(plan.find(std::string(32, 'a')), 1, "b")})
        assert(!read_plan(bad, journal, verified));
    auto repair = journal;
    repair["stage"].text = "repair_required";
    assert(replaceable_journal(repair));
    repair.erase("transaction");
    assert(!replaceable_journal(repair));
    auto changed = journal; changed["stage"].text = "rolled_back"; assert(terminal_journal(changed));
    changed = journal; changed["stage"].text = "prepared"; assert(!terminal_journal(changed));
    changed = journal; changed["schema"].text = "2"; assert(!terminal_journal(changed));
    changed = journal; changed["newBuild"].text = "0"; assert(!terminal_journal(changed));
    changed = journal; changed["extension"] = {}; assert(!terminal_journal(changed));
    changed = journal; changed.erase("packageSha256"); assert(!terminal_journal(changed));
    changed = journal; changed["oldBuild"].text = "0"; assert(!terminal_journal(changed));
    changed = journal; changed["transaction"].text = "invalid"; assert(!terminal_journal(changed));
    changed = journal; changed["rollbackAttempted"].literal = false; assert(!terminal_journal(changed));
    checks += 10;
    for (bool untrusted : {false, true}) for (bool uninstall : {false, true})
    for (bool alive : {false, true}) for (bool terminal : {false, true}) {
        assert(disposition(true, untrusted, uninstall, alive, terminal) == Disposition::live);
        const bool safe = untrusted || uninstall || !alive || terminal;
        assert(disposition(false, untrusted, uninstall, alive, terminal) ==
            (safe ? Disposition::discard : Disposition::refuse));
        checks += 2;
    }
    const auto base = std::filesystem::temp_directory_path() / ("oink-recovery-" + std::to_string(GetCurrentProcessId()));
    { Boundary volume; assert(volume.pin(base.root_path().wstring())); ++checks; }
    std::filesystem::create_directory(base);
    if (!transfer_test(base, text, plan)) return 1;
    checks += 14;
    std::filesystem::create_directories(base / "transactions" / "nested");
    std::ofstream(base / "transactions" / "nested" / "record") << "discard";
    std::ofstream(base / "maintenance.lock") << "retain";
    std::ofstream(base / "outside") << "untouched";
    const auto package = (base / "candidate.msi").wstring();
    const auto accept = [](HANDLE) { return true; };
    const auto hash = std::string("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert(!matches_payload(package, hash, 3, accept));
    std::ofstream(base / "candidate.msi") << "abc";
    assert(matches_payload(package, hash, 3, accept));
    assert(!matches_payload(package, hash, 4, accept));
    assert(!matches_payload(package, hash, 3, [](HANDLE) { return false; }));
    std::ofstream(base / "candidate.msi") << "abd";
    assert(!matches_payload(package, hash, 3, accept));
    const auto archive = base / "superseded-test";
    std::filesystem::create_directory(archive);
    std::ofstream(base / "pending.json") << "{truncated";
    std::ofstream(base / "msi-authorization.json") << "old";
    // Negative control: one extra old destination pin reproduces the
    // sharing violation, with the source and journal still intact.
    {
        Boundary origin, target, blocker;
        assert(origin.pin(base.wstring(), true) && target.pin(archive.wstring(), true) && blocker.pin(archive.wstring(), true));
        DWORD failure = 0;
        assert(!move_update(base.wstring(), archive.wstring(), origin, target,
            [&](const wchar_t* step, const std::wstring& path, DWORD error) {
                assert(!wcscmp(step, L"rename") && path.find(L"transactions") != std::wstring::npos);
                failure = error;
                return false;
            }));
        assert(failure == ERROR_SHARING_VIOLATION && std::filesystem::is_empty(archive));
        ++checks;
    }
    const auto transfer = [](const std::filesystem::path& from, const std::filesystem::path& to) {
        Boundary origin, target;
        assert(origin.pin(from.wstring(), true) && target.pin(to.wstring(), true));
        bool logged = false;
        const auto ok = move_update(from.wstring(), to.wstring(), origin, target,
            [&](const wchar_t* step, const std::wstring& path, DWORD error) {
                assert(!wcscmp(step, L"rename") && path.find(L"pending.json") != std::wstring::npos && error);
                logged = true;
                return false;
            });
        assert(ok != logged);
        return ok;
    };
    assert(transfer(base, archive));
    assert(!std::filesystem::exists(base / "pending.json"));
    assert(std::filesystem::exists(archive / "transactions" / "nested" / "record"));
    std::ofstream(base / "pending.json") << "new";
    assert(!transfer(archive, base));
    assert(std::filesystem::exists(archive / "pending.json"));
    assert(std::filesystem::exists(archive / "transactions" / "nested" / "record"));
    assert(std::filesystem::exists(archive / "msi-authorization.json"));
    std::filesystem::remove(base / "pending.json");
    assert(transfer(archive, base));
    assert(std::filesystem::file_size(base / "pending.json") == 10);
    assert(std::filesystem::file_size(base / "msi-authorization.json") == 3);
    assert(std::filesystem::is_empty(archive));
    const auto alias = base.wstring() + L"\\.. ";
    const auto literal_alias = std::wstring(L"\\\\?\\") + alias;
    assert(CreateDirectoryW(literal_alias.c_str(), nullptr));
    { Boundary ambiguous;
      if (ambiguous.pin(alias)) {
          wchar_t actual[32768]{};
          GetFinalPathNameByHandleW(ambiguous.handle, actual, 32768, FILE_NAME_NORMALIZED);
          std::wcerr << L"unsafe normalized alias accepted: " << actual << L'\n'; return 1;
      }
    }
    assert(RemoveDirectoryW(literal_alias.c_str()));
    auto validate = [](const std::wstring&) { return true; };
    HANDLE writer = CreateFileW(base.c_str(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    assert(writer != INVALID_HANDLE_VALUE);
    { Boundary contested; assert(!contested.pin(base.wstring(), true) && GetLastError() == ERROR_SHARING_VIOLATION); }
    CloseHandle(writer);
    Boundary pinned;
    assert(pinned.pin(base.wstring(), true));
    PSECURITY_DESCRIPTOR security = nullptr;
    assert(GetSecurityInfo(pinned.handle, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        nullptr, nullptr, nullptr, nullptr, &security) == ERROR_SUCCESS);
    LocalFree(security);
    writer = CreateFileW(base.c_str(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    assert(writer == INVALID_HANDLE_VALUE && GetLastError() == ERROR_SHARING_VIOLATION);
    assert(!MoveFileW(base.c_str(), (base.wstring() + L"-moved").c_str()));
    // The production walk must inspect children through the injected validator.
    unsigned visited = 0;
    assert(!discard_contents((base / "transactions").wstring(), L"", [&](const std::wstring&) { ++visited; return false; }));
    assert(visited == 1 && std::filesystem::exists(base / "transactions" / "nested" / "record"));
    assert(discard_contents((base / "transactions").wstring(), L"", validate));
    assert(std::filesystem::is_empty(base / "transactions"));
    assert(std::filesystem::exists(base / "outside"));
    // Directory handles deliberately deny DELETE while the walk is active.
    CloseHandle(pinned.handle); pinned.handle = INVALID_HANDLE_VALUE;
    assert(discard_contents(base.wstring(), L"maintenance.lock", validate));
    assert(std::filesystem::exists(base / "maintenance.lock"));
    const auto outside = base.wstring() + L"-outside";
    std::filesystem::create_directory(outside);
    std::ofstream(std::filesystem::path(outside) / "keep") << "never follow";
    // A user can waive a known loose ACL, never an unreadable descriptor,
    // a failed pin or a link installed after confirmation.
    std::wstring question;
    const auto loose = [](HANDLE, bool& writable) { writable = true; return false; };
    const auto unreadable = [](HANDLE, bool&) { return false; };
    { Boundary parent;
      assert(parent.check_parent(base.wstring(), false, &question, loose));
      assert(question == base.wstring());
    }
    { Boundary parent; assert(!parent.check_parent(base.wstring(), false, nullptr, loose)); }
    { Boundary parent; assert(parent.check_parent(base.wstring(), true, nullptr, loose)); }
    { Boundary parent; assert(!parent.check_parent(base.wstring(), true, nullptr, unreadable)); }
    assert(redirected_path(base.wstring()).empty());
    junction(base / "redirect", outside);
    assert(redirected_path((base / "redirect").wstring()) == (base / "redirect").wstring());
    assert(redirected_path((base / "redirect" / "Oink").wstring()) == (base / "redirect").wstring());
    { Boundary redirect; assert(!redirect.check_parent((base / "redirect").wstring(), true, nullptr, loose)); }
    assert(!discard_contents(base.wstring(), L"maintenance.lock", validate));
    assert(std::filesystem::exists(std::filesystem::path(outside) / "keep"));
    assert(RemoveDirectoryW((base / "redirect").c_str()));
    std::filesystem::remove_all(base);
    std::filesystem::remove_all(outside);
    checks += 17;
    std::cout << "recovery admission/filesystem checks=" << checks << '\n';
}
