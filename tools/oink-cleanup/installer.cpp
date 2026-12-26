#include "cleanup.h"
#include "inventory.h"
#include <array>
#include <bcrypt.h>
#include <map>
#include <msi.h>
#include <msiquery.h>

namespace {
constexpr auto upgradeKeys = L"SOFTWARE\\Classes\\Installer\\UpgradeCodes";
constexpr auto msiUsers = L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Installer\\UserData";
constexpr auto msiClasses = L"SOFTWARE\\Classes\\Installer";
constexpr auto arp = L"SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
constexpr auto systemSid = L"S-1-5-18";
constexpr auto publicCodes = {
    L"{64ED474A-E157-542F-B82F-D1EAB19E6596}", // 0.1.0
    L"{AD841739-E433-5D3F-9C97-A2D6D10B1969}", // 0.1.1
    L"{B77869C3-7321-5771-B91F-759BDD040237}", // 0.1.2
    L"{744FD268-24AD-5C9B-919F-2DAFEB0EA995}", // 0.1.3
    L"{553EB538-ED23-526B-B91E-17F16EFB9D27}", // 0.1.4
    L"{4642CA95-0CE5-5CBE-957F-95E592730678}", // 0.2.0
    L"{1208E8E5-5BCA-5394-AFD5-42D69ED07230}", // 0.2.1
    L"{A7360B47-1057-5C75-A5DD-7D66262D7C38}", // 0.2.2
    L"{BC7A385D-46FA-583E-87B7-4B799337014B}", // 0.3.0
    L"{16AFF655-28FE-5D88-9938-BDA5236AADA5}", // 0.3.1
    L"{48AB4BD2-AB1A-5842-935B-4950415B77B3}", // 0.3.2
    L"{75F9EDC4-83A1-5060-987A-98668CC32F81}", // 0.3.3
    L"{EA1830F7-8EFF-532B-9AB2-ADCE15DC67E4}", // 0.3.4
    L"{EDAF214A-E00A-5C56-8028-ECE578F2F330}", // 0.3.5
    L"{D7835888-3757-520F-AE18-461F54A17D99}", // 0.3.6
    L"{8DCCA1F5-A7D1-5DE0-958A-6B0AA237AFA4}", // 0.3.7
};
#include "msi-product-codes.inc"

Text packed(Text guid) {
    guid.erase(std::remove_if(guid.begin(), guid.end(), [](wchar_t c) {
        return c == L'{' || c == L'}' || c == L'-';
    }), guid.end());
    if (!hex(guid, 32)) return {};
    std::reverse(guid.begin(), guid.begin() + 8);
    std::reverse(guid.begin() + 8, guid.begin() + 12);
    std::reverse(guid.begin() + 12, guid.begin() + 16);
    for (size_t i = 16; i < guid.size(); i += 2) std::swap(guid[i], guid[i + 1]);
    return guid;
}

Text unpack(const Text& value) {
    const auto code = packed(value);
    if (code.empty()) return {};
    return L"{" + code.substr(0, 8) + L"-" + code.substr(8, 4) + L"-" + code.substr(12, 4) +
           L"-" + code.substr(16, 4) + L"-" + code.substr(20) + L"}";
}

void distinct(std::vector<Text>& items, const Text& item) {
    if (!item.empty() && std::none_of(items.begin(), items.end(), [&](const Text& x) { return equal(x, item); }))
        items.push_back(item);
}

Text msiProperty(MSIHANDLE database, const Text& name) {
    PMSIHANDLE view, record;
    if (MsiDatabaseOpenViewW(database, (L"SELECT `Value` FROM `Property` WHERE `Property`='"
        + name + L"'").c_str(), &view) ||
        MsiViewExecute(view, 0) || MsiViewFetch(view, &record)) return {};
    wchar_t value[256];
    DWORD size = ARRAYSIZE(value);
    return MsiRecordGetStringW(record, 1, value, &size) == ERROR_SUCCESS ? value : L"";
}

LONG cachePointer(const Text& properties, Text& package) {
    Key key;
    const auto opened = openRegistry(HKEY_LOCAL_MACHINE, properties, KEY_QUERY_VALUE, key);
    if (opened != ERROR_SUCCESS) return opened;
    wchar_t path[MAX_PATH]{};
    DWORD bytes = sizeof(path);
    const auto status = RegGetValueW(key, nullptr, L"LocalPackage", RRF_RT_REG_SZ | RRF_NOEXPAND,
        nullptr, path, &bytes);
    if (status != ERROR_SUCCESS) return status;
    if (!bytes || bytes % sizeof(wchar_t) || bytes > sizeof(path)) return ERROR_INVALID_DATA;
    const auto end = path + bytes / sizeof(wchar_t);
    const auto terminator = std::find(path, end, L'\0');
    if (terminator == end || std::any_of(terminator, end, [](wchar_t value) { return value != L'\0'; }))
        return ERROR_INVALID_DATA;
    package.assign(path, terminator);
    return ERROR_SUCCESS;
}

bool soleCacheReference(Report& report, const Text& owner, const Text& path) {
    const auto before = report.errors;
    for (const auto& sid : registryNames(report, HKEY_LOCAL_MACHINE, msiUsers)) {
        const auto products = join(join(msiUsers, sid), L"Products");
        for (const auto& product : registryNames(report, HKEY_LOCAL_MACHINE, products)) {
            const auto properties = join(join(products, product), L"InstallProperties");
            Text reference;
            const auto status = cachePointer(properties, reference);
            if (missing(status)) continue;
            if (status != ERROR_SUCCESS) {
                report.failure(properties, L"Read Installer LocalPackage", status);
                return false;
            }
            constexpr auto extendedPathPrefix = L"\\\\?\\";
            if (starts(reference, extendedPathPrefix)) reference.erase(0, 4);
            if (equal(reference, path) && !equal(properties, owner)) {
                report.failure(path, L"Shared Installer LocalPackage", ERROR_ALREADY_EXISTS);
                return false;
            }
        }
    }
    Text current;
    const auto status = cachePointer(owner, current);
    if (status != ERROR_SUCCESS || !equal(path, current)) {
        report.failure(path, L"Read back Installer LocalPackage", status ? status : ERROR_INVALID_DATA);
        return false;
    }
    return report.errors == before;
}

bool verifiedCache(Report& report, const Text& path, const Text& code, const Text& registeredProperties,
                   std::vector<File>& pins) {
    if (path.empty()) return false;
    wchar_t windows[MAX_PATH];
    const auto length = GetWindowsDirectoryW(windows, ARRAYSIZE(windows));
    if (!length || length >= ARRAYSIZE(windows)) {
        report.failure(path, L"GetWindowsDirectory", length ? ERROR_INSUFFICIENT_BUFFER : GetLastError());
        return false;
    }
    const auto prefix = join(Text(windows, length), L"Installer") + L"\\";
    if (!starts(path, prefix)) {
        report.failure(path, L"MSI cache location", ERROR_INVALID_DATA);
        return false;
    }
    const auto base = path.substr(prefix.size());
    if (base.size() <= 4 || !equal(base.substr(base.size() - 4), L".msi") ||
        !hex(base.substr(0, base.size() - 4), base.size() - 4)) {
        report.failure(path, L"MSI cache filename", ERROR_INVALID_DATA);
        return false;
    }
    // MsiOpenDatabase uses a path. Pin the plain cache file and its
    // ancestors throughout that query so its identity stays meaningful.
    if (!plainFile(report, path, pins, FILE_READ_DATA | FILE_READ_ATTRIBUTES, FILE_SHARE_READ)) return false;
    PMSIHANDLE database;
    const auto status = MsiOpenDatabaseW(path.c_str(), MSIDBOPEN_READONLY, &database);
    if (status != ERROR_SUCCESS) {
        // Windows Installer can return ERROR_OPEN_FAILED for a cache with
        // no valid MSI database. The machine registration still owns its
        // exact LocalPackage leaf unless another product also references it.
        // A readable package with a different identity never uses this route.
        if (!registeredProperties.empty() && (status == ERROR_OPEN_FAILED || status == ERROR_BAD_FORMAT ||
            status == ERROR_INSTALL_PACKAGE_INVALID))
            return soleCacheReference(report, registeredProperties, path);
        report.failure(path, L"MsiOpenDatabase", status);
        return false;
    }
    if (!equal(msiProperty(database, L"ProductCode"), code) ||
        !equal(msiProperty(database, L"UpgradeCode"), own::upgrade)) {
        report.failure(path, L"MSI cache ProductCode / UpgradeCode", ERROR_INVALID_DATA);
        return false;
    }
    return true;
}

bool productArp(const Text& code, const Text& program) {
    if (code.size() != 38 || packed(code).empty()) return false;
    const auto path = join(arp, code);
    const auto location = registryString(HKEY_LOCAL_MACHINE, path, L"InstallLocation");
    if (!(equal(location, program) || equal(location, program + L"\\")) ||
        !equal(registryString(HKEY_LOCAL_MACHINE, path, L"DisplayName"), own::product) ||
        !equal(registryString(HKEY_LOCAL_MACHINE, path, L"Publisher"), L"Oink contributors")) return false;
    Key key;
    DWORD type = 0, value = 0, bytes = sizeof(value);
    return openRegistry(HKEY_LOCAL_MACHINE, path, KEY_QUERY_VALUE, key) == ERROR_SUCCESS &&
        RegQueryValueExW(key, L"WindowsInstaller", nullptr, &type, reinterpret_cast<BYTE*>(&value), &bytes) == ERROR_SUCCESS &&
        type == REG_DWORD && value == 1;
}
}

