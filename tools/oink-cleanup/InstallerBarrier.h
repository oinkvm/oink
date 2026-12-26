#pragma once
namespace installer_barrier {
enum class Execution { idle, busy, unknown };
enum class Ownership { none, oink, other, unknown };
constexpr bool can_clean(Execution execution, Ownership script) {
    return execution == Execution::idle && script == Ownership::none;
}
}
