#include "../../../packaging/windows/ServiceOwnership.h"
#include "../ProfileList.h"
#include "../WebViewProcess.h"
#include "../../../packaging/windows/UserDataCleanup.h"
#include <cassert>
#include <filesystem>
#include <fstream>
#include <iostream>

int wmain(int argc, wchar_t** argv) {
    if (argc > 1) {
        // Wait for this test's parent to query the held process. No command
        // line, marker, or file is written into TEMP.
        const auto parent = OpenProcess(SYNCHRONIZE, FALSE, wcstoul(argv[1], nullptr, 10));
        if (!parent) return 1;
        WaitForSingleObject(parent, INFINITE);
        CloseHandle(parent);
        return 0;
    }
    const std::wstring expected = LR"("C:\Program Files\Oink\oink-service.exe")";
    for (const auto foreign : {LR"("D:\Other\oink-service.exe")", LR"("C:\Program Files\Oink\oink-service.exe" --other)",
                               LR"(C:\Program Files\Oink\oink-service.exe)", L""}) {
        assert(!service_owner::configured(SERVICE_WIN32_OWN_PROCESS, L"LocalSystem", foreign, expected));
    }
    assert(!service_owner::configured(SERVICE_WIN32_SHARE_PROCESS, L"LocalSystem", expected.c_str(), expected));
    assert(!service_owner::configured(SERVICE_WIN32_OWN_PROCESS, L"LocalService", expected.c_str(), expected));
    assert(service_owner::configured(SERVICE_WIN32_OWN_PROCESS, L"LocalSystem", expected.c_str(), expected));
    assert(!service_owner::broken(ERROR_ACCESS_DENIED, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS));
    assert(!service_owner::broken(ERROR_FILE_NOT_FOUND, SERVICE_RUNNING, SERVICE_WIN32_OWN_PROCESS));
    assert(!service_owner::broken(ERROR_INVALID_DATA, SERVICE_STOPPED, SERVICE_WIN32_SHARE_PROCESS));
    assert(service_owner::broken(ERROR_INVALID_DATA, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS));
    const auto known = [] { return true; };
    assert(!service_owner::image_or_product(ERROR_SUCCESS, L"other", 12, expected, known));
    assert(!service_owner::image_or_product(ERROR_ACCESS_DENIED, L"", 0, expected, known));
    assert(!service_owner::image_or_product(ERROR_FILE_NOT_FOUND, L"", 0, expected, [] { return false; }));
    assert(service_owner::image_or_product(ERROR_FILE_NOT_FOUND, L"", 0, expected, known));
    wchar_t temporary[32768];
    assert(GetTempPathW(static_cast<DWORD>(std::size(temporary)), temporary));
    const auto scratch = std::wstring(temporary) + L"oink-ownership-" + std::to_wstring(GetCurrentProcessId());
    const auto real = scratch + L"\\real";
    const auto transient = scratch + L"\\TEMP";
    const auto key_name = L"Software\\OinkOwnershipTest-" + std::to_wstring(GetCurrentProcessId());
    constexpr auto sid = L"S-1-5-21-1819-2021-2223-1001";
    for (const auto& home : {real, transient}) {
        std::filesystem::create_directories(home + L"\\AppData\\Local\\Oink");
        std::filesystem::create_directories(home + L"\\AppData\\Roaming\\Oink");
        std::ofstream(std::filesystem::path(home) / L"sentinel") << "keep";
    }
    {
        cleanup_profiles::Key accounts;
        assert(RegCreateKeyExW(HKEY_CURRENT_USER, key_name.c_str(), 0, nullptr, REG_OPTION_VOLATILE, KEY_ALL_ACCESS,
            nullptr, &accounts.value, nullptr) == ERROR_SUCCESS);
        for (const auto& name : {std::wstring(sid), std::wstring(sid) + L".bak"}) {
            cleanup_profiles::Key profile;
            assert(RegCreateKeyExW(accounts.value, name.c_str(), 0, nullptr, REG_OPTION_VOLATILE, KEY_ALL_ACCESS,
                nullptr, &profile.value, nullptr) == ERROR_SUCCESS);
            const auto& path = name == sid ? transient : real;
            assert(RegSetValueExW(profile.value, L"ProfileImagePath", 0, REG_SZ, reinterpret_cast<const BYTE*>(path.c_str()),
                static_cast<DWORD>((path.size() + 1) * sizeof(wchar_t))) == ERROR_SUCCESS);
        }
        unsigned handled = 0;
        const auto report = [](const auto&, const auto*, DWORD error) { std::cerr << error << '\n'; };
        const auto absent = [](LPCWSTR) { return HRESULT_FROM_WIN32(ERROR_NOT_A_CLOUD_SYNC_ROOT); };
        assert(cleanup_profiles::visit_keys(accounts.value, [&](const auto& profile, const auto& home) {
            assert(profile.sid == sid && home == (profile.offline ? real : transient));
            ++handled;
            return user_cleanup::profile(home, L"Oink", absent, report);
        }, report));
        assert(handled == 2);
    }
    assert(RegDeleteTreeW(HKEY_CURRENT_USER, key_name.c_str()) == ERROR_SUCCESS);
    assert(!std::filesystem::exists(real + L"\\AppData\\Local\\Oink"));
    assert(!std::filesystem::exists(real + L"\\AppData\\Roaming\\Oink"));
    assert(!std::filesystem::exists(transient + L"\\AppData\\Local\\Oink"));
    assert(!std::filesystem::exists(transient + L"\\AppData\\Roaming\\Oink"));
    assert(std::filesystem::exists(real + L"\\sentinel") && std::filesystem::exists(transient + L"\\sentinel"));

    wchar_t exe[32768]{};
    assert(GetModuleFileNameW(nullptr, exe, static_cast<DWORD>(std::size(exe))));
    const std::wstring local = L"C:\\Users\\A Test\\AppData\\Local";
    for (const bool owned : {true, false}) {
        const auto host = owned ? L"oink.exe" : L"other.exe";
        auto command = L"\"" + std::wstring(exe) + L"\" " + std::to_wstring(GetCurrentProcessId()) +
            L" --webview-exe-name=" + host + L" --user-data-dir=\"" + local + L"\\Oink\\WebView2\\EBWebView\"";
        STARTUPINFOW startup{sizeof(startup)};
        PROCESS_INFORMATION child{};
        // Child inherits an unavailable TEMP. CreateProcess and the native
        // query still work, even with spaces in the data directory switch.
        assert(SetEnvironmentVariableW(L"TEMP", (scratch + L"\\missing").c_str()));
        assert(CreateProcessW(exe, command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW, nullptr, nullptr, &startup, &child));
        std::vector<std::wstring> args;
        const bool read = cleanup_webview::arguments(child.hProcess, args);
        const bool belongs = read && cleanup_ownership::owns_webview(args, {local}, cleanup_webview::same_path);
        const bool terminated = TerminateProcess(child.hProcess, 0) != FALSE;
        assert(WaitForSingleObject(child.hProcess, INFINITE) == WAIT_OBJECT_0);
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
        assert(terminated && read && owned == belongs);
    }
    assert(cleanup_webview::runtime_at(
        L"C:\\Program Files (x86)\\Microsoft\\EdgeWebView\\Application\\155.0.4283.45\\msedgewebview2.exe",
        L"C:\\Program Files (x86)"));
    assert(!cleanup_webview::runtime_at(L"C:\\Temp\\msedgewebview2.exe", L"C:\\Program Files (x86)"));
    std::filesystem::remove_all(scratch);
    std::cout << "Native ProfileList, physical data, and held-process command-line tests passed\n";
}
