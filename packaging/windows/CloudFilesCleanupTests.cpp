#include <windows.h>
#include <cassert>
#include <filesystem>
#include <cstdio>
#include "CloudFilesCleanup.h"
#include "UninstallReboot.h"

static unsigned unregister_calls = 0;
static HRESULT WINAPI ordinary_directory(LPCWSTR) {
    ++unregister_calls;
    return HRESULT_FROM_WIN32(ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT);
}
static HRESULT WINAPI denied(LPCWSTR) { return E_ACCESSDENIED; }

static void delete_sharing(const std::wstring& path) {
    std::filesystem::create_directories(path);
    const auto leaf = path + L"\\resident";
    constexpr auto all_shares = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    HANDLE source = CreateFileW(leaf.c_str(), GENERIC_WRITE, all_shares, nullptr, CREATE_NEW, 0, nullptr);
    assert(source != INVALID_HANDLE_VALUE);
    DWORD bytes = 0;
    assert(WriteFile(source, "resident", 8, &bytes, nullptr) && bytes == 8);
    CloseHandle(source);
    HANDLE reader = CreateFileW(leaf.c_str(), GENERIC_READ, all_shares, nullptr, OPEN_EXISTING, 0, nullptr);
    assert(reader != INVALID_HANDLE_VALUE);
    // Explorer can keep a list handle on the pinned folder as well as on
    // a resident leaf. Both names must be removable with delete sharing.
    HANDLE parent_reader = CreateFileW(path.c_str(), FILE_LIST_DIRECTORY, all_shares, nullptr, OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    assert(parent_reader != INVALID_HANDLE_VALUE);
    assert(cloud_cleanup::root(path, ordinary_directory, true, {},
        [](const auto&, HANDLE, bool, bool) -> bool {
            assert(false && "a share-delete reader does not require reboot");
            return false;
        }));
    assert(!std::filesystem::exists(path));
    char contents[8]{};
    assert(ReadFile(reader, contents, sizeof(contents), &bytes, nullptr) && bytes == sizeof(contents));
    assert(std::memcmp(contents, "resident", sizeof(contents)) == 0);
    CloseHandle(reader);
    CloseHandle(parent_reader);
}

static void delete_pending_parent(const std::wstring& path) {
    std::filesystem::create_directories(path);
    const auto leaf = path + L"\\already-pending";
    constexpr auto all_shares = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    HANDLE reader = CreateFileW(leaf.c_str(), GENERIC_READ | GENERIC_WRITE, all_shares, nullptr, CREATE_NEW, 0, nullptr);
    assert(reader != INVALID_HANDLE_VALUE);
    HANDLE deletion = cloud_cleanup::open_node(leaf, false, true);
    assert(deletion != INVALID_HANDLE_VALUE && cloud_cleanup::erase(deletion));
    CloseHandle(deletion);
    FILE_STANDARD_INFO pending{};
    assert(GetFileInformationByHandleEx(reader, FileStandardInfo, &pending, sizeof(pending)) && pending.DeletePending);
    HANDLE parent = cloud_cleanup::open_node(path, true, true);
    assert(parent != INVALID_HANDLE_VALUE);
    std::wstring leaf_name = L"already-pending";
    assert(cloud_cleanup::delete_pending(parent, leaf_name));
    assert(!cloud_cleanup::erase(parent) && GetLastError() == ERROR_DIR_NOT_EMPTY);
    CloseHandle(parent);
    std::vector<uninstall_reboot::Entry> entries;
    const auto log = [](const std::wstring& name, const wchar_t* operation, DWORD error) {
        fwprintf(stderr, L"%ls: %ls (%lu)\n", operation, name.c_str(), static_cast<unsigned long>(error));
    };
    assert(cloud_cleanup::root(path, ordinary_directory, true, log,
        [&](const auto& item, HANDLE handle, bool is_directory, bool cloud) {
            assert(cloud);
            uninstall_reboot::Entry entry{item, {}, is_directory, cloud};
            assert(uninstall_reboot::identify(handle, item, is_directory, entry.identity, cloud) == ERROR_SUCCESS);
            entries.push_back(std::move(entry));
            return true;
        }));
    assert(entries.size() == 1 && entries[0].path == path && entries[0].directory);
    CloseHandle(reader);
    assert(!std::filesystem::exists(leaf));
    assert(uninstall_reboot::remove(entries[0]) == ERROR_SUCCESS);
    assert(!std::filesystem::exists(path));
}

static void held_data(const std::wstring& path, bool replace) {
    const auto nested = path + L"\\Logs";
    const auto held = nested + L"\\oink-service.log";
    const auto readonly = path + L"\\settings.json";
    std::filesystem::create_directories(nested);
    HANDLE file = CreateFileW(held.c_str(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr, CREATE_NEW, 0, nullptr);
    assert(file != INVALID_HANDLE_VALUE);
    HANDLE settings = CreateFileW(readonly.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, FILE_ATTRIBUTE_READONLY, nullptr);
    assert(settings != INVALID_HANDLE_VALUE);
    CloseHandle(settings);

    std::vector<uninstall_reboot::Entry> entries;
    assert(cloud_cleanup::root(path, ordinary_directory, false, {},
        [&](const auto& item, HANDLE handle, bool is_directory, bool cloud) {
            assert(!cloud);
            uninstall_reboot::Entry entry{item, {}, is_directory};
            assert(uninstall_reboot::identify(handle, item, is_directory, entry.identity) == ERROR_SUCCESS);
            entries.push_back(std::move(entry));
            return true;
        }));
    assert(entries.size() == 3 && entries[0].path == held && !entries[0].directory &&
        entries[1].path == nested && entries[1].directory && entries[2].path == path && entries[2].directory);
    assert(!std::filesystem::exists(readonly));
    assert(std::filesystem::exists(held) && uninstall_reboot::remove(entries[0]) == ERROR_SHARING_VIOLATION);
    CloseHandle(file);

    auto bytes = uninstall_reboot::encode(entries);
    entries.clear();
    assert(uninstall_reboot::decode(bytes, entries));
    if (replace) {
        std::filesystem::rename(held, path + L"\\retained-original");
        const auto replacement = CreateFileW(held.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, 0, nullptr);
        assert(replacement != INVALID_HANDLE_VALUE);
        CloseHandle(replacement);
    }
    for (const auto& entry : entries) assert(uninstall_reboot::remove(entry) == ERROR_SUCCESS);
    assert(std::filesystem::exists(path) == replace);
    assert(std::filesystem::exists(held) == replace);
    bytes.pop_back();
    entries.clear();
    assert(!uninstall_reboot::decode(bytes, entries));
}

int wmain() {
    wchar_t temp[32768]; assert(GetTempPathW(32768, temp));
    // The machine's TEMP can use short names or traverse a junction. Place the
    // fixture at its final DOS path; production must still reject junctions.
    HANDLE directory = CreateFileW(temp, FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    assert(directory != INVALID_HANDLE_VALUE);
    wchar_t resolved[32768];
    const DWORD length = GetFinalPathNameByHandleW(directory, resolved, 32768, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
    CloseHandle(directory);
    assert(length > 7 && length < 32768 && wcsncmp(resolved, L"\\\\?\\", 4) == 0 && resolved[5] == L':');
    const auto base = std::wstring(resolved + 4) + L"\\oink-cloud-cleanup-" + std::to_wstring(GetCurrentProcessId());
    delete_sharing(base + L"\\delete-sharing");
    delete_pending_parent(base + L"\\delete-pending");
    held_data(base + L"\\held-clean", false);
    held_data(base + L"\\held-replaced", true);
    for (const auto name : {L"CloudLinkedFiles", L"CloudFiles"}) {
        const auto path = base + L"\\" + name;
        std::filesystem::create_directories(path + L"\\nested");
        // Diagnose host Cloud Filter availability without making this real-file
        // unit test depend on that optional OS service. No root is registered here.
        printf("Plain-directory Cloud Filter probe HRESULT=0x%08lx\n",
            static_cast<unsigned long>(cloud_cleanup::unregister_root(path.c_str())));
        HANDLE file = CreateFileW((path + L"\\nested\\data").c_str(), GENERIC_WRITE, 0, nullptr, CREATE_NEW, 0, nullptr);
        assert(file != INVALID_HANDLE_VALUE); CloseHandle(file);
        // A live non-delete-sharing handle must leave the root intact for retry.
        file = CreateFileW((path + L"\\nested\\data").c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING, 0, nullptr);
        assert(file != INVALID_HANDLE_VALUE);
        // These are real NTFS handle/containment tests, not Cloud Filter driver
        // integration tests. A plain fixture is not a registered sync root. Server
        // builders need not provide a working Cloud Files provider/filter service.
        assert(!cloud_cleanup::root(path, ordinary_directory));
        assert(std::filesystem::exists(path));
        CloseHandle(file);
        std::wstring failed_path, operation; DWORD reported = 0;
        assert(!cloud_cleanup::root(path, denied, true,
            [&](const std::wstring& failed, const wchar_t* op, DWORD error) {
                failed_path = failed; operation = op; reported = error;
            }));
        assert(failed_path == path && operation == L"CfUnregisterSyncRoot HRESULT" && reported == static_cast<DWORD>(E_ACCESSDENIED));
        assert(std::filesystem::exists(path + L"\\nested\\data"));
        assert(cloud_cleanup::root(path, ordinary_directory));
        assert(!std::filesystem::exists(path));
        assert(cloud_cleanup::root(path, ordinary_directory));
    }
    // Ancestor reparse points cannot redirect privileged cleanup. Creating an
    // NTFS junction needs no privilege and does not modify any system settings.
    const auto target = base + L"\\outside";
    for (const auto name : {L"CloudLinkedFiles", L"CloudFiles"})
        std::filesystem::create_directories(target + L"\\" + name);
    const auto link = base + L"\\link";
    auto command = L"cmd.exe /c mklink /J \"" + link + L"\" \"" + target + L"\"";
    STARTUPINFOW startup{sizeof(startup)}; PROCESS_INFORMATION process{};
    assert(CreateProcessW(nullptr, command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW, nullptr, nullptr, &startup, &process));
    assert(WaitForSingleObject(process.hProcess, 10000) == WAIT_OBJECT_0);
    DWORD exit = 1; assert(GetExitCodeProcess(process.hProcess, &exit) && exit == 0); CloseHandle(process.hThread); CloseHandle(process.hProcess);
    const unsigned before = unregister_calls;
    for (const auto name : {L"CloudLinkedFiles", L"CloudFiles"}) {
        assert(!cloud_cleanup::root(link + L"\\" + name, ordinary_directory));
        assert(unregister_calls == before);
        assert(std::filesystem::exists(target + L"\\" + name));
    }
    std::filesystem::remove_all(base);
    return 0;
}
