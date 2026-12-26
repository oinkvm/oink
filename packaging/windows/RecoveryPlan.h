#pragma once
#include "RecoveryPolicy.h"
#include "RecoveryTree.h"
#include "InstallerHash.h"
#include <windows.h>
#include <roapi.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Foundation.Collections.h>
#include <winrt/Windows.Data.Json.h>
#pragma comment(lib, "runtimeobject.lib")
#pragma comment(lib, "bcrypt.lib")

namespace recovery {
template<class Validate>
bool matches_payload(const std::wstring& name, const std::string& hash, uint64_t length, Validate validate) {
    HANDLE file = CreateFileW(name.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN, nullptr);
    if (file == INVALID_HANDLE_VALUE) return false;
    LARGE_INTEGER actual{};
    const bool match = validate(file) && opened_as(file, name) &&
        GetFileSizeEx(file, &actual) && actual.QuadPart > 0 &&
        (!length || static_cast<uint64_t>(actual.QuadPart) == length) && installer_hash::sha256(file) == hash;
    CloseHandle(file);
    return match;
}

struct RecoveryPlan {
    std::string worker, version;
    uint64_t length = 0;
};

// Project the boot evidence out of the worker's nested JSON (including
// arbitrary localized release notes). This never authorizes execution. Only
// the worker can validate signatures or install a candidate.
inline bool read_plan(const std::string& bytes, const admission::Object& journal, RecoveryPlan& result) {
    uint64_t previous = 0, candidate = 0;
    if (bytes.empty() || bytes.size() > 1024 * 1024 ||
        !admission::unsigned_value(journal, "oldBuild", previous) ||
        !admission::unsigned_value(journal, "newBuild", candidate)) return false;
    const auto hr = RoInitialize(RO_INIT_MULTITHREADED);
    if (FAILED(hr) && hr != RPC_E_CHANGED_MODE) return false;
    struct Apartment { HRESULT status; ~Apartment() { if (SUCCEEDED(status)) RoUninitialize(); } } apartment{hr};
    try {
        // On Windows build 26300, RoUninitialize can unload Windows.Web.dll
        // while JsonObject::Parse still has its factory cached. Acquire by
        // name to bypass that cache and release our local factory before
        // apartment teardown without clearing any of the host's caches.
        namespace json = winrt::Windows::Data::Json;
        const auto factory = winrt::get_activation_factory<json::IJsonObjectStatics>(
            winrt::name_of<json::JsonObject>());
        const auto plan = factory.Parse(winrt::to_hstring(bytes));
        const auto release = plan.GetNamedObject(L"candidate");
        const auto package = release.GetNamedObject(L"package");
        const auto old_inventory = plan.GetNamedObject(L"previous_inventory");
        const auto inventory = plan.GetNamedObject(L"candidate_inventory");
        const auto length = package.GetNamedNumber(L"length");
        const auto worker = winrt::to_string(plan.GetNamedString(L"worker_sha256"));
        const auto version = winrt::to_string(release.GetNamedString(L"version"));
        if (plan.GetNamedNumber(L"schema") != 1 || !plan.GetNamedBoolean(L"reboot_marker_armed") ||
            winrt::to_string(plan.GetNamedString(L"transaction")) != admission::get(journal, "transaction") ||
            !admission::hex(worker, 64) || !plan.GetNamedArray(L"sessions") ||
            !admission::hex(winrt::to_string(plan.GetNamedString(L"lock_handle")), 16) ||
            !admission::hex(winrt::to_string(plan.GetNamedString(L"worker_created_filetime")), 16) ||
            plan.GetNamedNumber(L"worker_pid") <= 0 ||
            plan.GetNamedObject(L"previous").GetNamedNumber(L"build") != static_cast<double>(previous) ||
            old_inventory.GetNamedNumber(L"build") != static_cast<double>(previous) ||
            winrt::to_string(old_inventory.GetNamedObject(L"hashes").GetNamedString(L"oink-update-worker.exe")) != worker ||
            inventory.GetNamedNumber(L"build") != static_cast<double>(candidate) ||
            !inventory.GetNamedObject(L"hashes").Size() ||
            release.GetNamedNumber(L"build") != static_cast<double>(candidate) ||
            version.empty() || version.size() > 234 ||
            version.find_first_not_of("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-+") != std::string::npos ||
            winrt::to_string(package.GetNamedString(L"sha256")) != admission::get(journal, "packageSha256") ||
            !(length > 0 && length <= 512 * 1024 * 1024) || length != static_cast<double>(static_cast<uint64_t>(length))) return false;
        result = {worker, version, static_cast<uint64_t>(length)};
        return true;
    } catch (const winrt::hresult_error&) {
        return false; // malformed JSON, absent key or wrong field type
    }
}
}
