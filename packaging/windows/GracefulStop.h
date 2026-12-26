#pragma once
#include <string>

namespace graceful_stop {
enum class State { clear, busy, unavailable };
inline bool permitted(const std::wstring& ui, bool nested,
                      bool scheduled, bool commit, bool rollback) {
    return !nested && !scheduled && !commit && !rollback && (ui == L"2" || ui == L"3" || ui == L"4" || ui == L"5");
}
}