bool publishedProductCode(const Text& code) {
    return std::any_of(publicCodes.begin(), publicCodes.end(), [&](const auto* released) { return equal(code, released); });
}

namespace {
UINT relatedOinkProducts(std::vector<Text>& codes) {
    for (DWORD index = 0;; ++index) {
        wchar_t code[39];
        const auto status = MsiEnumRelatedProductsW(own::upgrade, 0, index, code);
        if (status == ERROR_NO_MORE_ITEMS) return ERROR_SUCCESS;
        if (status != ERROR_SUCCESS) return status;
        distinct(codes, code);
    }
}
}

DWORD matchInstallerProductCode(const Text& code, DWORD build, bool& owned) {
    owned = publishedProductCode(code);
    if (owned) return ERROR_SUCCESS;

    GUID family{};
    const auto parsed = CLSIDFromString(own::upgrade, &family);
    if (FAILED(parsed)) return static_cast<DWORD>(parsed);
    // packaging/windows/build.py uses UUIDv5(UpgradeCode, decimal build).
    // The script stores the complete 8/8/16 ProductVersion as one DWORD.
    constexpr size_t namespaceSize = 16;
    std::array<UCHAR, namespaceSize + 10> name{
        static_cast<UCHAR>(family.Data1 >> 24), static_cast<UCHAR>(family.Data1 >> 16),
        static_cast<UCHAR>(family.Data1 >> 8), static_cast<UCHAR>(family.Data1),
        static_cast<UCHAR>(family.Data2 >> 8), static_cast<UCHAR>(family.Data2),
        static_cast<UCHAR>(family.Data3 >> 8), static_cast<UCHAR>(family.Data3),
    };
    std::copy_n(family.Data4, 8, name.begin() + 8);
    const auto decimal = std::to_string(build);
    std::copy(decimal.begin(), decimal.end(), name.begin() + namespaceSize);
    UCHAR digest[20]{};
    const auto hashed = BCryptHash(BCRYPT_SHA1_ALG_HANDLE, nullptr, 0, name.data(),
        static_cast<ULONG>(namespaceSize + decimal.size()), digest, sizeof(digest));
    if (hashed != 0) return static_cast<DWORD>(hashed);
    digest[6] = static_cast<UCHAR>((digest[6] & 0x0f) | 0x50);
    digest[8] = static_cast<UCHAR>((digest[8] & 0x3f) | 0x80);

    constexpr auto digits = L"0123456789ABCDEF";
    wchar_t product[] = L"{00000000-0000-0000-0000-000000000000}";
    size_t pos = 1;
    for (size_t i = 0; i < namespaceSize; ++i) {
        if (product[pos] == L'-') ++pos;
        product[pos++] = digits[digest[i] >> 4];
        product[pos++] = digits[digest[i] & 0x0f];
    }
    owned = equal(code, product);
    return ERROR_SUCCESS;
}

