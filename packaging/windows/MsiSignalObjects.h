#pragma once
#include <windows.h>
#include <sddl.h>

namespace msi_switch {

inline constexpr auto directory_acl = L"O:SYG:SYD:P(A;;GA;;;SY)(A;;0x00020003;;;IU)";
inline constexpr auto active_acl = L"O:SYG:SYD:P(A;;GA;;;SY)(A;;0x00120000;;;IU)";

struct Security {
    SECURITY_ATTRIBUTES attributes{sizeof(attributes), nullptr, FALSE};
    explicit Security(const wchar_t* sddl) {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &attributes.lpSecurityDescriptor, nullptr);
    }
    ~Security() { if (attributes.lpSecurityDescriptor) LocalFree(attributes.lpSecurityDescriptor); }
};

struct Boundary {
    HANDLE value;
    explicit Boundary(const wchar_t* name) : value(CreateBoundaryDescriptorW(name, 0)) {}
    bool system() {
        BYTE sid[SECURITY_MAX_SID_SIZE];
        DWORD length = sizeof(sid);
        return value && CreateWellKnownSid(WinLocalSystemSid, nullptr, sid, &length) && AddSIDToBoundaryDescriptor(&value, sid);
    }
    ~Boundary() { if (value) DeleteBoundaryDescriptor(value); }
};

struct Namespace {
    HANDLE value;
    ULONG flags;
    ~Namespace() { if (value) ClosePrivateNamespace(value, flags); }
};
}
