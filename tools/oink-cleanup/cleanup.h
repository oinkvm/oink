#pragma once
#include <windows.h>
#include <shlobj.h>
#include <algorithm>
#include <functional>
#include <string>
#include <utility>
#include <vector>

using Text = std::wstring;

inline bool equal(const Text& a, const Text& b) {
    return CompareStringOrdinal(a.c_str(), -1, b.c_str(), -1, TRUE) == CSTR_EQUAL;
}
inline bool starts(const Text& value, const Text& prefix) {
    return value.size() >= prefix.size() && equal(value.substr(0, prefix.size()), prefix);
}
inline bool missing(DWORD error) {
    return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND || error == ERROR_KEY_DELETED ||
        error == static_cast<DWORD>(HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)) ||
        error == static_cast<DWORD>(HRESULT_FROM_WIN32(ERROR_PATH_NOT_FOUND));
}
inline bool hex(const Text& value, size_t size) {
    return value.size() == size && value.find_first_not_of(L"0123456789abcdefABCDEF") == Text::npos;
}
inline Text join(const Text& left, const Text& right) { return left.empty() ? right : left + L"\\" + right; }

class File {
    HANDLE handle_ = INVALID_HANDLE_VALUE;
public:
    File() = default;
    explicit File(HANDLE handle) : handle_(handle) {}
    File(File&& other) noexcept : handle_(std::exchange(other.handle_, INVALID_HANDLE_VALUE)) {}
    File& operator=(File&& other) noexcept {
        if (this != &other) {
            if (*this) CloseHandle(handle_);
            handle_ = std::exchange(other.handle_, INVALID_HANDLE_VALUE);
        }
        return *this;
    }
    File(const File&) = delete;
    File& operator=(const File&) = delete;
    ~File() { if (*this) CloseHandle(handle_); }
    explicit operator bool() const { return handle_ && handle_ != INVALID_HANDLE_VALUE; }
    operator HANDLE() const { return handle_; }
};

class Key {
    HKEY key_ = nullptr;
public:
    Key() = default;
    Key(Key&& other) noexcept : key_(std::exchange(other.key_, nullptr)) {}
    Key(const Key&) = delete;
    Key& operator=(const Key&) = delete;
    ~Key() { if (key_) RegCloseKey(key_); }
    operator HKEY() const { return key_; }
    HKEY* address() { return &key_; }
};

template<class T> class Com {
    T* pointer_ = nullptr;
public:
    Com() = default;
    Com(const Com&) = delete;
    Com& operator=(const Com&) = delete;
    ~Com() { if (pointer_) pointer_->Release(); }
    explicit operator bool() const { return pointer_ != nullptr; }
    T* operator->() const { return pointer_; }
    T** address() { return &pointer_; }
};

enum class Message {
    title, confirm, removeAll, keep, remove, cancel, working, completed, incomplete,
    reboot, copy, close, dry, empty, found, removed, retained, deferred, error, log, usage, copied,
    processes, tasks, service, integrations, profiles, microphone, installer, files,
    sharingAdvice, heldFile, unknownHolder,
    installerNotStarted, installerBusy, installerUnknown, installerUnfinished, installerForeign,
};
const wchar_t* tr(Message message);
Text folder(REFKNOWNFOLDERID id);
Text newId();

enum class InstallerOutcome { ready, busy, unknown, unfinished };

struct Report {
    Report(bool dryRun, bool preserve) : dry(dryRun), keep(preserve) {}
    bool dry;
    bool keep;
    bool scheduleReboot = true;
    Text body;
    Text quarantine;
    std::vector<Text> blockedTrees;
    std::vector<Text> deferredCloudRoots;
    std::vector<Text> filesInUse;
    unsigned found = 0;
    unsigned errors = 0;
    unsigned deferred = 0;
    bool installerBlocked = false;
    InstallerOutcome installerOutcome = InstallerOutcome::ready;
    std::function<void(const wchar_t*)> progress;
    void line(Message state, const Text& item);
    void failure(const Text& object, const Text& action, DWORD code, bool itemFailure = true);
    void phase(Message message);
};

inline void result(Report& report, const Text& object, const wchar_t* action, DWORD code) {
    if (code == ERROR_SUCCESS) report.line(Message::removed, object);
    else if (!missing(code)) report.failure(object, action, code);
}

File openMetadata(const Text& path, DWORD access = FILE_READ_ATTRIBUTES,
    DWORD sharing = FILE_SHARE_READ | FILE_SHARE_WRITE);
bool pinPath(Report& report, const Text& path, std::vector<File>& pins);
bool plainFile(Report& report, const Text& path, std::vector<File>& pins,
    DWORD access = FILE_READ_ATTRIBUTES, DWORD sharing = FILE_SHARE_READ | FILE_SHARE_WRITE);
File openVerifiedDeletion(Report& report, const Text& path, File& verifiedReader);
bool eraseFileHandle(Report& report, const Text& path, HANDLE handle);
void fileFailure(Report& report, const Text& path, const wchar_t* action, DWORD code);
bool eraseTree(Report& report, const Text& path, const std::vector<Text>& preserve = {});
void eraseDataTree(Report& report, const Text& path, const std::vector<Text>& preserve);
bool prepareQuarantine(Report& report);
bool pinQuarantine(Report& report, std::vector<File>& pins);
void finishQuarantine(Report& report);
bool cancelManualUpgradeRecovery(Report& report, const Text& programFiles, bool eraseMedia);
void cleanOldQuarantines(Report& report, const Text& data);
void cleanSetupRetirements(Report& report, const Text& programFiles);
void cloudRoots(Report& report, const Text& path);

std::vector<Text> registryNames(Report& report, HKEY root, const Text& path, bool values = false);
Text registryString(HKEY root, const Text& path, const wchar_t* name);
LONG openRegistry(HKEY root, const Text& path, REGSAM access, Key& key, bool* finalLink = nullptr);
void registryKey(Report& report, HKEY root, const Text& path);
void registryValue(Report& report, HKEY root, const Text& path, const Text& name);
bool enablePrivilege(Report& report, const wchar_t* name);
bool publishedProductCode(const Text& code);
DWORD matchInstallerProductCode(const Text& code, DWORD build, bool& owned);
bool installerIdle(Report& report);
bool installerProducts(Report& report, const Text& program);
void cleanShortcuts(Report& report, const Text& directory, const Text& program);
void cleanProfiles(Report& report, const Text& program);
bool cleanMicrophone(Report& report);
Report cleanup(bool dry, bool keep, const std::function<void(const wchar_t*)>& progress = {});
Text saveReport(Report& report);
