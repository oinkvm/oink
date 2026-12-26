// MSI stops its owned service; deferred actions end verified Oink processes that remain.
// Immediate execute-sequence preparation requests the existing normal-user Quit path.
// Product identifiers are generated from packaging/identity.json by build.py.
#include <windows.h>
#include <msiquery.h>
#include <netfw.h>
#include "../../tools/oink-cleanup/inventory.h"
#include <aclapi.h>
#include <sddl.h>
#include <shlobj.h>
#include <tlhelp32.h>
#include <userenv.h>
#include "GracefulStop.h"
#include "SetupErrors.h"
#include "ServiceOwnership.h"
#include <string>
#include <sstream>
#include <vector>
#include <cstddef>
#include <set>
#include <algorithm>
#include "identity.h"
#include "FinishInstall.h"
#include "CleanupLink.h"
#include "Relaunch.h"

static std::wstring root() {
    PWSTR path = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_ProgramFilesX64, 0, nullptr, &path))) return {};
    std::wstring value(path);
    CoTaskMemFree(path);
    return value + L"\\" ID_INSTALL_DIR;
}

static bool trusted(PSID sid) {
    for (const auto text : {L"S-1-5-18", L"S-1-5-32-544",
         L"S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"}) {
        PSID known = nullptr;
        if (!ConvertStringSidToSidW(text, &known)) return false;
        bool same = EqualSid(sid, known) != FALSE;
        LocalFree(known);
        if (same) return true;
    }
    return false;
}

static MSIHANDLE diagnostic_install = 0;
static void diagnostic(MSIHANDLE install, const std::wstring& text) {
    MSIHANDLE record = MsiCreateRecord(1);
    MsiRecordSetStringW(record, 0, L"[1]");
    MsiRecordSetStringW(record, 1, text.c_str());
    MsiProcessMessage(install, INSTALLMESSAGE_INFO, record);
    MsiCloseHandle(record);
}

static bool protected_handle(HANDLE file, bool volume_root = false, bool* loose = nullptr) {
    if (loose) *loose = false;
    BY_HANDLE_FILE_INFORMATION info{};
    const bool readable = GetFileInformationByHandle(file, &info) != FALSE;
    DWORD error = readable ? ERROR_SUCCESS : GetLastError();
    bool ok = readable && !(info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT)
        && ((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) || info.nNumberOfLinks == 1);
    std::wstring rejected = (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) ? L"reparse point" :
        info.nNumberOfLinks > 1 ? L"multiple file links" : L"unreadable file metadata";
    PSECURITY_DESCRIPTOR sd = nullptr;
    PSID owner = nullptr;
    PACL acl = nullptr;
    if (ok) {
        const DWORD security = GetSecurityInfo(file, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &owner, nullptr, &acl, nullptr, &sd);
        error = security;
        ok = security == ERROR_SUCCESS && owner && trusted(owner) && acl;
        if (loose && security == ERROR_SUCCESS && owner && !ok) *loose = true;
        rejected = security != ERROR_SUCCESS ? L"GetSecurityInfo error=" + std::to_wstring(security) :
            !owner || !trusted(owner) ? L"non-privileged or missing owner SID" : L"missing DACL";
    }
    if (ok) {
        for (DWORD index = 0; index < acl->AceCount; ++index) {
            void* raw = nullptr;
            if (!GetAce(acl, index, &raw)) { error = GetLastError(); rejected = L"unreadable ACE index=" + std::to_wstring(index); ok = false; break; }
            auto ace = static_cast<ACCESS_ALLOWED_ACE*>(raw);
            if (ace->Header.AceFlags & INHERIT_ONLY_ACE) continue;
            PSID sid = nullptr;
            if (ace->Header.AceType == ACCESS_ALLOWED_ACE_TYPE || ace->Header.AceType == ACCESS_ALLOWED_CALLBACK_ACE_TYPE)
                sid = &ace->SidStart;
            else if (ace->Header.AceType == ACCESS_ALLOWED_OBJECT_ACE_TYPE || ace->Header.AceType == ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE) {
                auto object = static_cast<ACCESS_ALLOWED_OBJECT_ACE*>(raw);
                auto offset = offsetof(ACCESS_ALLOWED_OBJECT_ACE, ObjectType);
                if (object->Flags & ACE_OBJECT_TYPE_PRESENT) offset += sizeof(GUID);
                if (object->Flags & ACE_INHERITED_OBJECT_TYPE_PRESENT) offset += sizeof(GUID);
                sid = reinterpret_cast<BYTE*>(raw) + offset;
            }
            // Deny/audit ACEs do not grant writes and are not an admission veto.
            if (!sid) continue;
            const DWORD writes = (volume_root ? 0 : FILE_APPEND_DATA) | FILE_WRITE_DATA | FILE_WRITE_EA |
                FILE_WRITE_ATTRIBUTES | FILE_DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL;
            if ((ace->Mask & writes) && !trusted(sid)) {
                LPWSTR text = nullptr; ConvertSidToStringSidW(sid, &text);
                rejected = L"untrusted write ACE index=" + std::to_wstring(index) + L", mask=" +
                    std::to_wstring(ace->Mask) + L", SID=" + (text ? text : L"unreadable");
                if (text) LocalFree(text);
                if (loose) *loose = true;
                ok = false; break;
            }
        }
    }
    if (!ok && diagnostic_install) {
        wchar_t path[32768]{};
        GetFinalPathNameByHandleW(file, path, static_cast<DWORD>(std::size(path)), FILE_NAME_NORMALIZED);
        LPWSTR text = nullptr;
        if (sd) ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, &text, nullptr);
        diagnostic(diagnostic_install, std::wstring(L"Protected check failed: path=") + path +
            L", check=" + rejected + L", attributes=" + std::to_wstring(info.dwFileAttributes) + L", links=" + std::to_wstring(info.nNumberOfLinks) +
            L", owner/DACL=" + (text ? text : L"unreadable") + L", error=" + std::to_wstring(error));
        if (text) LocalFree(text);
    }
    if (sd) LocalFree(sd);
    return ok;
}

