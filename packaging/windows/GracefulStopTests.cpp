#include "GracefulStop.h"
#include <cassert>
#include <iostream>
int main() {
    using namespace graceful_stop;
    unsigned checks = 0;
    // Basic/quiet Settings uninstall gets the same normal Quit request as full UI.
    for (const auto ui : {L"2", L"3", L"4", L"5"})
        for (unsigned modes = 0; modes != 16; ++modes) {
            assert(permitted(ui, modes & 1, modes & 2, modes & 4, modes & 8) == (modes == 0));
            ++checks;
        }
    assert(!permitted(L"", false, false, false, false));
    assert(!permitted(L"1", false, false, false, false));
    std::cout << "graceful stop admission checks=" << checks + 2 << '\n';
}