bool installerProducts(Report& report, const Text& program) {
    const auto before = report.errors;
    const auto family = join(upgradeKeys, packed(own::upgrade));
    const auto userdata = join(msiUsers, systemSid);
    std::vector<Text> apiCodes;
    // MsiEnumRelatedProducts is the documented family lookup. Windows Installer
    // can omit a broken product from this API; keep its family-index entries
    // and known release codes in the discovery set even after partial cleanup.
    const auto related = relatedOinkProducts(apiCodes);
    if (related != ERROR_SUCCESS) report.failure(own::upgrade, L"MsiEnumRelatedProducts", related);
    auto codes = apiCodes;
    auto familyCodes = registryNames(report, HKEY_LOCAL_MACHINE, family, true);
    for (const auto& value : familyCodes) distinct(codes, unpack(value));
    for (const auto* code : publicCodes) distinct(codes, code);
    const auto expected = registryString(HKEY_LOCAL_MACHINE, own::machine, L"ProductCode");
    if (!packed(expected).empty()) distinct(codes, expected);

    const auto components = join(userdata, L"Components");
    // The product and family keys can both be missing while Component
    // client values remain. Their names are still the exact packed codes.
    const auto compareCode = [](const Text& a, const Text& b) {
        return CompareStringOrdinal(a.c_str(), -1, b.c_str(), -1, TRUE) == CSTR_LESS_THAN;
    };
    std::map<Text, Text, decltype(compareCode)> w38Codes(compareCode);
    for (const auto* code : w38ProductCodes) w38Codes.emplace(packed(code), code);
    const auto discoverW38 = [&](const Text& id) {
        const auto match = w38Codes.find(id);
        if (match != w38Codes.end()) distinct(codes, match->second);
    };
    // Discover actual registrations for the reserved build identities
    // without probing every unused build path in Windows Installer.
    for (const auto& store : {join(userdata, L"Products"), join(msiClasses, L"Products"), join(msiClasses, L"Features")})
        for (const auto& id : registryNames(report, HKEY_LOCAL_MACHINE, store)) discoverW38(id);
    for (const auto& key : registryNames(report, HKEY_LOCAL_MACHINE, arp)) discoverW38(packed(key));
    std::map<Text, std::vector<Text>, decltype(compareCode)> clientPaths(compareCode);
    for (const auto& code : codes) clientPaths.try_emplace(packed(code));
    for (const auto& entry : w38Codes) clientPaths.try_emplace(entry.first);
    for (const auto& component : registryNames(report, HKEY_LOCAL_MACHINE, components)) {
        const auto path = join(components, component);
        for (const auto& client : registryNames(report, HKEY_LOCAL_MACHINE, path, true)) {
            const auto candidate = clientPaths.find(client);
            if (candidate != clientPaths.end()) {
                candidate->second.push_back(path);
                discoverW38(client);
            }
        }
    }

    // Keep the Oink machine receipt only when discovery or deregistration
    // still needs it for a retry. A cache entry proven unrelated is reported
    // separately and does not make the Oink registration live.
    bool registrationCleared = report.errors == before;
    for (const auto& code : codes) {
        const auto id = packed(code);
        if (id.empty()) continue;
        const auto product = join(join(userdata, L"Products"), id);
        const auto classes = join(join(msiClasses, L"Products"), id);
        const auto uninstall = join(arp, code);
        const auto properties = join(product, L"InstallProperties");
        Key key;
        LONG status = openRegistry(HKEY_LOCAL_MACHINE, product, KEY_READ, key);
        if (missing(status)) {
            Key classesKey;
            status = openRegistry(HKEY_LOCAL_MACHINE, classes, KEY_READ, classesKey);
        }
        if (missing(status)) {
            Key uninstallKey;
            status = openRegistry(HKEY_LOCAL_MACHINE, uninstall, KEY_READ, uninstallKey);
        }
        const bool hasIndex = std::any_of(familyCodes.begin(), familyCodes.end(), [&](const auto& x) { return equal(x, id); });
        // A damaged machine receipt alone cannot authorize touching an unrelated
        // product code. Accept the installer family index, known release GUIDs,
        // or a cached MSI whose own two identity properties prove ownership.
        const bool known = publishedProductCode(code) || w38Codes.find(id) != w38Codes.end();
        const auto features = join(join(msiClasses, L"Features"), id);
        const auto& clients = clientPaths.at(id);
        if (missing(status) && !hasIndex) {
            if (!known) continue;
            Key featuresKey;
            const auto featureStatus = openRegistry(HKEY_LOCAL_MACHINE, features, KEY_READ, featuresKey);
            if (missing(featureStatus) && clients.empty()) continue;
        }
        std::vector<File> cachePins;
        const bool listed = std::any_of(apiCodes.begin(), apiCodes.end(), [&](const auto& x) { return equal(x, code); });
        Text localPackage;
        const auto cacheStatus = cachePointer(properties, localPackage);
        if (cacheStatus != ERROR_SUCCESS && !missing(cacheStatus))
            report.failure(properties, L"Read Installer LocalPackage", cacheStatus);
        const bool verified = verifiedCache(report, localPackage, code,
            known || hasIndex || listed ? properties : Text{}, cachePins);
        // Product family metadata is stronger than an ARP display name.
        // Accept an orphan outside the family index only when there is
        // another exact product-code match from Oink's machine receipt.
        const bool hasArp = equal(code, expected) && productArp(code, program);
        if (!known && !hasIndex && !verified && !listed && !hasArp) {
            report.failure(code, L"MSI UpgradeCode ownership", ERROR_INVALID_DATA);
            registrationCleared = false;
            continue;
        }
        if (report.dry) {
            report.line(Message::found, L"MSI " + code);
            if (verified) report.line(Message::found, localPackage);
        }
        else {
            // Windows Installer exposes no API to deregister an installed
            // product without a usable uninstall package. These per-machine
            // indices are a product-scoped last-resort operation. Component
            // keys can be shared, so delete only this product's client values.
            // Preserve family discovery until the rest succeeds, for retries.
            const auto errors = report.errors;
            for (const auto& path : clients) registryValue(report, HKEY_LOCAL_MACHINE, path, id);
            registryKey(report, HKEY_LOCAL_MACHINE, uninstall);
            registryKey(report, HKEY_LOCAL_MACHINE, features);
            registryKey(report, HKEY_LOCAL_MACHINE, classes);
            if (report.errors == errors && verified) {
                auto removal = openVerifiedDeletion(report, localPackage, cachePins.back());
                if (removal) eraseFileHandle(report, localPackage, removal);
            }
            if (report.errors == errors) registryKey(report, HKEY_LOCAL_MACHINE, product);
            if (report.errors == errors) registryValue(report, HKEY_LOCAL_MACHINE, family, id);
            if (report.errors == errors && registryNames(report, HKEY_LOCAL_MACHINE, family, true).empty())
                registryKey(report, HKEY_LOCAL_MACHINE, family);
            registrationCleared = registrationCleared && report.errors == errors;
        }
    }
    return registrationCleared;
}