static bool protected_path(const std::wstring& path) {
    HANDLE file = CreateFileW(path.c_str(), READ_CONTROL | FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    if (file == INVALID_HANDLE_VALUE) {
        DWORD error = GetLastError();
        return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND;
    }
    // Windows' default volume-root ACL permits creating new directories. That
    // right cannot replace the existing, pinned Program Files directory; delete
    // child, owner/DACL changes and all other writes still fail closed.
    bool ok = protected_handle(file, path.size() == 3 && path[1] == L':' && path[2] == L'\\');
    CloseHandle(file);
    return ok;
}

#include "Maintenance.h"
#include "Quiescence.h"
#include "MaintenanceCleanup.h"
#include "UserDataCleanup.h"
#include "Recovery.h"
#include "UninstallCleanup.h"
#include "UninstallRebootSchedule.h"
#include "ManualRecoveryStage.h"
#include "ManualRecoverySuspension.h"
#include "RecoveryMsi.h"
#include "UserRegistrations.h"
#include "MsiSwitchSignal.h"
#include "MicrophoneRestart.h"
#include "ipc.hpp"
#include "installed-files.h"

static std::wstring property(MSIHANDLE install, const wchar_t* name) {
    wchar_t value[32768]; DWORD size = static_cast<DWORD>(std::size(value));
    return MsiGetPropertyW(install, name, value, &size) == ERROR_SUCCESS ? std::wstring(value, size) : std::wstring();
}

static int setup_message(MSIHANDLE install, int number, std::wstring language, const std::wstring& path) {
    const auto& message = setup::messages[number - 1];
    if (language.empty()) language = property(install, L"UserLanguageID");
    const LANGID lang = language.empty() ? GetUserDefaultUILanguage() : static_cast<LANGID>(_wtoi(language.c_str()));
    const wchar_t* localized = message.en;
    switch (PRIMARYLANGID(lang)) {
    case LANG_CHINESE: {
        const auto region = SUBLANGID(lang);
        localized = region == SUBLANG_CHINESE_TRADITIONAL || region == SUBLANG_CHINESE_HONGKONG ||
            region == SUBLANG_CHINESE_MACAU ? message.zh_hant : message.zh;
        break;
    }
    case LANG_JAPANESE: localized = message.ja; break;
    case LANG_KOREAN: localized = message.ko; break;
    case LANG_PORTUGUESE: localized = message.pt_br; break;
    }
    std::wstring text(localized);
    const auto at = text.find(L"{path}");
    if (at != std::wstring::npos) text.replace(at, 6, path);
    if (number == 2) text += L"\r\n" ID_CLEANUP_URL;
    MSIHANDLE record = MsiCreateRecord(1);
    if (!record) return 0;
    MsiRecordSetStringW(record, 0, L"[1]");
    MsiRecordSetStringW(record, 1, text.c_str());
    const auto type = number == 3 ?
        static_cast<INSTALLMESSAGE>(INSTALLMESSAGE_USER | MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) : INSTALLMESSAGE_ERROR;
    const int result = MsiProcessMessage(install, type, record);
    MsiCloseHandle(record);
    return result;
}

static UINT fail(MSIHANDLE install, int code, std::wstring language = {}) {
    const auto directory = root();
    const auto link = recovery::redirected_path(directory);
    diagnostic(install, L"Oink setup refusal " + std::to_wstring(code) + L" - " + setup::reason(code) +
        (link.empty() ? L"; installation=" + directory : L"; reparse point=" + link));
    setup_message(install, setup::message(code, !link.empty()), language, link);
    return ERROR_INSTALL_FAILURE;
}

extern "C" __declspec(dllexport) UINT __stdcall OpenCleanup(MSIHANDLE install) {
    if (property(install, L"UILevel") == L"5" && !MsiGetMode(install, MSIRUNMODE_SCHEDULED)) {
        const auto hr = cleanup_link::open(ID_CLEANUP_URL);
        // DoAction cannot use MsiProcessMessage. Keep the result in the client log.
        MsiSetPropertyW(install, L"OinkCleanupLinkResult", std::to_wstring(hr).c_str());
    }
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall FinishInstall(MSIHANDLE install) {
    MsiSetPropertyW(install, L"OinkFinishFailed", L"");
    if (!finish_install::allowed(property(install, L"UILevel"), !property(install, L"Installed").empty(),
        !property(install, L"REMOVE").empty(), MsiGetMode(install, MSIRUNMODE_SCHEDULED) != FALSE,
        MsiGetMode(install, MSIRUNMODE_COMMIT) != FALSE, MsiGetMode(install, MSIRUNMODE_ROLLBACK) != FALSE)) return ERROR_SUCCESS;
    const bool launch = property(install, L"OinkLaunch") == L"1";
    const bool login = property(install, L"OINK_START_AT_LOGIN") == L"1";
    if (!launch && !login) return ERROR_SUCCESS;
    const auto directory = root();
    std::wstring arguments = L"--installer-finish";
    if (launch) arguments += L" --launch";
    if (login) arguments += L" --start-at-login";
    bool foreground_granted = false;
    const bool completed = finish_install::launch(directory + L"\\" ID_UI, arguments, directory, &foreground_granted);
    const DWORD error = GetLastError();
    const auto outcome = L"FinishInstall: launch=" + std::to_wstring(launch) + L", login=" + std::to_wstring(login) +
        L", foreground_granted=" + std::to_wstring(foreground_granted) + L", helper_completed=" +
        std::to_wstring(completed) + L", error=" + std::to_wstring(error) + L".";
    // DoAction-launched DLL actions cannot use MsiProcessMessage. Property
    // changes remain in verbose MSI logs; the Finish control spawns the owned
    // warning dialog after refreshing the result property.
    MsiSetPropertyW(install, L"OinkFinishStatus", outcome.c_str());
    if (completed) {
        MsiSetPropertyW(install, L"OinkFinishToken", L"user account, UIAccess=0, interactive session matched client");
        return ERROR_SUCCESS;
    }
    MsiSetPropertyW(install, L"OinkFinishFailed", L"1");
    // The transaction has committed. A launch error must not claim install failed.
    return ERROR_SUCCESS;
}

static std::string database_product(MSIHANDLE database) {
    MSIHANDLE view = 0, row = 0;
    std::string result;
    if (MsiDatabaseOpenViewW(database, L"SELECT `Value` FROM `Property` WHERE `Property`='ProductCode'", &view) == ERROR_SUCCESS &&
        MsiViewExecute(view, 0) == ERROR_SUCCESS && MsiViewFetch(view, &row) == ERROR_SUCCESS) {
        wchar_t value[64]; DWORD size = static_cast<DWORD>(std::size(value));
        if (MsiRecordGetStringW(row, 1, value, &size) == ERROR_SUCCESS) result = admission::guid(maintenance::narrow(value));
    }
    if (row) MsiCloseHandle(row);
    if (view) MsiCloseHandle(view);
    return result;
}

static bool system_caller() {
    HANDLE caller = nullptr;
    auto thread = admission::CallerToken::unreadable;
    if (OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &caller)) {
        thread = maintenance::system_token(caller) ? admission::CallerToken::system : admission::CallerToken::other;
        CloseHandle(caller);
    } else if (GetLastError() == ERROR_NO_TOKEN) {
        thread = admission::CallerToken::absent;
    }
    return admission::effective_system(thread, [] { return maintenance::system_process(GetCurrentProcess()); });
}

static int bind_switch_signal(MSIHANDLE install, const std::wstring& language, std::wstring& nonce, bool approved) {
    GUID guid{};
    const HRESULT generated = CoCreateGuid(&guid);
    wchar_t value[39];
    if (FAILED(generated) || StringFromGUID2(guid, value, static_cast<int>(std::size(value))) != static_cast<int>(std::size(value))) {
        diagnostic(install, L"MSI startup signal: could not name transaction control objects; HRESULT=" + std::to_wstring(generated));
        return 40;
    }
    nonce = maintenance::wide(admission::guid(maintenance::narrow(value)));
    const auto restore = nonce + (approved ? L"|1" : L"|0");
    if (MsiSetPropertyW(install, L"RestoreUpdateState", restore.c_str()) != ERROR_SUCCESS ||
        MsiSetPropertyW(install, L"FinishUpdateState", restore.c_str()) != ERROR_SUCCESS) return 19;
    if (property(install, L"WIX_UPGRADE_DETECTED").empty()) return 0;
    const auto data = nonce + L"|" + language;
    return MsiSetPropertyW(install, L"BeginMsiSwitchSignal", data.c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"RollbackMsiSwitchSignal", nonce.c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"ReleaseMsiSwitchSignal", nonce.c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"CheckReplacedProcesses", data.c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"FlushUpgradePayload", (language + (approved ? L"|1" : L"|0")).c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"ForgetManualRecovery", nonce.c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"FinishManualRecovery", nonce.c_str()) == ERROR_SUCCESS ? 0 : 19;
}

static int bind_package(MSIHANDLE install, bool approved) {
    // The active database owns ProductCode. OriginalDatabase only locates the
    // source, whose identity and exact bytes are verified again under SYSTEM.
    const auto expected = admission::guid(maintenance::narrow(ID_PRODUCT_CODE));
    MSIHANDLE active = MsiGetActiveDatabase(install);
    const bool active_matches = active && database_product(active) == expected;
    if (active) MsiCloseHandle(active);
    const auto source = property(install, L"OriginalDatabase");
    if (!active_matches) {
        diagnostic(install, L"Active MSI product mismatch; source=" + source + L"; expected=" ID_PRODUCT_CODE);
        return 13;
    }
    MSIHANDLE source_database = 0;
    const UINT opened = source.empty() || source.find(L'|') != std::wstring::npos ? ERROR_INVALID_NAME :
        MsiOpenDatabaseW(source.c_str(), MSIDBOPEN_READONLY, &source_database);
    if (opened != ERROR_SUCCESS) {
        diagnostic(install, L"MsiOpenDatabase: " + source + L"; Windows error=" + std::to_wstring(opened));
        return 14;
    }
    const bool source_matches = database_product(source_database) == expected;
    MsiCloseHandle(source_database);
    if (!source_matches) {
        diagnostic(install, L"Source MSI product mismatch: " + source + L"; expected=" ID_PRODUCT_CODE);
        return 15;
    }
    const auto hash = maintenance::sha256(source);
    if (!admission::hex(hash, 64)) {
        const auto error = GetLastError();
        diagnostic(install, L"Cannot hash source MSI: " + source + L"; Windows error=" + std::to_wstring(error));
        return 16;
    }
    std::string remove;
    std::wstring previous_cache;
    for (DWORD index = 0;; ++index) {
        wchar_t product[39];
        const UINT result = MsiEnumRelatedProductsW(ID_UPGRADE_CODE, 0, index, product);
        if (result == ERROR_NO_MORE_ITEMS) break;
        if (result != ERROR_SUCCESS) {
            diagnostic(install, L"MsiEnumRelatedProducts error=" + std::to_wstring(result));
            return 17;
        }
        const auto code = admission::guid(maintenance::narrow(product));
        if (code == expected) continue;
        if (!remove.empty()) {
            diagnostic(install, L"Multiple related products: " + maintenance::wide(remove) + L", " + product);
            return 18;
        }
        remove = code;
        wchar_t cached[32768]; DWORD size = static_cast<DWORD>(std::size(cached));
        const auto query = MsiGetProductInfoExW(product, nullptr, MSIINSTALLCONTEXT_MACHINE,
            INSTALLPROPERTY_LOCALPACKAGE, cached, &size);
        if (query == ERROR_SUCCESS && size < std::size(cached))
            previous_cache.assign(cached, size);
        if (previous_cache.find(L'|') != std::wstring::npos) previous_cache.clear();
        if (previous_cache.empty()) diagnostic(install, std::wstring(L"Could not resolve the registered LocalPackage for ") +
            product + L"; MsiGetProductInfoEx=" + std::to_wstring(query) + L". Continuing package preflight.");
    }
    auto language = property(install, L"UserLanguageID");
    if (language.empty()) language = std::to_wstring(GetUserDefaultUILanguage());
    std::wstring nonce;
    const int signal_failure = bind_switch_signal(install, language, nonce, approved);
    if (signal_failure) return signal_failure;
    const auto data = source + L"|" + maintenance::wide(hash + "|" + remove) + L"|" + previous_cache +
        (system_caller() ? L"|1|" : L"|0|") + language;
    // Pass the decision in this script only. Never accept a command-line
    // property or assume that deferred SYSTEM actions share our DLL instance.
    const auto decision = approved ? L"|1" : L"|0";
    const auto upgrade_nonce = property(install, L"WIX_UPGRADE_DETECTED").empty() ? std::wstring() : nonce;
    return MsiSetPropertyW(install, L"CheckProtectedState", (data + L"|" + nonce + decision).c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"RepairServiceRegistration", (data + L"|" + nonce + decision).c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"CheckMaintenanceLock", (data + L"|" + upgrade_nonce + decision).c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"CheckQuiescence", language.c_str()) == ERROR_SUCCESS &&
        MsiSetPropertyW(install, L"ConfigureServiceRecovery", language.c_str()) == ERROR_SUCCESS ? 0 : 19;
}

// WiX 5 queues the same inverse operation (delete by name) for a reused
// rule as for a newly created one. On Win10 22H2 even a healthy 0.3.7
// upgrade retains both rule IDs but schedules both deletes. Leave an
// already correct pair outside the transaction. Missing rules still use
// the normal WiX installation path, including rollback on a fresh install.
static bool firewall_current(const std::wstring& image) {
    namespace com = oink_task_cleanup::detail;
    const HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    if (FAILED(hr) && hr != RPC_E_CHANGED_MODE) return false;
    struct Apartment { HRESULT status; ~Apartment() { if (SUCCEEDED(status)) CoUninitialize(); } } apartment{hr};
    com::Com<INetFwPolicy2> policy;
    com::Com<INetFwRules> rules;
    if (FAILED(CoCreateInstance(__uuidof(NetFwPolicy2), nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&policy.handle))) ||
        FAILED(policy->get_Rules(&rules.handle))) return false;
    const auto installed = [&](const wchar_t* label, long protocol) {
        com::String name(label), program, group;
        com::Com<INetFwRule> rule;
        long actual = 0, profiles = 0;
        NET_FW_RULE_DIRECTION direction{};
        NET_FW_ACTION action{};
        VARIANT_BOOL enabled = VARIANT_FALSE;
        return name.handle && SUCCEEDED(rules->Item(name.handle, &rule.handle)) && rule.handle &&
            SUCCEEDED(rule->get_ApplicationName(&program.handle)) && com::equal(program.text(), image) &&
            SUCCEEDED(rule->get_Grouping(&group.handle)) && com::equal(group.text(), own::product) &&
            SUCCEEDED(rule->get_Protocol(&actual)) && actual == protocol &&
            SUCCEEDED(rule->get_Profiles(&profiles)) && profiles == NET_FW_PROFILE2_ALL &&
            SUCCEEDED(rule->get_Direction(&direction)) && direction == NET_FW_RULE_DIR_IN &&
            SUCCEEDED(rule->get_Action(&action)) && action == NET_FW_ACTION_ALLOW &&
            SUCCEEDED(rule->get_Enabled(&enabled)) && enabled == VARIANT_TRUE;
    };
    return installed(own::firewallUdp, NET_FW_IP_PROTOCOL_UDP) && installed(own::firewallTcp, NET_FW_IP_PROTOCOL_TCP);
}

// No UI: a SYSTEM caller alone is not proof of an in-app update. Require
// the installed product, live exclusive lock and protected authorization for
// these bytes. The deferred live_guard still checks the full removal tuple.
static bool installed_update(MSIHANDLE install) {
    if (!system_caller()) return false;
    recovery::Boundary product, storage;
    if (!product.pin(root(), true) || !protected_handle(product.handle) ||
        !storage.pin(maintenance::directory(), true) || !protected_handle(storage.handle)) return false;
    HANDLE lock = CreateFileW(maintenance::lock_path().c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
        OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (lock != INVALID_HANDLE_VALUE) { CloseHandle(lock); return false; }
    if (GetLastError() != ERROR_SHARING_VIOLATION) return false;
    admission::Object record;
    return maintenance::read_record(maintenance::directory() + L"\\msi-authorization.json", record) &&
        admission::worker_shape(record) &&
        admission::guid(admission::get(record, "product_code")) == admission::guid(maintenance::narrow(ID_PRODUCT_CODE)) &&
        admission::get(record, "package_sha256") == maintenance::sha256(property(install, L"OriginalDatabase"));
}

extern "C" __declspec(dllexport) UINT __stdcall CheckInstallPath(MSIHANDLE install) {
    const auto expected = root();
    if (expected.empty()) return fail(install, 3);
    auto actual = property(install, L"INSTALLFOLDER");
    if (actual.empty()) return fail(install, 1);
    while (!actual.empty() && actual.back() == L'\\') actual.pop_back();
    if (_wcsicmp(actual.c_str(), expected.c_str()) != 0) {
        diagnostic(install, L"INSTALLFOLDER=" + actual + L"; expected=" + expected);
        return fail(install, 2);
    }
    const auto upgrades = property(install, L"WIX_UPGRADE_DETECTED");
    const bool existing = !property(install, L"Installed").empty() || !upgrades.empty();
    diagnostic_install = install;
    recovery::Parents parents;
    std::wstring question;
    if (!recovery::pin_ancestors(install, parents, false, &question)) return fail(install, recovery::failure_code);
    if (!recovery::redirected_path(expected).empty()) return fail(install, 4);
    if (!question.empty()) {
        // The cached MSI cannot see this run's approval. Check only products
        // scheduled for nested removal, before asking or closing any session.
        std::wistringstream codes(upgrades);
        std::wstring product;
        while (std::getline(codes, product, L';')) {
            wchar_t version[32]{};
            DWORD size = static_cast<DWORD>(std::size(version));
            const auto result = MsiGetProductInfoExW(product.c_str(), nullptr, MSIINSTALLCONTEXT_MACHINE,
                INSTALLPROPERTY_VERSIONSTRING, version, &size);
            if (result != ERROR_SUCCESS) {
                diagnostic(install, L"Cannot query old MSI ProductVersion: " + product + L"; Windows error=" + std::to_wstring(result));
                return fail(install, 17);
            }
            if (recovery::legacy_parent_check(version)) {
                diagnostic(install, L"Old MSI rejects loose parent during nested removal: " + question +
                    L"; product=" + product + L"; ProductVersion=" + version);
                return fail(install, 26);
            }
        }
        if (property(install, L"UILevel") == L"5") {
            if (setup_message(install, 3, {}, question) != IDYES) {
                diagnostic(install, L"Oink setup cancelled at check 26: " + question);
                return ERROR_INSTALL_USEREXIT;
            }
            diagnostic(install, L"Oink setup check 26 accepted by user: " + question);
        } else if (existing && installed_update(install)) {
            diagnostic(install, L"Oink setup check 26: continuing authenticated installed update: " + question);
        } else {
            diagnostic(install, L"Oink setup check 26: no interactive approval or authorized update: " + question);
            return fail(install, 26);
        }
    }
    const bool current = existing && firewall_current(expected + L"\\" ID_UI);
    if (MsiSetPropertyW(install, L"OinkFirewallCurrent", current ? L"1" : L"") != ERROR_SUCCESS) return fail(install, 19);
    if (current) diagnostic(install, L"Keeping the existing Oink firewall rules outside WiX install rollback.");
    const int failure = bind_package(install, !question.empty());
    return failure ? fail(install, failure) : ERROR_SUCCESS;
}

static void process_diagnostic(MSIHANDLE install, const PROCESSENTRY32W& entry, const wchar_t* operation, DWORD error) {
    diagnostic(install, std::wstring(operation) + L"; image name=" + entry.szExeFile +
        L"; PID=" + std::to_wstring(entry.th32ProcessID) + L"; Windows error=" + std::to_wstring(error));
}

static bool end_oink_process(MSIHANDLE install, const PROCESSENTRY32W& entry, HANDLE process) {
    // The held query handle keeps the same process object and PID alive while
    // opening terminate access. Wait for real exit before continuing the MSI.
    const msi_switch::Handle terminate(OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, FALSE, entry.th32ProcessID));
    if (!terminate.value || !TerminateProcess(terminate.value, ERROR_CANCELLED)) {
        const DWORD error = GetLastError();
        if (WaitForSingleObject(process, 0) == WAIT_OBJECT_0) return true;
        process_diagnostic(install, entry, L"Cannot terminate installed Oink process", error);
        return false;
    }
    if (WaitForSingleObject(terminate.value, INFINITE) != WAIT_OBJECT_0) {
        process_diagnostic(install, entry, L"Cannot wait for terminated Oink process", GetLastError());
        return false;
    }
    process_diagnostic(install, entry, L"Ended installed Oink process", ERROR_SUCCESS);
    return true;
}

