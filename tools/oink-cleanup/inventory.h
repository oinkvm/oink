#pragma once

namespace own {
inline constexpr wchar_t product[] = L"Oink";
inline constexpr wchar_t serviceDisplay[] = L"Oink Input Service";
inline constexpr wchar_t service[] = L"OinkInput";
inline constexpr wchar_t upgrade[] = L"{4D39E4BE-6792-4CD6-B344-A5E95A270EA6}";
inline constexpr wchar_t machine[] = L"SOFTWARE\\Oink";
inline constexpr wchar_t provider[] = L"{361D74A8-F854-44FD-96B4-CAD7BFB51E09}";
inline constexpr wchar_t paste[] = L"{87D83265-289B-446D-A5F9-E4B9DA83A875}";
inline constexpr wchar_t pasteVerb[] = L"OinkPasteAsFile";
inline constexpr wchar_t taskPrefix[] = L"OinkUpdate-";
inline constexpr wchar_t firewallUdp[] = L"Oink - Discovery and QUIC (UDP)";
inline constexpr wchar_t firewallTcp[] = L"Oink - Bulk transfer (TCP)";
inline constexpr wchar_t shortcut[] = L"Oink.lnk";
inline constexpr wchar_t advertisedFeature[] = L"Product";
inline constexpr wchar_t advertisedComponent[] = L"{E812A91B-4D07-5191-B947-9433D550C11E}";
inline constexpr wchar_t maintenance[] = L"maintenance";
inline constexpr wchar_t rebootMarker[] = L"SOFTWARE\\OinkUninstallRestartRequired";
inline constexpr wchar_t micArchive[] = L"b950e39f01af1d04ea623c8f6d8eb9b6ea5c477c637295fabf20631c85116bfb";
inline constexpr wchar_t micStage[] = L"OinkMicrophone";
inline constexpr wchar_t micProgress[] = L"OinkMicrophoneProgress";
inline constexpr wchar_t vault[] = L"OinkAutoUnlock";
inline constexpr wchar_t setupHivePrefix[] = L"Oink-Uninstall-";
inline constexpr wchar_t setupRetirementSuffix[] = L".uninstall-";
inline constexpr wchar_t setupRetiredFile[] = L"payload";
inline constexpr const wchar_t* images[] = {
    L"oink.exe", L"oink-agent.exe", L"oink-service.exe", L"oink-crash-collector.exe", L"oink-update-worker.exe",
};
inline constexpr const wchar_t* cloud[] = {L"Cache\\CloudFiles", L"Cache\\CloudLinkedFiles"};
inline constexpr const wchar_t* preserve[] = {
    L"device.key", L"identity-rebuilt.notice", L"group-state.json", L"settings.json", L"addresses.json", L"detached-screens.json",
    L"layout-profiles", L"layout-profile-joins", L"windows-disabled-displays.json", L"layout-visibility-seeded",
    L"pairing-blocks.cbor", L"pairing-recovery.cbor", L"source-file-links", L"updates.json",
};
}
