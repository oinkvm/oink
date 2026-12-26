#include "ManualRecoveryState.h"
#include <cassert>
#include <string_view>

int main() {
    using namespace manual_recovery;
    // A same-boot invocation cannot race the installation that armed it.
    assert(first_action(false, Installation::absent, Suspension::this_package) == Action::preserve);
    assert(first_action(true, Installation::unverified, Suspension::none) == Action::preserve);
    assert(first_action(true, Installation::absent, Suspension::unverified) == Action::preserve);
    assert(first_action(true, Installation::complete, Suspension::unverified) == Action::preserve);
    assert(first_action(true, Installation::absent, Suspension::this_package) == Action::settle);
    assert(first_action(true, Installation::complete, Suspension::this_package) == Action::settle);
    // Success while resuming can represent old scripted removal. Recheck
    // Windows Installer and distinguish the next fresh install from replay.
    assert(after_settlement(Installation::absent, Suspension::none) == Action::install);
    assert(after_settlement(Installation::incomplete, Suspension::none) == Action::repair);
    assert(after_settlement(Installation::complete, Suspension::none) == Action::retire);
    assert(after_settlement(Installation::absent, Suspension::this_package) == Action::preserve);
    assert(after_settlement(Installation::complete, Suspension::unverified) == Action::preserve);
    // A registered product can already have vanished from Installer while
    // the interrupted uninstall still owes its physical and script cleanup.
    assert(removal_action(true, Installation::incomplete, Suspension::this_package) == Action::settle);
    assert(removal_action(true, Installation::absent, Suspension::this_package) == Action::settle);
    assert(removal_action(true, Installation::incomplete, Suspension::none) == Action::install);
    assert(removal_action(true, Installation::complete, Suspension::none) == Action::remove);
    assert(removal_action(false, Installation::incomplete, Suspension::this_package) == Action::preserve);
    assert(removal_action(true, Installation::incomplete, Suspension::unverified) == Action::preserve);
    assert(removal_action(false, Installation::absent, Suspension::none) == Action::retire);
    assert(removal_action(true, Installation::absent, Suspension::none) == Action::retire);
    // Re-establishing the MSI registration on the path to removal should
    // leave the exact build's mapped credential provider alone.
    using std::wstring_view;
    assert(wstring_view(install_properties(Action::settle, true)) == L"REINSTALLMODE=omus");
    assert(wstring_view(install_properties(Action::install, true)) == L"REINSTALLMODE=omus");
    assert(wstring_view(install_properties(Action::remove, true)).empty());
    assert(wstring_view(install_properties(Action::settle, false)).empty());
    assert(wstring_view(install_properties(Action::repair, false)) == L"REINSTALL=ALL REINSTALLMODE=amus");
    assert(repair_media_leaf(L"308910.msi"));
    assert(repair_media_leaf(L"Oink-Windows (2).MSI"));
    assert(!repair_media_leaf(L"../308910.msi"));
    assert(!repair_media_leaf(L"C:\\308910.msi"));
    assert(!repair_media_leaf(L"308910.msi:extra"));
    assert(!repair_media_leaf(L"\\308910.msi"));
    assert(!repair_media_leaf(L"308910.msi "));
    assert(!repair_media_leaf(L"308910\".msi"));
    assert(!repair_media_leaf(L"CON .msi"));
    assert(!repair_media_leaf(L"COM\u00B9.msi"));
    assert(!repair_media_leaf(L"NUL.other.msi"));
}