static bool stop_processes(MSIHANDLE install, const std::wstring& directory, bool include_worker) {
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot == INVALID_HANDLE_VALUE) {
        diagnostic(install, L"CreateToolhelp32Snapshot failed, error=" + std::to_wstring(GetLastError()));
        return false;
    }
    PROCESSENTRY32W entry{sizeof(entry)};
    bool ok = true;
    BOOL more = Process32FirstW(snapshot, &entry);
    for (; more; more = Process32NextW(snapshot, &entry)) {
        const bool installed = quiescence::product_path(directory, directory + L"\\" + entry.szExeFile,
            {ID_UI, ID_AGENT, ID_SERVICE_EXE, ID_CRASH_COLLECTOR});
        const bool worker = include_worker && (_wcsicmp(entry.szExeFile, L"worker.exe") == 0 ||
            _wcsicmp(entry.szExeFile, ID_UPDATE_WORKER) == 0);
        if (!installed && !worker) continue;
        auto report = [&](const wchar_t* operation, DWORD error) {
            process_diagnostic(install, entry, operation, error);
        };
        HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID);
        if (!process) {
            const auto error = GetLastError();
            if (error != ERROR_INVALID_PARAMETER) { report(L"Cannot identify process", error); ok = false; }
            continue;
        }
        if (WaitForSingleObject(process, 0) == WAIT_TIMEOUT) {
            const auto image = maintenance::image(process);
            if (image.empty()) {
                report(L"Cannot query image path", GetLastError()); ok = false;
            } else if (quiescence::product_path(directory, image, {ID_UI, ID_AGENT, ID_SERVICE_EXE, ID_CRASH_COLLECTOR}) ||
                (worker && maintenance::system_process(process) && (recovery::transaction_image(image) ||
                    quiescence::product_path(directory, image, {ID_UPDATE_WORKER})))) {
                auto report_path = [&](const std::wstring& path, const wchar_t* operation, DWORD error) {
                    diagnostic(install, path + L": " + operation + L"; Windows error=" + std::to_wstring(error));
                };
                cloud_cleanup::Handles pins;
                if (!uninstall::parents(image, pins, report_path)) {
                    report(L"Skipped process with unverified image directory", ERROR_ACCESS_DENIED);
                    CloseHandle(process);
                    ok = false;
                    continue;
                }
                uninstall::File binary(image, READ_CONTROL | FILE_READ_ATTRIBUTES);
                if (binary.handle == INVALID_HANDLE_VALUE || !uninstall::safe(image, binary.handle, false, report_path) ||
                    !protected_handle(binary.handle)) {
                    report(L"Skipped process with unverified image file", binary.handle == INVALID_HANDLE_VALUE ? GetLastError() : ERROR_ACCESS_DENIED);
                    CloseHandle(process);
                    ok = false;
                    continue;
                }
                if (!end_oink_process(install, entry, process)) ok = false;
            }
        }
        CloseHandle(process);
    }
    const DWORD error = GetLastError();
    CloseHandle(snapshot);
    if (error != ERROR_NO_MORE_FILES) {
        diagnostic(install, L"Process enumeration failed, error=" + std::to_wstring(error));
        ok = false;
    }
    return ok;
}

// The client-side scan is advisory: inspect only actual UI/backend/CLI/collector
// images. The elevated post-StopServices scan also covers the SYSTEM broker
// and helper; a normal user cannot query their token DACLs.
static graceful_stop::State user_sessions(const std::wstring& directory) {
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot == INVALID_HANDLE_VALUE) return graceful_stop::State::unavailable;
    PROCESSENTRY32W entry{sizeof(entry)};
    auto result = graceful_stop::State::clear;
    BOOL more = Process32FirstW(snapshot, &entry);
    while (more) {
        if (_wcsicmp(entry.szExeFile, ID_UI) == 0 || _wcsicmp(entry.szExeFile, ID_AGENT) == 0 ||
            _wcsicmp(entry.szExeFile, ID_CRASH_COLLECTOR) == 0) {
            HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID);
            if (!process) {
                if (GetLastError() != ERROR_INVALID_PARAMETER) result = graceful_stop::State::unavailable;
            } else {
                if (WaitForSingleObject(process, 0) != WAIT_OBJECT_0) {
                    const auto image = maintenance::image(process);
                    if (image.empty()) result = graceful_stop::State::unavailable;
                    else if (_wcsnicmp(image.c_str(), (directory + L"\\").c_str(), directory.size() + 1) == 0)
                        result = graceful_stop::State::busy;
                }
                CloseHandle(process);
            }
            if (result != graceful_stop::State::clear) break;
        }
        more = Process32NextW(snapshot, &entry);
    }
    if (!more && GetLastError() != ERROR_NO_MORE_FILES) result = graceful_stop::State::unavailable;
    CloseHandle(snapshot);
    return result;
}


static bool request_user_stop(MSIHANDLE install, const std::wstring& directory) {
    // Use only the actual caller's token. Never borrow Explorer/another session,
    // stop a service, send window-close/input messages, or terminate any process.
    // Execute-sequence immediate actions may run in the server while impersonating
    // the original caller; CreateProcessAsUser preserves that exact user token.
    HANDLE caller = nullptr;
    if (!OpenThreadToken(GetCurrentThread(), TOKEN_QUERY | TOKEN_DUPLICATE, TRUE, &caller)) {
        if (GetLastError() != ERROR_NO_TOKEN ||
            !OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &caller)) return false;
    }
    DWORD session = 0;
    bool ok = finish_install::normal_token(caller, session);
    HANDLE primary = nullptr;
    if (ok) ok = DuplicateTokenEx(caller, TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY, nullptr,
                                  SecurityImpersonation, TokenPrimary, &primary) != FALSE;
    CloseHandle(caller);
    const auto executable = directory + L"\\" ID_AGENT;
    cloud_cleanup::Handles pins;
    ok = ok && uninstall::parents(executable, pins, [install](const auto& path, const auto operation, const auto error) {
        diagnostic(install, path + L": " + operation + L"; Windows error=" + std::to_wstring(error));
    });
    HANDLE client = ok ? CreateFileW(executable.c_str(), READ_CONTROL | FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr) : INVALID_HANDLE_VALUE;
    ok = ok && client != INVALID_HANDLE_VALUE && protected_handle(client);
    void* environment = nullptr;
    if (ok) ok = CreateEnvironmentBlock(&environment, primary, FALSE) != FALSE;
    STARTUPINFOW startup{}; startup.cb = sizeof(startup);
    PROCESS_INFORMATION child{};
    std::wstring command = L"\"" + executable + L"\" stop";
    if (ok) {
        const DWORD flags = CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
        if (finish_install::normal_user(GetCurrentProcess(), session))
            ok = CreateProcessW(executable.c_str(), command.data(), nullptr, nullptr, FALSE, flags,
                                environment, directory.c_str(), &startup, &child) != FALSE;
        else
            ok = CreateProcessAsUserW(primary, executable.c_str(), command.data(), nullptr, nullptr, FALSE,
                                      flags, environment, directory.c_str(), &startup, &child) != FALSE;
    }
    if (client != INVALID_HANDLE_VALUE) CloseHandle(client);
    if (environment) DestroyEnvironmentBlock(environment);
    if (primary) CloseHandle(primary);
    if (child.hProcess) {
        ok = finish_install::normal_user(child.hProcess, session);
        if (ok) {
            DWORD exit_code = 0;
            // The CLI completes its own bounded Quit protocol. Do not add
            // another fixed sleep if it returns without closing the UI.
            ok = WaitForSingleObject(child.hProcess, INFINITE) == WAIT_OBJECT_0 &&
                GetExitCodeProcess(child.hProcess, &exit_code) && exit_code == ERROR_SUCCESS;
        }
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
    }
    MSIHANDLE message = MsiCreateRecord(0);
    MsiRecordSetStringW(message, 0, ok ?
        L"PrepareUserSessions: graceful installed CLI stop requested; child user token verified, UIAccess=0, caller session matched." :
        L"PrepareUserSessions: graceful stop unavailable; requires the original signed-in caller and protected installed CLI. StopServices will notify installed backends.");
    MsiProcessMessage(install, INSTALLMESSAGE_INFO, message);
    MsiCloseHandle(message);
    return ok;
}

static void info(MSIHANDLE install, const std::wstring& text) {
    MSIHANDLE record = MsiCreateRecord(0);
    MsiRecordSetStringW(record, 0, text.c_str());
    MsiProcessMessage(install, INSTALLMESSAGE_INFO, record);
    MsiCloseHandle(record);
}

// Every live installed UI/backend image (both are ID_UI) with a readable token,
// by its token session and user. The caller always reads its own processes;
// SYSTEM and elevated callers read every session. The SYSTEM pre-login backend
// is not a user session and is never recorded.
static std::vector<relaunch::Session> running_sessions(const std::wstring& directory) {
    std::vector<relaunch::Session> sessions;
    HANDLE snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot == INVALID_HANDLE_VALUE) return sessions;
    PROCESSENTRY32W entry{sizeof(entry)};
    for (BOOL more = Process32FirstW(snapshot, &entry); more; more = Process32NextW(snapshot, &entry)) {
        if (_wcsicmp(entry.szExeFile, ID_UI) != 0) continue;
        HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID);
        if (!process) continue;
        HANDLE token = nullptr;
        if (WaitForSingleObject(process, 0) == WAIT_TIMEOUT &&
            _wcsicmp(maintenance::image(process).c_str(), (directory + L"\\" ID_UI).c_str()) == 0 &&
            OpenProcessToken(process, TOKEN_QUERY, &token)) {
            alignas(TOKEN_USER) BYTE user[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE]{};
            DWORD session = 0, size = 0;
            PWSTR text = nullptr;
            if (GetTokenInformation(token, TokenUser, user, sizeof(user), &size) &&
                GetTokenInformation(token, TokenSessionId, &session, sizeof(session), &size) &&
                !finish_install::service_account(reinterpret_cast<TOKEN_USER*>(user)->User.Sid) &&
                ConvertSidToStringSidW(reinterpret_cast<TOKEN_USER*>(user)->User.Sid, &text)) {
                relaunch::add(sessions, session, text);
                LocalFree(text);
            }
            CloseHandle(token);
        }
        CloseHandle(process);
    }
    CloseHandle(snapshot);
    return sessions;
}

static UINT user_session_gate(MSIHANDLE install) {
    const auto directory = root();
    if (directory.empty()) { diagnostic(install, L"PrepareUserSessions: Program Files could not be resolved."); return ERROR_SUCCESS; }
    const bool allowed = graceful_stop::permitted(property(install, L"UILevel"),
        !property(install, L"UPGRADINGPRODUCTCODE").empty(), MsiGetMode(install, MSIRUNMODE_SCHEDULED) != FALSE,
        MsiGetMode(install, MSIRUNMODE_COMMIT) != FALSE, MsiGetMode(install, MSIRUNMODE_ROLLBACK) != FALSE);
    if (allowed) {
        // Record before the stop request; RelaunchUserSessions consumes this
        // as CustomActionData only if the transaction commits (issue #36).
        const auto data = relaunch::encode(running_sessions(directory));
        MsiSetPropertyW(install, L"RelaunchUserSessions", data.c_str());
        info(install, L"PrepareUserSessions: running Oink sessions before Quit: " + (data.empty() ? std::wstring(L"none") : data) + L".");
    }
    const auto state = user_sessions(directory);
    if (allowed && state != graceful_stop::State::clear && !request_user_stop(install, directory))
        diagnostic(install, L"PrepareUserSessions: caller Quit unavailable; SCM stop and post-stop process cleanup still apply.");
    return ERROR_SUCCESS;
}
extern "C" __declspec(dllexport) UINT __stdcall PrepareUserSessions(MSIHANDLE install) {
    return user_session_gate(install);
}

extern "C" __declspec(dllexport) UINT __stdcall CheckQuiescence(MSIHANDLE install) {
    // The service has stopped, closing its launch pipe. A UI relaunched
    // during InstallValidate may still be waiting for IPC, so end it before
    // replacing the product images, without waiting for another IPC timeout.
    const auto directory = root();
    if (directory.empty()) return fail(install, 3);
    return stop_processes(install, directory, false) ? ERROR_SUCCESS : fail(install, 8, property(install, L"CustomActionData"));
}

extern "C" __declspec(dllexport) void CALLBACK MsiSwitchSignalHostW(HWND, HINSTANCE, LPWSTR command, int) {
    ExitProcess(msi_switch::host(command));
}

extern "C" __declspec(dllexport) UINT __stdcall BeginMsiSwitchSignal(MSIHANDLE install) {
    const auto data = property(install, L"CustomActionData");
    const auto separator = data.find(L'|');
    const auto nonce = data.substr(0, separator);
    if (separator != 36 || admission::guid(maintenance::narrow(nonce)) != maintenance::narrow(nonce)) {
        diagnostic(install, L"MSI startup signal: invalid transaction data.");
        return fail(install, 40);
    }
    const DWORD result = msi_switch::begin(install, nonce);
    if (result == ERROR_SUCCESS) return ERROR_SUCCESS;
    diagnostic(install, L"MSI startup signal: holder did not become ready; Windows error=" + std::to_wstring(result));
    return fail(install, 40, data.substr(separator + 1));
}

struct SwitchImageHandle {
    HANDLE file;
    const wchar_t* role;
};

