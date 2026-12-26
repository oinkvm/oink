#pragma once
#include <algorithm>
#include <string>
#include <string_view>
#include <vector>

namespace cleanup_ownership {
inline wchar_t ascii_lower(wchar_t c) {
    return c >= L'A' && c <= L'Z' ? static_cast<wchar_t>(c + (L'a' - L'A')) : c;
}

inline bool equal(std::wstring_view left, std::wstring_view right) {
    return left.size() == right.size() && std::equal(left.begin(), left.end(), right.begin(),
        [](wchar_t a, wchar_t b) { return ascii_lower(a) == ascii_lower(b); });
}

struct ProfileKey {
    std::wstring sid;
    std::wstring key;
    bool offline;
};

inline std::vector<ProfileKey> profile_keys(const std::vector<std::wstring>& keys) {
    std::vector<ProfileKey> selected;
    for (const auto& key : keys) {
        const bool backup = key.size() > 4 && equal(std::wstring_view(key).substr(key.size() - 4), L".bak");
        const auto sid = key.substr(0, key.size() - (backup ? 4 : 0));
        if (sid.size() < 5 || !equal(std::wstring_view(sid).substr(0, 2), L"S-") ||
            sid.find_first_not_of(L"0123456789-", 2) != std::wstring::npos ||
            equal(sid, L"S-1-5-18") || equal(sid, L"S-1-5-19") || equal(sid, L"S-1-5-20")) continue;
        auto canonical = sid;
        canonical.front() = L'S';
        // Windows can keep an active TEMP profile and the actual user profile
        // at the same SID. Visit both for Oink's exact owned entries, but
        // never reuse the loaded TEMP hive when operating on the real profile.
        selected.push_back({std::move(canonical), key, backup});
    }
    return selected;
}

inline bool owns_webview(const std::vector<std::wstring>& args, const std::vector<std::wstring>& local_app_data,
                         bool (*paths_equal)(std::wstring_view, std::wstring_view) = equal) {
    constexpr std::wstring_view host_switch = L"--webview-exe-name=";
    constexpr std::wstring_view data_switch = L"--user-data-dir=";
    constexpr std::wstring_view type_switch = L"--type=";
    constexpr std::wstring_view database_switch = L"--database=";
    struct Option {
        bool seen = false;
        std::wstring_view value;
        bool read(std::wstring_view arg, std::wstring_view prefix) {
            if (arg.substr(0, prefix.size()) != prefix) return true;
            if (seen) return false;
            seen = true;
            value = arg.substr(prefix.size());
            return true;
        }
    } host, data, type, database;
    for (size_t i = 1; i < args.size(); ++i) {
        const std::wstring_view arg(args[i]);
        if (arg == L"--") break;
        if (!host.read(arg, host_switch) || !data.read(arg, data_switch) ||
            !type.read(arg, type_switch) || !database.read(arg, database_switch)) return false;
    }
    if (data.value.empty()) return false;
    return std::any_of(local_app_data.begin(), local_app_data.end(), [&](const auto& root) {
        const auto owned = root + L"\\Oink\\WebView2";
        const auto browser_data = owned + L"\\EBWebView";
        if (host.seen) return equal(host.value, L"oink.exe") &&
            (paths_equal(data.value, owned) || paths_equal(data.value, browser_data));
        // The Win10 WebView2 Runtime launches its Crashpad handler without a
        // host switch. This child still names the exact browser data directory
        // and the crash database beneath it, even after the browser exits.
        return type.value == L"crashpad-handler" && paths_equal(data.value, browser_data) &&
            paths_equal(database.value, browser_data + L"\\Crashpad");
    });
}
}
