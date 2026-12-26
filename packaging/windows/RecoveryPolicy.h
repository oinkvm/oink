#pragma once
#include "Authorization.h"
namespace recovery {
// Public 0.3.7 (build 307005, MSI 8/8/16 encoding) runs pin_ancestors
// even during nested uninstall. Earlier releases only check Oink itself.
// The 0.3.8 candidates already skip those actions for REMOVE=ALL.
inline bool legacy_parent_check(const std::wstring& product_version) {
    return product_version == L"0.4.44861";
}

// serde rejects unknown oink_update::Error values before worker recovery.
inline bool valid_failure(const admission::Value& failure) {
    if (failure.number) return false;
    if (failure.literal) return failure.text == "null";
    for (const auto value : {"wrong_product", "wrong_architecture", "downgrade", "corrupt_package",
        "not_notarized", "not_writable", "elevation", "metadata", "signature", "expired_feed",
        "replay", "clock", "url", "limit", "policy", "os_unsupported", "busy", "transaction",
        "repair_required", "installation_registration", "uninstall_interrupted", "storage",
        "not_configured", "network", "verification_timeout", "package_unavailable", "rollback_unavailable"})
        if (failure.text == value) return true;
    return false;
}
inline bool valid_journal(const admission::Object& journal) {
    uint64_t schema = 0, old_build = 0, new_build = 0;
    for (const auto key : {"schema", "transaction", "oldBuild", "newBuild", "packageSha256", "stage", "rollbackAttempted", "failure"})
        if (!journal.count(key)) return false;
    return journal.size() == 8 && admission::unsigned_value(journal, "schema", schema) && schema == 1 &&
        admission::unsigned_value(journal, "oldBuild", old_build) && old_build &&
        admission::unsigned_value(journal, "newBuild", new_build) && new_build >= old_build &&
        admission::hex(admission::get(journal, "transaction"), 32) && admission::hex(admission::get(journal, "packageSha256"), 64) &&
        journal.at("rollbackAttempted").literal &&
        (admission::get(journal, "rollbackAttempted") == "true" || admission::get(journal, "rollbackAttempted") == "false") &&
        valid_failure(journal.at("failure"));
}
inline bool terminal_journal(const admission::Object& journal) {
    const auto stage = admission::get(journal, "stage");
    return valid_journal(journal) && (stage == "committed" || stage == "rolled_back");
}
// RepairRequired deliberately disarms its worker and asks for a manual MSI.
// Other stages can still own reboot recovery even without a running process.
inline bool replaceable_journal(const admission::Object& journal) {
    return terminal_journal(journal) ||
        (valid_journal(journal) && admission::get(journal, "stage") == "repair_required");
}
// The volatile UpdateBoot key is created once when arming recovery, then
// again only for an MSI that actually requests another restart. An idle
// journal left over from a previous boot cannot veto a manual installer.
inline bool wait_for_reboot(const admission::Object& journal, bool same_boot, bool complete) {
    if (!same_boot || !complete || !valid_journal(journal)) return false;
    const auto stage = admission::get(journal, "stage");
    const bool rollback = admission::get(journal, "rollbackAttempted") == "true";
    if (stage == "rollback_awaiting_reboot") return rollback;
    if (stage == "recovering" || stage == "health_check") return true;
    return !rollback && (stage == "prepared" || stage == "stopping" || stage == "replacing" ||
        stage == "starting" || stage == "awaiting_reboot");
}
enum class Disposition { live, discard, refuse };
constexpr Disposition disposition(bool lock_held, bool untrusted, bool uninstall, bool worker_alive, bool terminal) {
    if (lock_held) return Disposition::live;
    return untrusted || uninstall || !worker_alive || terminal ? Disposition::discard : Disposition::refuse;
}
}