static DWORD open_switch_images(const std::wstring& directory, const msi_switch::Images& images,
    std::vector<SwitchImageHandle>& files, cloud_cleanup::Handles& handles, const cloud_cleanup::Report& report) {
    cloud_cleanup::Handles ancestors;
    if (!uninstall::parents(directory, ancestors, report)) return ERROR_ACCESS_DENIED;
    uninstall::File volume(directory, FILE_READ_ATTRIBUTES, msi_switch::image_share);
    if (volume.handle == INVALID_HANDLE_VALUE) return GetLastError();
    if (!uninstall::safe(directory, volume.handle, true, report)) return ERROR_ACCESS_DENIED;
    FILE_ID_INFO volume_id{};
    if (!GetFileInformationByHandleEx(volume.handle, FileIdInfo, &volume_id, sizeof(volume_id))) return GetLastError();
    for (size_t index = 0; index < images.size(); ++index) {
        const auto& image = images[index];
        if (!image.present) continue;
        const auto* role = msi_switch::image_roles[index];
        if (image.file.VolumeSerialNumber != volume_id.VolumeSerialNumber) return ERROR_NOT_SAME_DEVICE;
        FILE_ID_DESCRIPTOR id{};
        id.dwSize = sizeof(id);
        id.Type = ExtendedFileIdType;
        id.ExtendedFileId = image.file.FileId;
        // MSI can rename an in-use executable into its rollback storage and
        // install a different file at the old name. Open the captured identity
        // on this volume, wherever it is linked. FILE_EXECUTE is needed only
        // during the scan and is released before the next MSI action.
        const HANDLE file = OpenFileById(volume.handle, &id, FILE_EXECUTE | SYNCHRONIZE | READ_CONTROL | FILE_READ_ATTRIBUTES,
            msi_switch::image_share, nullptr, FILE_FLAG_OPEN_REPARSE_POINT);
        if (file == INVALID_HANDLE_VALUE) {
            const DWORD error = GetLastError();
            report(role, L"open captured image by FileId", error);
            if (cloud_cleanup::missing(error) || error == ERROR_DELETE_PENDING) continue;
            return error;
        }
        handles.values.push_back(file);
        FILE_ID_INFO actual{};
        if (!GetFileInformationByHandleEx(file, FileIdInfo, &actual, sizeof(actual))) return GetLastError();
        if (!msi_switch::same_image(image.file, actual) || !protected_handle(file)) return ERROR_ACCESS_DENIED;
        files.push_back({file, role});
    }
    return ERROR_SUCCESS;
}

static bool stop_switch_images(MSIHANDLE install, const std::vector<SwitchImageHandle>& images) {
    // The documented process-image name APIs return strings, which cannot
    // prove which file backs the process once MSI reuses an installed name.
    // Windows' ProcessImageFileMapping (44) takes a FILE_EXECUTE handle and
    // compares its section object to the process's original image in kernel.
    // Resolve this undocumented query dynamically and fail the gate if it is
    // unavailable. https://learn.microsoft.com/windows/win32/api/winternl/nf-winternl-ntqueryinformationprocess
    using QueryProcess = LONG (NTAPI*)(HANDLE, ULONG, PVOID, ULONG, PULONG);
    const auto address = GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtQueryInformationProcess");
    if (!address) {
        diagnostic(install, L"NtQueryInformationProcess is unavailable; Windows error=" + std::to_wstring(GetLastError()));
        return false;
    }
    QueryProcess query = nullptr;
    static_assert(sizeof(query) == sizeof(address));
    std::memcpy(&query, &address, sizeof(query));
    constexpr ULONG image_mapping = 44;
    constexpr DWORD different_image = 0xc0000001; // STATUS_UNSUCCESSFUL
    const auto raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (raw == INVALID_HANDLE_VALUE) {
        diagnostic(install, L"CreateToolhelp32Snapshot failed; Windows error=" + std::to_wstring(GetLastError()));
        return false;
    }
    const msi_switch::Handle snapshot(raw);
    PROCESSENTRY32W entry{sizeof(entry)};
    bool ok = true;
    for (BOOL more = Process32FirstW(snapshot.value, &entry); more; more = Process32NextW(snapshot.value, &entry)) {
        const bool named = std::any_of(msi_switch::image_roles.begin(), msi_switch::image_roles.end(),
            [&](const wchar_t* role) { return _wcsicmp(entry.szExeFile, role) == 0; });
        const msi_switch::Handle process(OpenProcess(PROCESS_QUERY_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID));
        if (!process.value) {
            const DWORD error = GetLastError();
            if (named && error != ERROR_INVALID_PARAMETER) {
                process_diagnostic(install, entry, L"Cannot query Oink image mapping", error);
                ok = false;
            }
            continue;
        }
        if (WaitForSingleObject(process.value, 0) == WAIT_OBJECT_0) continue;
        for (const auto& image : images) {
            auto file = image.file;
            const DWORD status = static_cast<DWORD>(query(process.value, image_mapping, &file, sizeof(file), nullptr));
            if (status == ERROR_SUCCESS) {
                diagnostic(install, L"Matched mapped Oink file identity; role=" + std::wstring(image.role) +
                    L"; PID=" + std::to_wstring(entry.th32ProcessID));
                if (!end_oink_process(install, entry, process.value)) ok = false;
                break;
            }
            if (named && status != different_image && WaitForSingleObject(process.value, 0) == WAIT_TIMEOUT) {
                diagnostic(install, L"Cannot verify Oink process image; PID=" + std::to_wstring(entry.th32ProcessID) +
                    L"; NTSTATUS=" + std::to_wstring(status));
                ok = false;
                break;
            }
        }
    }
    const DWORD error = GetLastError();
    if (error == ERROR_NO_MORE_FILES) return ok;
    diagnostic(install, L"Process enumeration failed; Windows error=" + std::to_wstring(error));
    return false;
}

static int check_switch_images(MSIHANDLE install, const std::wstring& nonce) {
    const auto directory = root();
    if (directory.empty()) return 3;
    const auto report = [&](const std::wstring& path, const wchar_t* operation, DWORD error) {
        diagnostic(install, path + L": " + operation + L"; Windows error=" + std::to_wstring(error));
    };
    msi_switch::Images originals{}, current{};
    cloud_cleanup::Handles pins;
    DWORD error = msi_switch::read_images(nonce, originals);
    if (error != ERROR_SUCCESS) {
        report(directory, L"read original Oink image identity snapshot", error);
        return 41;
    }
    error = msi_switch::capture_images(directory, current, pins, report);
    if (error != ERROR_SUCCESS) {
        report(directory, L"capture current Oink image identities", error);
        return 41;
    }
    for (size_t index = 0; index < current.size(); ++index) {
        if (current[index].present && originals[index].present &&
            msi_switch::same_image(current[index].file, originals[index].file)) current[index].present = FALSE;
    }
    std::vector<SwitchImageHandle> files;
    error = open_switch_images(directory, originals, files, pins, report);
    if (error == ERROR_SUCCESS) error = open_switch_images(directory, current, files, pins, report);
    if (error != ERROR_SUCCESS) {
        report(directory, L"verify Oink image identities for process scan", error);
        return 41;
    }
    return stop_switch_images(install, files) ? 0 : 8;
}

extern "C" __declspec(dllexport) UINT __stdcall ReleaseMsiSwitchSignal(MSIHANDLE install) {
    const auto nonce = property(install, L"CustomActionData");
    if (nonce.size() != 36 || admission::guid(maintenance::narrow(nonce)) != maintenance::narrow(nonce)) {
        diagnostic(install, L"MSI startup signal: invalid release transaction data.");
        return ERROR_SUCCESS;
    }
    if (MsiGetMode(install, MSIRUNMODE_ROLLBACK)) {
        const int failure = check_switch_images(install, nonce);
        if (failure) diagnostic(install, L"MSI startup signal: rollback image scan result=" + std::to_wstring(failure));
    }
    const DWORD result = msi_switch::release(nonce);
    if (result == ERROR_SUCCESS) diagnostic(install, L"MSI startup signal released.");
    else diagnostic(install, L"MSI startup signal: explicit release failed; Windows error=" + std::to_wstring(result) +
        L". The holder observes MSI execution host exit.");
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall CheckReplacedProcesses(MSIHANDLE install) {
    // The frozen nested 0.3.6/0.3.7 CAs still refuse running clients. End
    // processes that entered after the first scan, once InstallFiles has
    // replaced the old UI. Later new UI instances observe the active gate.
    const auto data = property(install, L"CustomActionData");
    const auto separator = data.find(L'|');
    const auto nonce = data.substr(0, separator);
    if (separator != 36 || admission::guid(maintenance::narrow(nonce)) != maintenance::narrow(nonce)) {
        diagnostic(install, L"MSI image scan: invalid transaction data.");
        return fail(install, 41);
    }
    const int failure = check_switch_images(install, nonce);
    return failure ? fail(install, failure, data.substr(separator + 1)) : ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall FlushUpgradePayload(MSIHANDLE install) {
    const auto directory = root();
    cloud_cleanup::Handles pins;
    // InstallFiles completes while NTFS can still hold file bytes and directory
    // metadata in its write cache. Flush the actual protected install volume
    // in the first script, before the outer action enters the old MSI. The
    // volume handle also covers staged replacements of mapped product files.
    const auto data = property(install, L"CustomActionData");
    const auto separator = data.find(L'|');
    const bool approved = separator != std::wstring::npos && data.substr(separator + 1) == L"1";
    recovery::Parents parents;
    recovery::Boundary product;
    const bool pinned = approved
        ? recovery::pin_ancestors(install, parents, true) && product.pin(directory, true) && protected_handle(product.handle)
        : uninstall_reboot::pin_program_files(directory, pins);
    const DWORD result = pinned ? manual_recovery::flush_volume(directory) : ERROR_ACCESS_DENIED;
    diagnostic(install, L"FlushUpgradePayload: Windows error=" + std::to_wstring(result));
    return result == ERROR_SUCCESS ? ERROR_SUCCESS : fail(install, 46, data.substr(0, separator));
}

static int check_service(MSIHANDLE install, bool& exists, DWORD* defect = nullptr) {
    exists = false;
    SC_HANDLE scm = OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT);
    if (!scm) {
        diagnostic(install, L"OpenSCManager failed, error=" + std::to_wstring(GetLastError()));
        return 9;
    }
    SC_HANDLE service = OpenServiceW(scm, ID_SERVICE, SERVICE_QUERY_CONFIG);
    const DWORD open_error = service ? ERROR_SUCCESS : GetLastError();
    CloseServiceHandle(scm);
    if (!service) {
        if (open_error == ERROR_SERVICE_DOES_NOT_EXIST) return 0;
        diagnostic(install, L"OpenService(OinkInput) failed, error=" + std::to_wstring(open_error));
        return open_error == ERROR_SERVICE_MARKED_FOR_DELETE ? 48 : 20;
    }
    exists = true;
    DWORD needed = 0;
    std::vector<BYTE> bytes(8192); // documented maximum for QueryServiceConfig
    auto config = reinterpret_cast<QUERY_SERVICE_CONFIGW*>(bytes.data());
    const BOOL queried = QueryServiceConfigW(service, config, static_cast<DWORD>(bytes.size()), &needed);
    const DWORD error = queried ? ERROR_SUCCESS : GetLastError();
    CloseServiceHandle(service);
    if (!queried) {
        if (defect) *defect = error;
        diagnostic(install, L"QueryServiceConfig(OinkInput) failed, error=" + std::to_wstring(error));
        return error == ERROR_SERVICE_MARKED_FOR_DELETE ? 48 : 21;
    }
    const auto directory = root();
    const auto expected = L"\"" + directory + L"\\" ID_SERVICE_EXE L"\"";
    if (config->dwServiceType != SERVICE_WIN32_OWN_PROCESS) return 22;
    if (!config->lpServiceStartName || _wcsicmp(config->lpServiceStartName, L"LocalSystem") != 0) return 23;
    if (directory.empty() || !config->lpBinaryPathName || _wcsicmp(config->lpBinaryPathName, expected.c_str()) != 0) return 10;
    return 0;
}

extern "C" __declspec(dllexport) UINT __stdcall ConfigureServiceRecovery(MSIHANDLE install) {
    // MsiServiceConfigFailureActions does not reliably configure SCM recovery
    // (documented under MsiConfigureServices). Apply the SCM policy directly
    // after the new service is installed, before its first start.
    SC_HANDLE scm = OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT);
    SC_HANDLE service = scm ? OpenServiceW(scm, ID_SERVICE, SERVICE_CHANGE_CONFIG | SERVICE_START) : nullptr;
    // Recover transient crashes without spinning forever on persistent faults.
    // A full day without a fault restores the two automatic restart attempts.
    SC_ACTION actions[] = {{SC_ACTION_RESTART, 5000}, {SC_ACTION_RESTART, 5000}, {SC_ACTION_NONE, 0}};
    SERVICE_FAILURE_ACTIONSW policy{86400, nullptr, nullptr, static_cast<DWORD>(std::size(actions)), actions};
    SERVICE_FAILURE_ACTIONS_FLAG on_clean_report{FALSE};
    const bool actions_ok = service && ChangeServiceConfig2W(service, SERVICE_CONFIG_FAILURE_ACTIONS, &policy);
    const bool ok = actions_ok && ChangeServiceConfig2W(service, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, &on_clean_report);
    const DWORD error = ok ? ERROR_SUCCESS : GetLastError();
    if (service) CloseServiceHandle(service);
    if (scm) CloseServiceHandle(scm);
    if (!ok) {
        diagnostic(install, std::wstring(L"ConfigureServiceRecovery: ") + (actions_ok ? L"set non-crash failure flag" : L"set crash actions") +
            L"; SCM error=" + std::to_wstring(error));
        return fail(install, 34, property(install, L"CustomActionData"));
    }
    // StartServices and InstallFinalize follow this action. A successful SCM
    // change is visible immediately, but the next boot must also see the
    // recovery policy after a completed install. Flush the SYSTEM hive once,
    // after both writes and before starting the newly configured service.
    // https://learn.microsoft.com/windows/win32/api/winreg/nf-winreg-regflushkey
    HKEY system = nullptr;
    const LSTATUS opened = RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SYSTEM", 0, KEY_QUERY_VALUE, &system);
    if (opened != ERROR_SUCCESS) {
        diagnostic(install, L"ConfigureServiceRecovery: open SYSTEM hive for persistence; Windows error=" + std::to_wstring(opened));
        return fail(install, 42, property(install, L"CustomActionData"));
    }
    const LSTATUS persisted = RegFlushKey(system);
    RegCloseKey(system);
    if (persisted != ERROR_SUCCESS) {
        diagnostic(install, L"ConfigureServiceRecovery: flush SYSTEM hive; Windows error=" + std::to_wstring(persisted));
        return fail(install, 42, property(install, L"CustomActionData"));
    }
    diagnostic(install, L"ConfigureServiceRecovery: SYSTEM hive flushed before service start.");
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall ClassifyRemoval(MSIHANDLE install) {
    MsiSetPropertyW(install, L"OinkRestartService", L"");
    MsiSetPropertyW(install, L"OinkSharedRemoval", L"");
    MsiSetPropertyW(install, L"OinkWorkerRemoval", L"");
    MsiSetPropertyW(install, L"QuiesceUninstall", L"");
    MsiSetPropertyW(install, L"CleanupUninstallService", L"");
    MsiSetPropertyW(install, L"CleanupInstalledFiles", L"");
    const auto active_code = admission::guid(maintenance::narrow(ID_PRODUCT_CODE));
    for (DWORD index = 0;; ++index) {
        wchar_t product[39];
        const UINT result = MsiEnumRelatedProductsW(ID_UPGRADE_CODE, 0, index, product);
        if (result == ERROR_NO_MORE_ITEMS) break;
        if (result != ERROR_SUCCESS) {
            diagnostic(install, L"Uninstall: cannot enumerate other Oink registrations; Windows error=" + std::to_wstring(result));
            break;
        }
        if (admission::guid(maintenance::narrow(product)) != active_code && MsiQueryProductStateW(product) == INSTALLSTATE_DEFAULT) {
            MsiSetPropertyW(install, L"OinkSharedRemoval", L"1");
            diagnostic(install, std::wstring(L"Uninstall: preserving shared Oink state for registered product ") + product);
            return ERROR_SUCCESS;
        }
    }

    SC_HANDLE scm = OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT);
    SC_HANDLE service = scm ? OpenServiceW(scm, ID_SERVICE, SERVICE_QUERY_STATUS) : nullptr;
    SERVICE_STATUS state{};
    if (service && QueryServiceStatus(service, &state) &&
        (state.dwCurrentState == SERVICE_RUNNING || state.dwCurrentState == SERVICE_START_PENDING))
        MsiSetPropertyW(install, L"OinkRestartService", L"1");
    if (service) CloseServiceHandle(service);
    if (scm) CloseServiceHandle(scm);

    // Legacy workers remove a failed candidate with /x. Preserve their data
    // only for the exact authorized SYSTEM package and a still-held lock.
    // A stale or unreadable record never turns an ordinary removal into rollback.
    if (!system_caller()) return ERROR_SUCCESS;
    recovery::Parents ancestors;
    recovery::Boundary product, storage;
    if (!recovery::pin_ancestors(install, ancestors) ||
        !product.pin(root(), true) || !protected_handle(product.handle) ||
        !storage.pin(maintenance::directory(), true) || !protected_handle(storage.handle)) return ERROR_SUCCESS;
    HANDLE lock = CreateFileW(maintenance::lock_path().c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
        OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (lock != INVALID_HANDLE_VALUE) { CloseHandle(lock); return ERROR_SUCCESS; }
    if (GetLastError() != ERROR_SHARING_VIOLATION) return ERROR_SUCCESS;
    admission::Object record;
    const auto code = admission::guid(maintenance::narrow(ID_PRODUCT_CODE));
    const auto hash = maintenance::sha256(property(install, L"OriginalDatabase"));
    if (maintenance::read_record(maintenance::directory() + L"\\msi-authorization.json", record) &&
        admission::worker_shape(record) && admission::guid(admission::get(record, "product_code")) == code &&
        admission::get(record, "package_sha256") == hash && admission::get(record, "remove_product_code").empty()) {
        diagnostic(install, L"Uninstall: authorized worker is removing its candidate; retaining transaction and user state.");
        MsiSetPropertyW(install, L"OinkWorkerRemoval", L"1");
        MsiSetPropertyW(install, L"QuiesceUninstall", L"1");
        MsiSetPropertyW(install, L"CleanupUninstallService", L"1");
        MsiSetPropertyW(install, L"CleanupInstalledFiles", L"1");
    }
    return ERROR_SUCCESS;
}

static SC_HANDLE open_removal_service(MSIHANDLE install, DWORD rights) {
    SC_HANDLE scm = OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT);
    SC_HANDLE service = scm ? OpenServiceW(scm, ID_SERVICE, rights) : nullptr;
    const DWORD error = service ? ERROR_SUCCESS : GetLastError();
    if (scm) CloseServiceHandle(scm);
    if (!service && error != ERROR_SERVICE_DOES_NOT_EXIST) {
        if (error == ERROR_SERVICE_MARKED_FOR_DELETE)
            diagnostic(install, L"Uninstall: OinkInput is already marked for deletion; SCM removes it after the last handle closes.");
        else diagnostic(install, L"Uninstall cannot open OinkInput; access=" + std::to_wstring(rights) +
                        L"; Windows error=" + std::to_wstring(error));
    }
    return service;
}

