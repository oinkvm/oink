#pragma once
#include <cstdint>
#include <string_view>

namespace oink_installer_rollback {
struct Record {
    std::string_view bytes;

    std::uint32_t take(std::size_t width) {
        std::uint32_t value = 0;
        for (std::size_t i = 0; i < width; ++i)
            value |= static_cast<std::uint32_t>(static_cast<unsigned char>(bytes[i])) << (8 * i);
        bytes.remove_prefix(width);
        return value;
    }

    bool number(std::uint32_t& value) {
        if (bytes.size() < 6 || take(2) != 0x4000) return false;
        value = take(4);
        return true;
    }

    bool text(std::string_view& field, bool optional = false) {
        if (bytes.size() < 2) return false;
        const auto length = take(2);
        if (optional && length == 0x8000) {
            field = {};
            return true;
        }
        if (!length || length >= 0x4000 || length > bytes.size()) return false;
        field = bytes.substr(0, length);
        bytes.remove_prefix(length);
        return true;
    }

    bool null() { return bytes.size() >= 2 && take(2) == 0x8000; }
};

inline bool guid(std::string_view value) {
    if (value.size() != 38 || value.front() != '{' || value.back() != '}') return false;
    for (std::size_t i = 1; i < value.size() - 1; ++i) {
        if (i == 9 || i == 14 || i == 19 || i == 24) {
            if (value[i] != '-') return false;
        } else if (std::string_view("0123456789abcdefABCDEF").find(value[i]) == std::string_view::npos) return false;
    }
    return true;
}

struct ProductInfo {
    std::string_view code;
    std::uint32_t build = 0;
    std::string_view package_code;
};

inline ProductInfo productInfo(std::string_view prefix) {
    // These are private MSI 5.0 records observed in actual Rollback Scripts
    // on Windows 10. The Installer's verbose log identifies the typed fields
    // as Header (ScriptType=2) and ProductInfo (ProductKey and Version).
    // The field boundaries identify the actual product and packed MSI version.
    Record record{prefix};
    if (record.bytes.size() < 2 || record.take(2) != 0x0902) return {};
    std::uint32_t signature = 0, version = 0, timestamp = 0, language = 0, platform = 0, type = 0;
    std::uint32_t major = 0, minor = 0, attributes = 0;
    if (!record.number(signature) || signature != 0x534F5849 || !record.number(version) || version != 500 ||
        !record.number(timestamp) || !record.number(language) || !record.number(platform) ||
        !record.number(type) || type != 2 || !record.number(major) || major != 21 ||
        !record.number(minor) || minor != 4 || !record.number(attributes) || attributes != 1) return {};
    if (record.bytes.size() < 2 || record.take(2) != 0x1004) return {};
    std::string_view code, ignored, packageCode;
    std::uint32_t value = 0, build = 0;
    if (!record.text(code) || !guid(code) || !record.text(ignored) || !record.text(ignored) ||
        !record.number(value) || !record.number(build) || !record.number(value) || !record.number(value) ||
        !record.text(ignored, true) || !record.null() || !record.text(packageCode) || !guid(packageCode) ||
        !record.null() || !record.null() || !record.number(value) || !record.number(value) ||
        !record.number(value) || !record.number(value)) return {};
    return {code, build, packageCode};
}
}
