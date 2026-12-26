#include "CleanupOwnership.h"
#include "InstallerBarrier.h"
#include <cassert>
#include <iostream>

int main(int argc, char** argv) {
    using namespace installer_barrier;
    for (const auto state : {Execution::idle, Execution::busy, Execution::unknown}) {
        for (const auto script : {Ownership::none, Ownership::oink, Ownership::other, Ownership::unknown}) {
            assert(can_clean(state, script) == (state == Execution::idle && script == Ownership::none));
        }
    }
    const std::string scenario = argc > 1 ? argv[1] : "";
    if (scenario.empty() || scenario == "profile") {
        using cleanup_ownership::profile_keys;
        const std::wstring sid = L"S-1-5-21-1-2-3-1001";
        const std::wstring other = L"S-1-5-21-1-2-3-1002";
        for (const auto& input : {std::vector{sid, sid + L".BAK", other},
                                  std::vector{sid + L".BAK", sid, other}}) {
            const auto profiles = profile_keys(input);
            assert(profiles.size() == 3);
            const auto backup = std::find_if(profiles.begin(), profiles.end(), [](const auto& item) { return item.offline; });
            assert(backup != profiles.end() && backup->sid == sid && backup->key == sid + L".BAK");
            assert(profiles[2].sid == other && profiles[2].key == other && !profiles[2].offline);
        }
        const auto offline = profile_keys({sid + L".bak", sid + L".bak.copy", L"S-1-5-18.bak"});
        assert(offline.size() == 1 && offline.front().sid == sid && offline.front().offline);
        std::cout << "Temporary ProfileList pair selects the real offline profile\n";
    }
    if (scenario.empty() || scenario == "webview") {
        using cleanup_ownership::owns_webview;
        const std::wstring user = L"C:\\Users\\A Test\\AppData\\Local";
        const auto directory = user + L"\\Oink\\WebView2\\EBWebView";
        const auto path_arg = L"--user-data-dir=" + directory;
        const std::vector<std::wstring> roots{user};
        const auto check = [&](std::vector<std::wstring> args) { return owns_webview(args, roots); };
        assert(check({L"msedgewebview2.exe", L"--embedded-browser-webview=1", L"--webview-exe-name=oink.exe", path_arg}));
        assert(check({L"msedgewebview2.exe", L"--type=renderer", path_arg, L"--webview-exe-name=OINK.EXE"}));
        assert(!check({L"msedgewebview2.exe", path_arg, L"--webview-exe-name=AnotherApp.exe"}));
        assert(!check({L"msedgewebview2.exe", path_arg + L".other", L"--webview-exe-name=oink.exe"}));
        assert(!check({L"msedgewebview2.exe", path_arg, L"--webview-exe-name=oink.exe", path_arg}));
        assert(!check({L"msedgewebview2.exe", path_arg, L"--webview-exe-name=oink.exe", L"--webview-exe-name=Foreign.exe"}));
        assert(!check({L"msedgewebview2.exe", L"--notes=" + path_arg, L"--webview-exe-name=oink.exe"}));
        assert(!owns_webview({L"msedgewebview2.exe", path_arg, L"--webview-exe-name=oink.exe"}, {L"C:\\Users\\Other\\AppData\\Local"}));
        assert(check({L"msedgewebview2.exe", L"--type=crashpad-handler", path_arg, L"--database=" + directory + L"\\Crashpad"}));
        assert(!check({L"msedgewebview2.exe", L"--type=crashpad-handler", path_arg, L"--database=C:\\Other\\Crashpad"}));
        assert(!check({L"msedgewebview2.exe", L"--type=crashpad-handler", path_arg, L"--database=" + directory + L"\\Crashpad",
                      L"--webview-exe-name=Other.exe"}));
        std::cout << "WebView2 switches require the exact Oink host and token's data directory\n";
    }
}