static SC_HANDLE owned_service(MSIHANDLE install, DWORD rights) {
    // Restart only the original, healthy Oink service on rollback. Stopping
    // uses the running process identity below, regardless of configuration drift.
    if (rights & SERVICE_START) {
        bool exists = false;
        if (const auto reason = check_service(install, exists)) {
            diagnostic(install, L"Uninstall rollback cannot verify OinkInput configuration; reason=" +
                std::to_wstring(reason) + L" - " + setup::reason(reason));
            return nullptr;
        }
        if (!exists) return nullptr;
    }
    SC_HANDLE service = open_removal_service(install, rights | SERVICE_QUERY_STATUS);
    if (!service) {
        return nullptr;
    }
    SERVICE_STATUS_PROCESS status{};
    DWORD size = 0;
    if (!QueryServiceStatusEx(service, SC_STATUS_PROCESS_INFO, reinterpret_cast<BYTE*>(&status), sizeof(status), &size)) {
        diagnostic(install, L"Uninstall cannot query OinkInput PID; Windows error=" + std::to_wstring(GetLastError()));
        CloseServiceHandle(service);
        return nullptr;
    }
    if (status.dwProcessId) {
        HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, status.dwProcessId);
        const auto image = process ? maintenance::image(process) : std::wstring();
        const auto path = root() + L"\\" ID_SERVICE_EXE;
        auto report = [install](const std::wstring& entry, const wchar_t* operation, DWORD code) {
            diagnostic(install, entry + L": " + operation + L"; Windows error=" + std::to_wstring(code));
        };
        cloud_cleanup::Handles pins;
        bool verified = false;
        if (process && _wcsicmp(image.c_str(), path.c_str()) == 0 && uninstall::parents(path, pins, report)) {
            uninstall::File file(path, READ_CONTROL | FILE_READ_ATTRIBUTES);
            verified = file.handle != INVALID_HANDLE_VALUE && uninstall::safe(path, file.handle, false, report);
        }
        if (process) CloseHandle(process);
        if (!verified) {
            diagnostic(install, L"Uninstall will not control an unverified OinkInput process; PID=" +
                std::to_wstring(status.dwProcessId) + L"; image=" + image);
            CloseServiceHandle(service);
            return nullptr;
        }
    }
    return service;
}

static void request_service_stop(MSIHANDLE install, SC_HANDLE service) {
    SERVICE_STATUS state{};
    if (ControlService(service, SERVICE_CONTROL_STOP, &state)) return;
    const DWORD error = GetLastError();
    if (error != ERROR_SERVICE_NOT_ACTIVE)
        diagnostic(install, L"Uninstall could not request SCM stop for OinkInput; Windows error=" + std::to_wstring(error));
}

