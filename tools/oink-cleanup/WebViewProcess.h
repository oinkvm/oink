#pragma once
#include <windows.h>
#include <shellapi.h>
#include <winternl.h>
#include <algorithm>
#include <cstdint>
#include <string_view>
#include <string>
#include <vector>

namespace cleanup_webview {
inline constexpr wchar_t executable[] = L"msedgewebview2.exe";

inline bool arguments(HANDLE process, std::vector<std::wstring>& parsed) {
    // ProcessCommandLineInformation (60) is an NT interface, not a Win32
    // process API. It queries this already-open process without a child
    // command, WMI provider or TEMP. On an unknown layout, fail closed.
    constexpr auto command_line = static_cast<PROCESSINFOCLASS>(60);
    constexpr auto bad_length = static_cast<NTSTATUS>(0xC0000004u);
    const auto query = reinterpret_cast<decltype(&NtQueryInformationProcess)>(
        reinterpret_cast<void*>(GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtQueryInformationProcess")));
    if (!query) return false;
    ULONG needed = 0;
    const auto first = query(process, command_line, nullptr, 0, &needed);
    if (first != bad_length || needed < sizeof(UNICODE_STRING) || needed > 131072) return false;
    std::vector<BYTE> bytes(needed);
    if (query(process, command_line, bytes.data(), needed, &needed) < 0) return false;
    const auto& line = *reinterpret_cast<const UNICODE_STRING*>(bytes.data());
    const auto base = reinterpret_cast<uintptr_t>(bytes.data());
    const auto address = reinterpret_cast<uintptr_t>(line.Buffer);
    if (line.Length % sizeof(wchar_t) || line.Length == 0 || line.Length > line.MaximumLength ||
        address < base + sizeof(line) || address > base + bytes.size() ||
        line.Length > base + bytes.size() - address || address % alignof(wchar_t)) return false;
    const std::wstring text(line.Buffer, line.Length / sizeof(wchar_t));
    if (text.find(L'\0') != std::wstring::npos) return false;
    int count = 0;
    auto args = CommandLineToArgvW(text.c_str(), &count);
    if (!args) return false;
    parsed.assign(args, args + count);
    LocalFree(args);
    return !parsed.empty();
}

inline bool same_path(std::wstring_view a, std::wstring_view b) {
    return a.size() == b.size() &&
        CompareStringOrdinal(a.data(), static_cast<int>(a.size()), b.data(), static_cast<int>(b.size()), TRUE) == CSTR_EQUAL;
}

inline bool runtime_at(std::wstring_view image, const std::wstring& installation) {
    if (installation.empty()) return false;
    const auto prefix = installation + L"\\Microsoft\\EdgeWebView\\Application\\";
    if (!same_path(image.substr(0, prefix.size()), prefix)) return false;
    const auto tail = image.substr(prefix.size());
    const auto slash = tail.find(L'\\');
    return slash != std::wstring_view::npos && slash != 0 && same_path(tail.substr(slash + 1), executable) &&
        std::count(tail.begin(), tail.begin() + slash, L'.') == 3 &&
        tail.substr(0, slash).find_first_not_of(L"0123456789.") == std::wstring_view::npos;
}
}
