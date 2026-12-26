#pragma once
#include <string>
#include <string_view>

namespace manual_recovery {
enum class Installation { absent, incomplete, complete, unverified };
enum class Suspension { none, this_package, unverified };
enum class Action { preserve, retire, settle, install, repair, remove };

inline bool repair_media_leaf(std::wstring_view name) {
    if (name.size() <= 4 || name.size() > 255) return false;
    std::wstring folded(name);
    for (auto& c : folded) {
        if (c < L' ' || std::wstring_view(L"\\/:*?\"<>|").find(c) != std::wstring_view::npos) return false;
        if (c >= L'A' && c <= L'Z') c += L'a' - L'A';
    }
    if (folded.compare(folded.size() - 4, 4, L".msi") != 0) return false;
    auto stem = std::wstring_view(folded).substr(0, folded.find(L'.'));
    while (!stem.empty() && stem.back() == L' ') stem.remove_suffix(1);
    if (stem == L"con" || stem == L"prn" || stem == L"aux" || stem == L"nul" ||
        stem == L"conin$" || stem == L"conout$") return false;
    return !(stem.size() == 4 && (stem.substr(0, 3) == L"com" || stem.substr(0, 3) == L"lpt") &&
        std::wstring_view(L"0123456789\u00b9\u00b2\u00b3").find(stem.back()) != std::wstring_view::npos);
}

constexpr const wchar_t* install_properties(Action action, bool removing) {
    // Removing only needs a valid MSI registration. Windows Installer's
    // package default 'a' rewrites even an equal credential provider still
    // mapped by LogonUI. 'o' retains equal versioned files for /x to remove.
    if (removing && (action == Action::settle || action == Action::install)) return L"REINSTALLMODE=omus";
    return action == Action::repair ? L"REINSTALL=ALL REINSTALLMODE=amus" : L"";
}

constexpr Action first_action(bool rebooted, Installation installation, Suspension suspension) {
    if (installation == Installation::complete && suspension == Suspension::none) return Action::retire;
    if (!rebooted || installation == Installation::unverified || suspension == Suspension::unverified) return Action::preserve;
    if (suspension == Suspension::this_package) return Action::settle;
    return installation == Installation::absent ? Action::install : Action::repair;
}

constexpr Action removal_action(bool rebooted, Installation installation, Suspension suspension) {
    if (installation == Installation::absent && suspension == Suspension::none) return Action::retire;
    if (!rebooted || installation == Installation::unverified || suspension == Suspension::unverified)
        return Action::preserve;
    if (suspension == Suspension::this_package) return Action::settle;
    return installation == Installation::complete ? Action::remove : Action::install;
}

constexpr Action after_settlement(Installation installation, Suspension suspension) {
    // The first native success may have completed REMOVE=ALL. Only after
    // observing the suspended transaction disappear can we install anew.
    if (suspension != Suspension::none) return Action::preserve;
    return first_action(true, installation, suspension);
}
}