extern "C" __declspec(dllexport) UINT __stdcall RestoreUninstallService(MSIHANDLE install) {
    SC_HANDLE service = owned_service(install, SERVICE_START);
    if (service) {
        if (!StartServiceW(service, 0, nullptr) && GetLastError() != ERROR_SERVICE_ALREADY_RUNNING)
            diagnostic(install, L"Uninstall rollback could not restart OinkInput; Windows error=" + std::to_wstring(GetLastError()));
        CloseServiceHandle(service);
    }
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall UninstallIntent(MSIHANDLE install) {
    constexpr wchar_t pending[] = L"UninstallProductCode";
    // WiX receives the bare UUID in identity.h. The Registry table's
    // [ProductCode] and MSI API use the brace-delimited GUID. Reading that
    // into the bare UUID buffer returns ERROR_MORE_DATA before comparison.
    constexpr wchar_t product[] = L"{" ID_PRODUCT_CODE L"}";
    HKEY key = nullptr;
    auto code = RegOpenKeyExW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\" ID_DATA_DIRECTORY, REG_OPTION_OPEN_LINK,
        KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY, &key);
    const bool rollback = MsiGetMode(install, MSIRUNMODE_ROLLBACK) != FALSE;
    if (code == ERROR_SUCCESS) {
        wchar_t current[std::size(product)]{};
        DWORD bytes = sizeof(current);
        code = RegGetValueW(key, nullptr, rollback ? pending : L"ProductCode", RRF_RT_REG_SZ, nullptr, current, &bytes);
        if (code == ERROR_SUCCESS && bytes == sizeof(current) && current[std::size(current) - 1] == L'\0' &&
            _wcsicmp(current, product) == 0) {
            // Win10 22H2 can return an installed MSI ProductState after a
            // power cut with the uninstall still suspended. Persist the exact
            // product's intent before stopping its service. Do not infer
            // ownership from global rollback records. Rollback removes this
            // value, and MSI's RemoveRegistry table clears it on install.
            code = rollback ? RegDeleteValueW(key, pending) : RegSetValueExW(key, pending, 0, REG_SZ,
                reinterpret_cast<const BYTE*>(product), sizeof(product));
            if (code == ERROR_SUCCESS) code = RegFlushKey(key);
            diagnostic(install, std::wstring(rollback ? L"Clear" : L"Record") +
                L" Oink uninstall intent; Windows error=" + std::to_wstring(code));
        } else if (!rollback || code != ERROR_FILE_NOT_FOUND) {
            diagnostic(install, L"Oink uninstall intent skipped; registration does not match this package, Windows error=" +
                std::to_wstring(code));
        }
        RegCloseKey(key);
    } else if (!rollback || code != ERROR_FILE_NOT_FOUND) {
        diagnostic(install, L"Oink uninstall intent could not open the product registration; Windows error=" + std::to_wstring(code));
    }
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall QuiesceUninstall(MSIHANDLE install) {
    SC_HANDLE service = owned_service(install, SERVICE_STOP | SERVICE_QUERY_STATUS);
    if (service) {
        request_service_stop(install, service);
        // Follow SCM checkpoint progress only for the service's own advertised
        // wait hint. Hung services stop advancing it; terminate their verified
        // product process without blocking the rest of the removal.
        SERVICE_STATUS state{};
        DWORD checkpoint = 0;
        ULONGLONG changed = GetTickCount64();
        while (QueryServiceStatus(service, &state) && state.dwCurrentState == SERVICE_STOP_PENDING) {
            const auto now = GetTickCount64();
            if (checkpoint != state.dwCheckPoint) { checkpoint = state.dwCheckPoint; changed = now; }
            if (now - changed >= state.dwWaitHint) {
                diagnostic(install, L"Uninstall: OinkInput did not advance its stop checkpoint within its SCM wait hint.");
                break;
            }
            Sleep((std::max)(1UL, (std::min)(1000UL, state.dwWaitHint / 10UL)));
        }
        CloseServiceHandle(service);
    }
    const auto directory = root();
    if (directory.empty()) diagnostic(install, L"QuiesceUninstall: Program Files could not be resolved.");
    else stop_processes(install, directory, property(install, L"CustomActionData") != L"1");
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall CleanupUninstallService(MSIHANDLE install) {
    const bool final_removal = property(install, L"CustomActionData") != L"1";
    // Disable the retry source before the final process scan. A scheduled
    // retry could otherwise relaunch a copied worker after the initial stop.
    if (final_removal) recovery::reset_tasks(install);
    // This MSI owns the fixed OinkInput registration. An altered account or
    // image path does not transfer ownership of the registration. DeleteService
    // only marks the registration for deletion if a process is still running.
    // QuiesceUninstall and the final scan alone control verified Oink processes.
    SC_HANDLE service = open_removal_service(install, DELETE);
    if (service) {
        if (!DeleteService(service) && GetLastError() != ERROR_SERVICE_MARKED_FOR_DELETE)
            diagnostic(install, L"Uninstall could not delete OinkInput service; Windows error=" + std::to_wstring(GetLastError()));
        CloseServiceHandle(service);
    }
    const auto directory = root();
    if (!directory.empty()) stop_processes(install, directory, final_removal);
    return ERROR_SUCCESS;
}

// Commit-only, as SYSTEM, after the new OinkInput started: Windows Installer runs
// it only once the whole transaction (including nested old-product removal)
// succeeded, so a rolled-back install never reopens anything. Publishing is by
// rename into the protected maintenance directory, whose name-change
// notification already wakes the service's update engine; the service, not this
// short-lived installer process, creates the UI (WTSQueryUserToken of that
// session, never the installer's possibly elevated or SYSTEM token).
extern "C" __declspec(dllexport) UINT __stdcall RelaunchUserSessions(MSIHANDLE install) {
    std::vector<relaunch::Session> sessions;
    if (!relaunch::decode(property(install, L"CustomActionData"), sessions)) {
        info(install, L"RelaunchUserSessions: malformed session record; Oink is not reopened.");
        return ERROR_SUCCESS;
    }
    if (sessions.empty()) return ERROR_SUCCESS;
    const auto directory = maintenance::directory();
    // The in-app updater's worker drives its own msiexec under a pending
    // journal and reopens its drained sessions after health; it owns that relaunch.
    if (!maintenance::absent(directory + L"\\pending.json")) {
        info(install, L"RelaunchUserSessions: an update transaction owns the relaunch.");
        return ERROR_SUCCESS;
    }
    const auto temporary = directory + L"\\relaunch.new", target = directory + L"\\relaunch.json";
    const auto text = relaunch::json(sessions);
    bool ok = protected_path(directory);
    HANDLE file = ok ? CreateFileW(temporary.c_str(), GENERIC_WRITE, 0, nullptr, CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH, nullptr) : INVALID_HANDLE_VALUE;
    DWORD written = 0;
    ok = file != INVALID_HANDLE_VALUE && WriteFile(file, text.data(), static_cast<DWORD>(text.size()), &written, nullptr) &&
        written == text.size() && FlushFileBuffers(file);
    if (file != INVALID_HANDLE_VALUE) CloseHandle(file);
    ok = ok && MoveFileExW(temporary.c_str(), target.c_str(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH);
    const DWORD error = ok ? ERROR_SUCCESS : GetLastError();
    info(install, L"RelaunchUserSessions: " + relaunch::encode(sessions) + (ok ? L" handed to OinkInput." :
        L" not published; error=" + std::to_wstring(error) + L". Open Oink from the Start menu."));
    return ERROR_SUCCESS;
}

static bool checked_action_data(MSIHANDLE install, std::vector<std::wstring>& parts) {
    const auto data = property(install, L"CustomActionData");
    size_t offset = 0;
    for (;;) {
        auto next = data.find(L'|', offset);
        parts.push_back(data.substr(offset, next == std::wstring::npos ? next : next - offset));
        if (next == std::wstring::npos) break;
        offset = next + 1;
    }
    if (parts.size() != 8 || (parts[7] != L"0" && parts[7] != L"1") ||
        (parts[4] != L"0" && parts[4] != L"1") || !admission::hex(maintenance::narrow(parts[1]), 64)) {
        diagnostic(install, L"Invalid MSI source verification data.");
        return false;
    }
    const auto actual = maintenance::sha256(parts[0]);
    if (actual == maintenance::narrow(parts[1])) return true;
    const auto error = actual.empty() ? GetLastError() : ERROR_FILE_INVALID;
    diagnostic(install, L"MSI source verification failed: " + parts[0] + L"; Windows error=" + std::to_wstring(error));
    return false;
}

static std::string previous_cache_hash(MSIHANDLE install, const std::vector<std::wstring>& parts) {
    if (parts[4] != L"1" || parts[2].empty() || parts[3].empty()) return {};
    const auto& path = parts[3];
    const auto slash = path.find_last_of(L'\\');
    wchar_t windows[MAX_PATH]{};
    const auto length = GetSystemWindowsDirectoryW(windows, static_cast<UINT>(std::size(windows)));
    const auto parent = slash == std::wstring::npos ? std::wstring{} : path.substr(0, slash);
    const auto leaf = slash == std::wstring::npos ? std::wstring{} : path.substr(slash + 1);
    cloud_cleanup::Handles parents;
    // The authorized worker also needs the previous MSI on this volume.
    // Keep strict ACL checks on Windows, Installer and the cached file itself.
    const auto directory = root();
    const bool same_volume_approved = parts[7] == L"1" && directory.size() >= 3 &&
        _wcsnicmp(path.c_str(), directory.c_str(), 3) == 0;
    if (!length || length >= std::size(windows) || leaf.size() <= 4 ||
        _wcsicmp(leaf.c_str() + leaf.size() - 4, L".msi") != 0 ||
        _wcsicmp(parent.c_str(), (std::wstring(windows) + L"\\Installer").c_str()) != 0 ||
        !uninstall_reboot::canonical(path) || !uninstall_reboot::pin_program_files(parent, parents, same_volume_approved)) {
        diagnostic(install, L"Registered LocalPackage is not an ordinary member of the protected Windows Installer cache.");
        return {};
    }
    // Windows Installer can keep cache handles open during the execute
    // sequence. Inspect and hash the same read-only handle under SYSTEM, as
    // the worker does when it prepares the existing authorization tuple.
    uninstall::File file(path, FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    if (file.handle == INVALID_HANDLE_VALUE) {
        diagnostic(install, L"Could not open registered LocalPackage; Windows error=" + std::to_wstring(GetLastError()));
        return {};
    }
    if (!manual_recovery::owned_file(path, file.handle)) {
        diagnostic(install, L"Registered LocalPackage failed its file identity or access-control check.");
        return {};
    }
    const auto hash = installer_hash::sha256(file.handle);
    if (hash.empty()) diagnostic(install, L"Could not hash the verified registered LocalPackage.");
    return hash;
}

static std::wstring manual_recovery_name(const std::wstring& nonce) {
    if (nonce.size() != 36 || admission::guid(maintenance::narrow(nonce)) != maintenance::narrow(nonce)) return {};
    return manual_recovery::prefix + std::wstring(L"{") + nonce + L"}";
}

// The SCM can still enumerate a stopped service after its registry key
// disappears (#130). A name alone is not evidence of ownership. Never
// replace a readable foreign image or infer damage from ACCESS_DENIED.
static constexpr wchar_t service_key[] = L"SYSTEM\\CurrentControlSet\\Services\\" ID_SERVICE;

static bool verified_service_owner(const std::wstring& previous) {
    const auto directory = root();
    if (directory.empty()) return false;
    const auto expected = L"\"" + directory + L"\\" ID_SERVICE_EXE L"\"";
    const auto product = previous.empty() ? std::wstring(L"{" ID_PRODUCT_CODE L"}") : L"{" + previous + L"}";
    return service_owner::registered(service_key, ID_REGISTRY_KEY, directory, expected,
        [&](const wchar_t* code) { return !_wcsicmp(code, product.c_str()); });
}

static int repair_broken_service(MSIHANDLE install, const std::wstring& previous, bool replace) {
    DWORD deleting = 0, size = sizeof(deleting);
    if (RegGetValueW(HKEY_LOCAL_MACHINE, service_key, L"DeleteFlag", RRF_RT_REG_DWORD,
            nullptr, &deleting, &size) == ERROR_SUCCESS && deleting) return 48;
    bool exists = false;
    DWORD defect = ERROR_SUCCESS;
    const int failure = check_service(install, exists, &defect);
    if (failure != 21 || (defect != ERROR_FILE_NOT_FOUND && defect != ERROR_PATH_NOT_FOUND &&
            defect != ERROR_INVALID_DATA)) return failure;
    manual_recovery::Service scm(OpenSCManagerW(nullptr, nullptr, SC_MANAGER_CONNECT));
    if (!scm.handle) return 9;
    {
        manual_recovery::Service service(OpenServiceW(scm.handle, ID_SERVICE,
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | (replace ? DELETE : 0)));
        if (!service.handle) return GetLastError() == ERROR_SERVICE_MARKED_FOR_DELETE ? 48 : 20;
        // Recheck on the very handle to be deleted. A readable configuration,
        // even a changed one, is never a reason to delete a service.
        DWORD needed = 0;
        std::vector<BYTE> buffer(8192); // maximum QUERY_SERVICE_CONFIG size
        if (QueryServiceConfigW(service.handle, reinterpret_cast<QUERY_SERVICE_CONFIGW*>(buffer.data()),
                static_cast<DWORD>(buffer.size()), &needed)) return 21;
        const DWORD error = GetLastError();
        if (error == ERROR_SERVICE_MARKED_FOR_DELETE) return 48;
        if (error != defect) return 21;
        SERVICE_STATUS status{};
        if (!QueryServiceStatus(service.handle, &status) ||
            status.dwServiceType != SERVICE_WIN32_OWN_PROCESS || !verified_service_owner(previous)) return 49;
        if (!service_owner::display_matches(scm.handle, ID_SERVICE, ID_SERVICE_DISPLAY)) return 49;
        // Registration alone cannot identify the running process. Leave it
        // alone: with the configuration gone, rollback cannot restart it.
        if (status.dwCurrentState == SERVICE_RUNNING) return 50;
        if (status.dwCurrentState != SERVICE_STOPPED) return 49;
        if (!replace) return 0;
        diagnostic(install, L"Removing stopped, unconfigured OinkInput immediately before InstallServices.");
        if (!DeleteService(service.handle)) {
            const DWORD code = GetLastError();
            diagnostic(install, L"DeleteService(OinkInput) error=" + std::to_wstring(code));
            if (code == ERROR_SERVICE_MARKED_FOR_DELETE) return 48;
            if (code != ERROR_FILE_NOT_FOUND) return 21;
        }
    }
    // Closing our handle can complete deletion. Another holder must release
    // its handle before the name can be reused. Never poll or edit SCM keys.
    manual_recovery::Service remaining(OpenServiceW(scm.handle, ID_SERVICE, SERVICE_QUERY_STATUS));
    if (remaining.handle) return 48;
    const DWORD code = GetLastError();
    if (code == ERROR_SERVICE_DOES_NOT_EXIST) return 0;
    return code == ERROR_SERVICE_MARKED_FOR_DELETE ? 48 : 20;
}

// Run after the admission and payload gates, only if the native service
// component is actually scheduled. Healthy services stay under MSI's own
// stop/install/rollback control. No usable old service is ever removed here.
extern "C" __declspec(dllexport) UINT __stdcall RepairServiceRegistration(MSIHANDLE install) {
    std::vector<std::wstring> parts;
    if (!checked_action_data(install, parts)) return fail(install, 24);
    const int reason = repair_broken_service(install, parts[2], true);
    return reason ? fail(install, reason, parts[5]) : ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall CheckMaintenanceLock(MSIHANDLE install) {
    diagnostic_install = install;
    std::vector<std::wstring> parts;
    if (!checked_action_data(install, parts)) return fail(install, 24);
    bool worker = false;
    if (!recovery::live_guard(install, admission::guid(maintenance::narrow(ID_PRODUCT_CODE)), maintenance::narrow(parts[1]),
        maintenance::narrow(parts[2]), previous_cache_hash(install, parts), parts[4] == L"1", worker, parts[7] == L"1"))
        return fail(install, recovery::failure_code, parts[5]);

    // Reject ambiguous ownership before Windows can send even a stop.
    if (const int reason = repair_broken_service(install, parts[2], false))
        return fail(install, reason, parts[5]);

    // A writer admitted with the exact live tuple owns its own boot recovery.
    // Windows Installer skips FindRelatedProducts for same-product maintenance,
    // so stale related registrations do not turn it into a major upgrade.
    if (worker || parts[2].empty() || parts[6].empty()) return ERROR_SUCCESS;
    // Do not register an additional auto-start SYSTEM executable beside Oink
    // under a writable parent. In-transaction MSI rollback remains enabled.
    if (parts[7] == L"1") {
        diagnostic(install, L"Loose parent accepted: skipping manual power-loss recovery service.");
        return ERROR_SUCCESS;
    }
    const auto base = manual_recovery::program_files();
    const auto name = manual_recovery_name(parts[6]);
    if (base.empty() || name.empty()) return fail(install, 46, parts[5]);
    if (parts[4] == L"1" && !manual_recovery::own_recovery_directory(base, parts[0]).empty())
        return ERROR_SUCCESS; // The boot service already owns this replay.
    HMODULE module = nullptr;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        reinterpret_cast<LPCWSTR>(&CheckMaintenanceLock), &module)) return fail(install, 46, parts[5]);
    const auto result = manual_recovery::stage(module, base, name, parts[0], maintenance::narrow(parts[1]),
        maintenance::narrow(parts[2]));
    diagnostic(install, L"Manual MSI recovery stage; service=" + name + L"; Windows error=" + std::to_wstring(result));
    return result == ERROR_SUCCESS ? ERROR_SUCCESS : fail(install, 46, parts[5]);
}

extern "C" __declspec(dllexport) UINT __stdcall RetireManualRecovery(MSIHANDLE install) {
    const auto name = manual_recovery_name(property(install, L"CustomActionData"));
    const auto base = manual_recovery::program_files();
    if (!name.empty() && !base.empty()) {
        const auto result = manual_recovery::retire(name, base + L"\\" + name, false);
        diagnostic(install, L"Manual MSI recovery retirement; Windows error=" + std::to_wstring(result));
    }
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall BindRemovalRecovery(MSIHANDLE install) {
    const auto base = manual_recovery::program_files();
    const auto original = property(install, L"OriginalDatabase");
    // Only a known SYSTEM runner can replay from the protected staging tree.
    // Its original record remains armed across any re-entrant /x.
    if (system_caller() && !manual_recovery::own_recovery_directory(base, original).empty())
        return ERROR_SUCCESS;

    // Installer can execute ProductUnregister before the first deferred
    // custom action. Bind the active package and its machine cache now.
    constexpr wchar_t product[] = L"{" ID_PRODUCT_CODE L"}";
    wchar_t cached[32768]{}, package[39]{};
    DWORD package_size = static_cast<DWORD>(std::size(package));
    DWORD cache_size = static_cast<DWORD>(std::size(cached));
    const auto package_status = MsiGetProductInfoExW(product, nullptr, MSIINSTALLCONTEXT_MACHINE,
        INSTALLPROPERTY_PACKAGECODE, package, &package_size);
    const auto cache_status = MsiGetProductInfoExW(product, nullptr, MSIINSTALLCONTEXT_MACHINE,
        INSTALLPROPERTY_LOCALPACKAGE, cached, &cache_size);
    const std::wstring source(cached);
    recovery_msi::Handle active{MsiGetActiveDatabase(install)};
    if (package_status != ERROR_SUCCESS || cache_status != ERROR_SUCCESS ||
        !active.value || database_product(active.value) != admission::guid(maintenance::narrow(ID_PRODUCT_CODE)) ||
        !oink_installer_rollback::guid(maintenance::narrow(package)) ||
        _wcsicmp(property(install, L"PackageCode").c_str(), package) != 0 ||
        source.empty() || source.find(L'|') != std::wstring::npos) {
        diagnostic(install, L"Uninstall recovery could not bind the installed package; PackageCode=" +
            std::to_wstring(package_status) + L"; LocalPackage=" + std::to_wstring(cache_status));
        return ERROR_SUCCESS;
    }
    const auto hash = [&] {
        cloud_cleanup::Handles parents;
        const auto parent = source.find_last_of(L'\\');
        if (parent == std::wstring::npos ||
            !uninstall_reboot::pin_program_files(source.substr(0, parent), parents)) return std::string{};
        uninstall::File file(source, GENERIC_READ | READ_CONTROL, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
        return manual_recovery::owned_file(source, file.handle) ? installer_hash::sha256(file.handle) : std::string{};
    }();
    if (!admission::hex(hash, 64)) {
        diagnostic(install, L"Uninstall recovery could not read the protected installed package.");
        return ERROR_SUCCESS;
    }
    GUID id{};
    wchar_t name[39]{};
    if (base.empty() || FAILED(CoCreateGuid(&id)) ||
        !StringFromGUID2(id, name, static_cast<int>(std::size(name)))) {
        diagnostic(install, L"Uninstall recovery could not name a protected capsule.");
        return ERROR_SUCCESS;
    }
    const auto nonce = maintenance::wide(admission::guid(maintenance::narrow(name)));
    const auto data = nonce + L"|" + source + L"|" + maintenance::wide(hash);
    MsiSetPropertyW(install, L"ForgetRemovalRecovery", nonce.c_str());
    MsiSetPropertyW(install, L"PrepareRemovalRecovery", data.c_str());
    MsiSetPropertyW(install, L"FinishRemovalRecovery", nonce.c_str());
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall PrepareRemovalRecovery(MSIHANDLE install) {
    const auto data = property(install, L"CustomActionData");
    const auto first = data.find(L'|');
    const auto last = data.rfind(L'|');
    if (first != 36 || first == last) return ERROR_SUCCESS;
    const auto name = manual_recovery_name(data.substr(0, first));
    const auto hash = maintenance::narrow(data.substr(last + 1));
    const auto base = manual_recovery::program_files();
    HMODULE module = nullptr;
    if (name.empty() || base.empty() || !admission::hex(hash, 64) ||
        !GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<LPCWSTR>(&PrepareRemovalRecovery), &module)) return ERROR_SUCCESS;
    // Recheck the protected path and bound bytes. On Win10, reopening a
    // database in this deferred action failed even after a valid copy. The
    // boot runner independently reads the staged package outside Installer.
    const auto result = manual_recovery::stage(module, base, name, data.substr(first + 1, last - first - 1), hash,
        std::string(manual_recovery::removal_intent));
    diagnostic(install, L"Uninstall recovery stage; service=" + name + L"; Windows error=" + std::to_wstring(result));
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall FinishRemovalRecovery(MSIHANDLE install) {
    const auto name = manual_recovery_name(property(install, L"FinishRemovalRecovery"));
    const auto base = manual_recovery::program_files();
    if (name.empty() || base.empty()) return ERROR_SUCCESS;
    const auto path = base + L"\\" + name;
    // InstallFinalize has returned. If the client lacks SCM delete rights,
    // notify the same SYSTEM service so it can perform only terminal readback.
    constexpr wchar_t product[] = L"{" ID_PRODUCT_CODE L"}";
    if (manual_recovery::read_suspension(product) != manual_recovery::Suspension::none)
        return ERROR_SUCCESS;
    const auto result = manual_recovery::retire(name, path, false);
    if (result != ERROR_SUCCESS)
        diagnostic(install, L"Uninstall recovery retirement notification; Windows error=" +
            std::to_wstring(manual_recovery::wake_retirement(name, path)));
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall RestoreUpdateState(MSIHANDLE install) {
    const bool rollback = MsiGetMode(install, MSIRUNMODE_ROLLBACK) != FALSE;
    const auto data = property(install, L"CustomActionData");
    diagnostic_install = install;
    if (data.size() != 38 || data[36] != L'|' || (data[37] != L'0' && data[37] != L'1'))
        diagnostic(install, L"Invalid update restore data; path=" + maintenance::directory() +
            L"; Windows error=" + std::to_wstring(ERROR_INVALID_DATA));
    else if (!recovery::restore_update(install, data.substr(0, 36), rollback, data[37] == L'1'))
        diagnostic(install, rollback ? L"Interrupted update restore failed; archive retained." :
            L"Could not retire archived update recovery tasks.");
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall CheckProtectedState(MSIHANDLE install) {
    const auto directory = root();
    if (directory.empty()) return fail(install, 3);
    diagnostic_install = install;
    std::vector<std::wstring> parts;
    if (!checked_action_data(install, parts)) return fail(install, 24);
    if (!recovery::prepare(install, false, parts[6], parts[7] == L"1")) return fail(install, recovery::failure_code, parts[5]);
    if (!protected_path(directory)) return fail(install, 4, parts[5]);
    if (!protected_path(maintenance::directory())) return fail(install, 5, parts[5]);
    if (!cleanup::absent(directory)) {
        const int admission_failure = maintenance::admit(admission::guid(maintenance::narrow(ID_PRODUCT_CODE)),
            maintenance::narrow(parts[1]), maintenance::narrow(parts[2]), previous_cache_hash(install, parts), parts[4] == L"1");
        if (admission_failure) return fail(install, admission_failure, parts[5]);
    }
    return ERROR_SUCCESS;
}

// Post-removal cleanup is best effort. Commit custom actions can still trigger
// rollback; never emit INSTALLMESSAGE_ERROR or return failure after removal.
static void cleanup_log(MSIHANDLE install, const std::wstring& path, const wchar_t* operation, DWORD error) {
    MSIHANDLE record = MsiCreateRecord(3);
    if (!record) return;
    MsiRecordSetStringW(record, 0, L"Oink cleanup retained [1]; operation=[2]; error=[3]. Product removal will complete.");
    MsiRecordSetStringW(record, 1, path.c_str());
    MsiRecordSetStringW(record, 2, operation);
    const auto code = std::to_wstring(error);
    MsiRecordSetStringW(record, 3, code.c_str());
    MsiProcessMessage(install, INSTALLMESSAGE_INFO, record);
    MsiCloseHandle(record);
}

static auto reporter(MSIHANDLE install) {
    return [install](const std::wstring& path, const wchar_t* operation, DWORD error) {
        cleanup_log(install, path, operation, error);
    };
}

class UninstallReboot {
    MSIHANDLE install;
    std::vector<uninstall_reboot::Entry> entries;

    DWORD stage() const {
        HMODULE module = nullptr;
        if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<LPCWSTR>(&uninstall_reboot::resource_id), &module)) return GetLastError();
        const auto product = root();
        if (product.empty()) return ERROR_PATH_NOT_FOUND;
        recovery::Parents parents;
        if (!recovery::pin_ancestors(install, parents)) return ERROR_ACCESS_DENIED;
        const auto base = product.substr(0, product.find_last_of(L'\\'));
        std::wstring name;
        const auto status = uninstall_reboot::stage(module, base, entries, name, reporter(install));
        if (status == ERROR_SUCCESS) diagnostic(install, L"Registered Oink reboot cleanup: " + name);
        return status;
    }

public:
    explicit UninstallReboot(MSIHANDLE session) : install(session) {}

    cloud_cleanup::Defer defer() {
        return [this](const std::wstring& path, HANDLE handle, bool directory, bool cloud) {
            uninstall_reboot::Entry entry{path, {}, directory, cloud};
            const DWORD identified = uninstall_reboot::canonical(path) ?
                uninstall_reboot::identify(handle, path, directory, entry.identity, cloud) : ERROR_INVALID_NAME;
            if (identified != ERROR_SUCCESS) {
                cleanup_log(install, path, L"capture held object identity", identified);
                return false;
            }
            entries.push_back(std::move(entry));
            return true;
        };
    }

    bool below(const std::wstring& directory) const {
        return std::any_of(entries.begin(), entries.end(), [&](const auto& entry) {
            return entry.path.size() > directory.size() && entry.path[directory.size()] == L'\\' &&
                _wcsnicmp(entry.path.c_str(), directory.c_str(), directory.size()) == 0;
        });
    }

    void publish() const {
        if (entries.empty()) return;
        const DWORD status = stage();
        if (status != ERROR_SUCCESS) {
            // A missing reboot job is an incomplete file cleanup, not a
            // reason to undo the product uninstall.
            for (const auto& entry : entries)
                cleanup_log(install, entry.path, L"register identity-bound reboot cleanup", status);
            return;
        }
        const auto marked = microphone_restart::mark(HKEY_LOCAL_MACHINE, microphone_restart::uninstall_signal_key);
        if (marked != ERROR_SUCCESS) cleanup_log(install, L"Oink reboot cleanup", L"mark reboot requirement", marked);
        for (const auto& entry : entries)
            diagnostic(install, L"Queued Oink object by file identity for reboot removal: " + entry.path);
    }
};

static void cleanup_common(MSIHANDLE install, const std::wstring& name) {
    PWSTR common = nullptr;
    const auto result = SHGetKnownFolderPath(FOLDERID_ProgramData, 0, nullptr, &common);
    if (FAILED(result)) { cleanup_log(install, name, L"locate ProgramData", static_cast<DWORD>(result)); return; }
    const auto directory = std::wstring(common) + L"\\" + name;
    CoTaskMemFree(common);
    user_cleanup::Privileges privileges;
    if (!privileges.active()) cleanup_log(install, directory, L"enable backup/restore privileges", privileges.error());
    UninstallReboot restart(install);
    user_cleanup::tree(directory, reporter(install), restart.defer());
    restart.publish();
}

extern "C" __declspec(dllexport) UINT __stdcall UnregisterCredentialProvider(MSIHANDLE install) {
    // Each operation is independent. A damaged vault cannot leave a provider
    // pointing at the removed DLL, and a missing key cannot prevent vault removal.
    const auto report = reporter(install);
    user_registration::remove_at(HKEY_LOCAL_MACHINE,
        std::wstring(L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Authentication\\Credential Providers\\") + ProviderId, report);
    user_registration::remove_at(HKEY_LOCAL_MACHINE,
        std::wstring(L"SOFTWARE\\Classes\\CLSID\\") + ProviderId, report);
    cleanup_common(install, L"OinkAutoUnlock");
    return ERROR_SUCCESS;
}

static void clean_update_storage(MSIHANDLE install, const std::wstring& storage, UninstallReboot& restart) {
    const auto report = reporter(install);
    user_cleanup::Privileges privileges;
    if (!privileges.active()) { report(storage, L"enable backup/restore privileges", privileges.error()); return; }
    cloud_cleanup::Handles pins;
    if (!uninstall::parents(storage, pins, report)) return;
    uninstall::File directory(storage, DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES);
    if (directory.handle == INVALID_HANDLE_VALUE) {
        const DWORD error = GetLastError();
        if (!cloud_cleanup::missing(error)) report(storage, L"open maintenance directory", error);
        return;
    }
    if (!uninstall::safe(storage, directory.handle, true, report)) return;
    const auto path = storage + L"\\" ID_MAINTENANCE_LOCK;
    HANDLE lock = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE | DELETE, 0, nullptr,
        OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (lock == INVALID_HANDLE_VALUE) {
        const DWORD error = GetLastError();
        if (!cloud_cleanup::missing(error)) { report(path, L"acquire exclusive maintenance lock for deletion", error); return; }
    }
    bool pending_child = false;
    bool ok = cloud_cleanup::children(storage, directory.handle, report, ID_MAINTENANCE_LOCK, restart.defer(), &pending_child);
    if (lock != INVALID_HANDLE_VALUE) {
        FILE_DISPOSITION_INFO disposition{TRUE};
        if (!uninstall::safe(path, lock, false, report)) ok = false;
        else if (!SetFileInformationByHandle(lock, FileDispositionInfo, &disposition, sizeof(disposition)))
            ok = cloud_cleanup::failed(report, path, L"dispose of maintenance lock", GetLastError());
        CloseHandle(lock);
    }
    bool deferred = false;
    if (ok) cloud_cleanup::finish(storage, directory.handle, true, false, true, pending_child, report, restart.defer(), deferred);
}

static bool retire_mapped_payload(MSIHANDLE install, const std::wstring& directory, const std::wstring& original,
                                  HANDLE mapped, bool report_restart) {
    // The Win10 22H2 native PE probe can rename a mapped image by its
    // DELETE handle when unlink fails. Leave the consumer running.
    // Queue the same file object under a protected once-only path so a
    // reinstall before reboot cannot recreate anything at the queued path.
    recovery::Parents parents;
    if (!recovery::pin_ancestors(install, parents)) return false;
    GUID id{};
    wchar_t guid[39];
    if (FAILED(CoCreateGuid(&id)) || !StringFromGUID2(id, guid, static_cast<int>(std::size(guid)))) return false;
    const auto retirement = directory + L".uninstall-" + guid;
    if (!maintenance::ensure_directory(retirement, L"O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")) {
        cleanup_log(install, retirement, L"create protected retirement directory", GetLastError());
        return false;
    }
    const auto target = retirement + L"\\payload";
    {
        recovery::Boundary pin;
        // The ACL excludes untrusted writers. Keep write sharing so the
        // kernel can open the directory when resolving the rename target.
        if (pin.pin(retirement) && protected_handle(pin.handle) && uninstall::rename(mapped, target)) {
            uninstall::File renamed(target, FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
            DWORD error = ERROR_SUCCESS;
            if (renamed.handle == INVALID_HANDLE_VALUE) error = GetLastError();
            else if (!uninstall::safe(target, renamed.handle, false, reporter(install)) ||
                     !uninstall::same_file(mapped, renamed.handle)) error = ERROR_FILE_INVALID;
            else if (!MoveFileExW(target.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT)) error = GetLastError();
            if (error == ERROR_SUCCESS) {
                if (!MoveFileExW(retirement.c_str(), nullptr, MOVEFILE_DELAY_UNTIL_REBOOT))
                    cleanup_log(install, retirement, L"queue empty retirement directory for reboot", GetLastError());
                if (report_restart) {
                    const LONG marked = microphone_restart::mark(HKEY_LOCAL_MACHINE, microphone_restart::uninstall_signal_key);
                    if (marked != ERROR_SUCCESS) cleanup_log(install, target, L"mark uninstall reboot requirement", marked);
                }
                diagnostic(install, L"Queued Oink payload for reboot removal: " + original + L" -> " + target);
                return true;
            }
            cleanup_log(install, target, L"verify or queue retired image", error);
            if (!uninstall::rename(mapped, original))
                cleanup_log(install, target, L"restore original name after queue failure", GetLastError());
        } else cleanup_log(install, original, L"rename mapped image for reboot removal", GetLastError());
    }
    RemoveDirectoryW(retirement.c_str());
    return false;
}

extern "C" __declspec(dllexport) UINT __stdcall CleanupInstalledFiles(MSIHANDLE install) {
    const auto directory = root();
    if (directory.empty()) { cleanup_log(install, ID_INSTALL_DIR, L"ProgramFiles", ERROR_PATH_NOT_FOUND); return ERROR_SUCCESS; }
    const bool report_restart = property(install, L"CustomActionData") != L"1";
    UninstallReboot restart(install);
    const auto report = reporter(install);
    const auto defer_held = report_restart ? restart.defer() : cloud_cleanup::Defer{};
    user_cleanup::Privileges privileges;
    if (!privileges.active()) report(directory, L"enable backup/restore privileges", privileges.error());
    std::set<std::wstring, std::greater<>> folders;
    for (const auto name : installed_files) {
        auto path = directory + L"\\" + name;
        uninstall::erase(path, false, report, [&](const auto& original, HANDLE file) {
            return retire_mapped_payload(install, directory, original, file, report_restart);
        }, defer_held);
        for (auto slash = path.find_last_of(L'\\'); slash > directory.size(); slash = path.find_last_of(L'\\')) {
            path.resize(slash);
            folders.insert(path);
        }
    }
    for (const auto& path : folders)
        uninstall::erase(path, true, report, {}, defer_held, restart.below(path));
    if (restart.below(directory))
        uninstall::erase(directory, true, report, {}, defer_held, true);
    restart.publish();
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall CleanupMaintenance(MSIHANDLE install) {
    const auto directory = root();
    if (directory.empty()) { cleanup_log(install, ID_INSTALL_DIR, L"ProgramFiles", ERROR_PATH_NOT_FOUND); return ERROR_SUCCESS; }
    const auto storage = directory + L"\\" ID_MAINTENANCE;
    UninstallReboot restart(install);
    clean_update_storage(install, storage, restart);
    uninstall::erase(directory, true, reporter(install), {}, restart.defer(), restart.below(directory));
    // Native RemoveRegistryValues leaves our registration for this SYSTEM
    // commit tail. Files and persistent user data are processed before the
    // HKLM identity disappears, including when a reboot owns their removal.
    user_registration::remove_at(HKEY_LOCAL_MACHINE, L"SOFTWARE\\" ID_DATA_DIRECTORY, reporter(install));
    restart.publish();
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall RemoveLoginEntry(MSIHANDLE install) {
    const auto directory = root();
    const auto expected = directory.empty() ? std::wstring() : L"\"" + directory + L"\\" ID_UI L"\" --autostart";
    user_cleanup::Privileges privileges;
    if (!privileges.active()) {
        cleanup_log(install, L"HKEY_USERS", L"backup/restore privileges", privileges.error());
    }
    cleanup_profiles::visit([&](const cleanup_ownership::ProfileKey& profile, const std::wstring& home) {
        const auto report = [install, &profile](const std::wstring& path, const wchar_t* operation, DWORD error) {
            cleanup_log(install, profile.key + L": " + path, operation, error);
        };
        user_registration::hive(profile.key, !profile.offline, home + L"\\NTUSER.DAT", [&](HKEY key) {
            user_registration::login(key, expected, report);
            user_registration::classes(key, L"Software\\Classes\\", report);
        }, report);
        user_registration::hive(profile.key + L"_Classes", !profile.offline, home + L"\\AppData\\Local\\Microsoft\\Windows\\UsrClass.dat",
            [&](HKEY key) { user_registration::classes(key, L"", report); }, report);
        return true;
    }, reporter(install));
    return ERROR_SUCCESS;
}

// Deferred, as SYSTEM, only when launch at login was chosen on the welcome page.
// CustomActionData is the installing user's SID. Same marker and descriptor as
// OinkInput's own writer (crates/oink-winsvc/src/platform/prelogin.rs): Enabled
// and Owner under HKLM\SOFTWARE\Oink\Prelogin, readable by users, writable by
// SYSTEM and Administrators only. The owner's backend exports its snapshot later.
extern "C" __declspec(dllexport) UINT __stdcall EnablePrelogin(MSIHANDLE install) {
    const auto owner = property(install, L"CustomActionData");
    PSID sid = nullptr;
    if (owner.empty() || !ConvertStringSidToSidW(owner.c_str(), &sid)) {
        cleanup_log(install, L"HKLM\\SOFTWARE\\Oink\\Prelogin", L"owner SID", GetLastError());
        return ERROR_SUCCESS;
    }
    LocalFree(sid);
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(
            L"O:SYG:SYD:P(A;CI;KA;;;SY)(A;CI;KA;;;BA)(A;CI;KR;;;BU)", SDDL_REVISION_1, &descriptor, nullptr)) {
        cleanup_log(install, L"HKLM\\SOFTWARE\\Oink\\Prelogin", L"descriptor", GetLastError());
        return ERROR_SUCCESS;
    }
    SECURITY_ATTRIBUTES attributes{sizeof(attributes), descriptor, FALSE};
    HKEY key = nullptr;
    LONG result = RegCreateKeyExW(HKEY_LOCAL_MACHINE, L"SOFTWARE\\Oink\\Prelogin", 0, nullptr, 0,
        KEY_SET_VALUE | KEY_WOW64_64KEY, &attributes, &key, nullptr);
    LocalFree(descriptor);
    if (result == ERROR_SUCCESS) {
        const DWORD enabled = 1;
        result = RegSetValueExW(key, L"Enabled", 0, REG_DWORD, reinterpret_cast<const BYTE*>(&enabled), sizeof(enabled));
        if (result == ERROR_SUCCESS)
            result = RegSetValueExW(key, L"Owner", 0, REG_SZ, reinterpret_cast<const BYTE*>(owner.c_str()),
                static_cast<DWORD>((owner.size() + 1) * sizeof(wchar_t)));
        RegCloseKey(key);
    }
    if (result != ERROR_SUCCESS) cleanup_log(install, L"HKLM\\SOFTWARE\\Oink\\Prelogin", L"marker", static_cast<DWORD>(result));
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall CleanupUserData(MSIHANDLE install) {
    const auto report = reporter(install);
    UninstallReboot restart(install);
    user_cleanup::profiles(ID_DATA_DIRECTORY, report, restart.defer());
    restart.publish();
    return ERROR_SUCCESS;
}

// The archive retained by explicit installation survives MSI file removal. The
// embedded script rechecks ownership, exact device identity, hash and trust.
#include "microphone-cleanup.h"
#include "EmbeddedPowerShell.h"
extern "C" __declspec(dllexport) UINT __stdcall CleanupFirewall(MSIHANDLE install) {
    wchar_t system[MAX_PATH]{};
    if (!GetSystemDirectoryW(system, MAX_PATH)) {
        cleanup_log(install, L"Oink firewall rules", L"locate system directory", GetLastError());
        return ERROR_SUCCESS;
    }
    // The WiX firewall CA identifies rules by display name. Multiple rules
    // can have that name. Select by product group, name and absolute program,
    // then remove each matched rule object from the local persistent store.
    constexpr auto script = R"ps(
$ErrorActionPreference = 'Stop'
Import-Module "$PSHOME\Modules\NetSecurity\NetSecurity.psd1"
$names = @('Oink - Discovery and QUIC (UDP)', 'Oink - Bulk transfer (TCP)')
$expected = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Oink\oink.exe'
$failed = $false
try { $rules = @(Get-NetFirewallRule -PolicyStore PersistentStore) }
catch { exit 2 }
foreach ($rule in $rules) {
    if ($rule.Group -ne 'Oink' -or $rule.DisplayName -notin $names) { continue }
    try {
        $application = $rule | Get-NetFirewallApplicationFilter
        if ([Environment]::ExpandEnvironmentVariables($application.Program) -ne $expected) { continue }
        $rule | Remove-NetFirewallRule
    } catch { $failed = $true }
}
if ($failed) { exit 3 }
exit 0
)ps";
    const auto power_shell = std::wstring(system) + L"\\WindowsPowerShell\\v1.0\\powershell.exe";
    const DWORD result = embedded_powershell::run(power_shell, script, system);
    if (result) cleanup_log(install, L"Oink firewall rules", result == 2 ? L"enumerate persistent rules" :
        result == 3 ? L"delete or inspect a matching rule" : L"run firewall cleanup", result);
    return ERROR_SUCCESS;
}

extern "C" __declspec(dllexport) UINT __stdcall CleanupMicrophone(MSIHANDLE install) {
    wchar_t system[MAX_PATH]{};
    if (!GetSystemDirectoryW(system, MAX_PATH)) {
        cleanup_log(install, L"VB-CABLE", L"locate system directory", GetLastError());
        cleanup_common(install, L"OinkMicrophoneProgress");
        return ERROR_SUCCESS;
    }
    std::wstring executable = std::wstring(system) + L"\\WindowsPowerShell\\v1.0\\powershell.exe";
    DWORD code = embedded_powershell::run(executable, MICROPHONE_CLEANUP, system);
    if (code) cleanup_log(install, L"VB-CABLE", L"managed microphone cleanup", code);
    else cleanup_common(install, L"OinkMicrophone");
    cleanup_common(install, L"OinkMicrophoneProgress");
    // Also covers a restart still owed by an earlier in-app operation.
    bool owed = false;
    const LONG carried = microphone_restart::carry(HKEY_LOCAL_MACHINE, microphone_restart::marker_key,
                                                   microphone_restart::uninstall_signal_key, owed);
    if (carried != ERROR_SUCCESS) cleanup_log(install, microphone_restart::uninstall_signal_key, L"restart hand-off", carried);
    return ERROR_SUCCESS;
}

// Commit actions cannot call MsiSetMode, so this immediate action after
// InstallFinalize reads the restart owed by uninstall cleanup and asks
// Windows Installer for its own end-of-uninstall restart prompt. The package
// keeps REBOOT=ReallySuppress; only this interactive run clears it, so silent
// runs never restart or prompt. A successful MsiSetMode sets the session flag
// directly. The action's ignored return value keeps notification failures
// from failing the completed uninstall.
extern "C" __declspec(dllexport) UINT __stdcall CheckMicrophoneRestart(MSIHANDLE install) {
    const auto ui = property(install, L"UILevel");
    const auto reboot_prompt = property(install, L"REBOOTPROMPT");
    bool marker = false;
    const LONG read = microphone_restart::take(HKEY_LOCAL_MACHINE, microphone_restart::uninstall_signal_key, marker);
    const bool ask = microphone_restart::prompt(ui, reboot_prompt, marker);
    UINT result = ERROR_SUCCESS;
    if (ask) result = MsiSetPropertyW(install, L"REBOOT", L"");
    // Also report the restart status to silent callers, retaining
    // ReallySuppress so Windows never restarts or prompts them.
    if (marker && result == ERROR_SUCCESS) result = MsiSetMode(install, MSIRUNMODE_REBOOTATEND, TRUE);
    info(install, L"CheckMicrophoneRestart: owed=" + std::to_wstring(marker) + L", read=" + std::to_wstring(read) +
        L", UILevel=" + ui + L", REBOOTPROMPT=" + reboot_prompt + L", prompt=" + std::to_wstring(ask) +
        L", result=" + std::to_wstring(result) + L".");
    return ERROR_SUCCESS;
}
