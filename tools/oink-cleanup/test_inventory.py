"""Compare cleanup's boundary with MSI authoring and runtime ownership declarations."""
import json
from pathlib import Path
import re
import unittest
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
WINDOWS = ROOT / "packaging/windows"


def tags(file):
    root = ET.parse(file).getroot()
    for node in root.iter():
        node.tag = node.tag.rsplit("}", 1)[-1]
    return root


class Ownership(unittest.TestCase):
    def test_dpi_aware_report_keeps_default_choice(self):
        ui = (HERE / 'main.cpp').read_text(encoding='utf-8')
        for expected in ('DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2', 'WM_DPICHANGED',
                         'SystemParametersInfoForDpi', 'lfMessageFont', 'GetTextMetricsW',
                         'EM_SETRECT', 'CB_SETCURSEL, 0, 0'):
            self.assertIn(expected, ui)
        self.assertNotIn('DEFAULT_GUI_FONT', ui)
        self.assertLess(ui.index('tr(Message::removeAll)'), ui.index('tr(Message::keep)'))

    def test_window_bounds_use_work_area_before_show_and_on_dpi_change(self):
        ui = (HERE / 'main.cpp').read_text(encoding='utf-8')
        self.assertIn('rcWork', ui)
        self.assertIn('MonitorFromWindow(', ui)
        self.assertIn('MonitorFromRect(', ui)
        self.assertIn('fitWindow(', ui.split('case WM_DPICHANGED:', 1)[1].split('case WM_SIZE:', 1)[0])
        self.assertIn('fitWindow(', ui.split('case WM_GETMINMAXINFO:', 1)[1].split('case phaseMessage:', 1)[0])
        self.assertIn('fitWindow(', ui.split('Window ui;', 1)[1].split('ShowWindow(window, show)', 1)[0])

    def test_service_ownership_before_any_mutation(self):
        source = (HERE / 'windows.cpp').read_text()
        body = source.split('service(Report& report, const Text& program) {')[1].split('DeleteService(input.value)')[0]
        for guard in ('SERVICE_QUERY_CONFIG', 'QueryServiceConfigW', 'service_owner::configured',
                      'service_owner::broken', 'service_owner::registered', 'SCM running image ownership'):
            self.assertLess(body.index(guard), body.index('ChangeServiceConfigW('))
        self.assertIn('MsiEnumRelatedProductsW(own::upgrade', source)
        self.assertIn('service_owner::registered', (WINDOWS / 'InstallerCA.cpp').read_text())

    def test_installer_barrier_before_any_cleanup(self):
        body = (HERE / 'windows.cpp').read_text().split('Report cleanup(')[1]
        check = body.index('if (!installerIdle(report))')
        for operation in ('cancelManualUpgradeRecovery(', 'oink_task_cleanup::remove(', 'service(report', 'cleanProfiles('):
            self.assertLess(check, body.index(operation))
        pending = (HERE / 'installer_pending.cpp').read_text()
        for marker in ('_MSIExecute', 'InProgress', 'Rollback', 'Ownership::none'):
            self.assertIn(marker, pending)
        for action in ('MsiConfigureProductEx', 'recovery_msi::invoke', 'DeleteService'):
            self.assertNotIn(action, pending)

    def setUp(self):
        self.identity = json.loads((ROOT / "packaging/identity.json").read_text(encoding="utf-8"))
        self.wxs = tags(WINDOWS / "Package.wxs")
        self.inventory = (HERE / "inventory.h").read_text(encoding="utf-8")

    def declaration(self, declaration, value):
        literal = value.replace("\\", "\\\\")
        self.assertIn(f'wchar_t {declaration}[] = L"{literal}";', self.inventory)

    def test_product_boundaries(self):
        windows = self.identity["windows"]
        self.assertEqual(self.identity["name"], windows["install_directory"])
        self.assertEqual(self.identity["name"], self.identity["data_directory"])
        self.assertEqual(self.identity["name"], windows["run_value"])
        self.declaration("product", self.identity["name"])
        self.declaration("upgrade", "{" + windows["upgrade_code"] + "}")
        self.declaration("service", windows["service_name"])
        self.declaration("serviceDisplay", windows["service_display_name"])
        self.declaration("machine", windows["registry_key"].upper().replace("OINK", "Oink"))
        self.declaration("maintenance", windows["maintenance_directory"])
        self.declaration("shortcut", self.identity["name"] + ".lnk")
        for exe in ("ui", "agent", "service", "update_worker", "crash_collector"):
            self.assertIn(f'L"{self.identity["binaries"][exe]}.exe"', self.inventory)

    def test_wix_machine_resources(self):
        self.assertEqual([i.get("Name") for i in self.wxs.iter("ServiceInstall")], ["$(var.ServiceName)"])
        self.assertTrue(all(i.get("Name") == "$(var.ServiceName)" for i in self.wxs.iter("ServiceControl")))
        rules = {i.get("Id"): (i.get("Name"), i.get("File")) for i in self.wxs.iter("FirewallException")}
        self.assertEqual(set(rules), {"BackendUdpInbound", "BackendTcpInbound"})
        for field, rule in (("firewallUdp", "BackendUdpInbound"), ("firewallTcp", "BackendTcpInbound")):
            name, file = rules[rule]
            self.assertEqual(file, "UiExe")
            self.declaration(field, name.replace("$(var.ProductName)", self.identity["name"]))
        self.assertEqual({(i.get("Id"), i.get("Directory"), i.get("Target"), i.get("Name")) for i in self.wxs.iter("Shortcut")},
            {("StartMenuEntry", "ProgramMenuFolder", None, "$(var.ProductName)"),
             ("DesktopShortcut", None, "[#UiExe]", "$(var.ProductName)")})
        self.assertEqual([shortcut.get("Id") for file in self.wxs.iter("File") if file.get("Id") == "UiExe"
                          for shortcut in file if shortcut.tag == "Shortcut"], ["StartMenuEntry"])
        self.assertTrue(all(not shortcut.get("Arguments") for shortcut in self.wxs.iter("Shortcut")))
        self.assertEqual({(i.get("Key"), i.get("Value")) for i in self.wxs.iter("ShortcutProperty")},
                         {("System.AppUserModel.ID", self.identity["macos"]["ui_id"])})
        self.assertEqual({i.get("Id") for i in self.wxs.iter("StandardDirectory")},
            {"ProgramFiles64Folder", "ProgramMenuFolder", "DesktopFolder"})
        self.assertEqual({i.get("Name") for i in self.wxs.iter("Directory")},
            {"$(var.InstallDirectory)", "$(var.MaintenanceDirectory)"})
        self.assertEqual({(i.get("Root"), i.get("Key")) for i in self.wxs.iter("RegistryValue")},
            {("HKLM", "$(var.RegistryKey)"),
             ("HKLM", r"Software\Microsoft\Windows\CurrentVersion\Uninstall\[ProductCode]")})
        # Fail closed when WiX gains a new way to put things on the machine.
        # The resolved file payload beneath INSTALLFOLDER is covered as a tree.
        # Explicit Register/Publish sequencing still writes the same product
        # registrations covered by the Windows Installer inventory.
        known = set("""
            Binary Component ComponentGroupRef ComponentRef CreateFolder Custom CustomAction DeleteServices Directory
            Feature File FirewallException Icon InstallExecuteSequence Launch MajorUpgrade MediaTemplate
            Package PermissionEx Property PublishFeatures PublishProduct RegisterProduct RegisterUser RegistrySearch
            RegistryValue RemoveFiles RemoveFolders RemoveRegistryValue RemoveRegistryValues ServiceConfig
            ServiceConfigFailureActions ServiceControl ServiceInstall SetProperty Shortcut ShortcutProperty
            StandardDirectory StartServices StopServices
            SummaryInformation UIRef Wix WixVariable WriteRegistryValues
        """.split())
        self.assertEqual({node.tag for node in self.wxs.iter()} - known, set())

    def test_custom_actions_require_inventory_review(self):
        reviewed_names = """
            BeginMsiSwitchSignal CheckInstallPath CheckMaintenanceLock CheckMicrophoneRestart CheckProtectedState
            CheckQuiescence CheckReplacedProcesses ClassifyRemoval
            CleanupFirewall CleanupInstalledFiles CleanupMaintenance CleanupMicrophone CleanupUninstallService CleanupUserData
            ConfigureServiceRecovery EnablePrelogin FinishInstall OpenCleanup PrepareUserSessions QuiesceUninstall RelaunchUserSessions
            ReleaseMsiSwitchSignal RemoveLoginEntry RestoreUninstallService UnregisterCredentialProvider
        """.split()
        reviewed = {(name, name) for name in reviewed_names}
        # This action only flushes the validated install volume before the
        # nested removal. It creates no object for the cleanup tool to own.
        reviewed.add(("FlushUpgradePayload", "FlushUpgradePayload"))
        # Repair only retires the existing OinkInput entry. The replacement
        # remains the sole ServiceInstall already covered by this inventory.
        reviewed.add(("RepairServiceRegistration", "RepairServiceRegistration"))
        # Both release paths close the same transaction-bound kernel
        # objects. Neither publishes a persistent installer resource.
        reviewed.update((name, "RestoreUpdateState") for name in ("RestoreUpdateState", "FinishUpdateState"))
        reviewed.add(("RollbackMsiSwitchSignal", "ReleaseMsiSwitchSignal"))
        # Uninstall intent lives under the existing product key. Manual
        # upgrade replay has its own protected directory and SCM registration.
        reviewed.update((name, "UninstallIntent") for name in ("ForgetUninstallIntent", "RecordUninstallIntent"))
        reviewed.update((name, "RetireManualRecovery") for name in ("ForgetManualRecovery", "FinishManualRecovery"))
        self.assertIn("cancelManualUpgradeRecovery(report, programFiles, false)", (HERE / "windows.cpp").read_text(encoding="utf-8"))
        reviewed.update((name, name) for name in ("BindRemovalRecovery", "PrepareRemovalRecovery", "FinishRemovalRecovery"))
        reviewed.add(("ForgetRemovalRecovery", "RetireManualRecovery"))
        self.assertIn("manual_recovery::disarm(name, path", (HERE / "files.cpp").read_text(encoding="utf-8"))
        self.assertIn("manual_recovery::retire(name, path", (HERE / "files.cpp").read_text(encoding="utf-8"))
        for source in (WINDOWS / "Package.wxs", WINDOWS / "Dialogs.wxs"):
            actions = {(item.get("Id"), item.get("DllEntry")) for item in tags(source).iter("CustomAction")}
            self.assertEqual(actions - reviewed, set())

    def test_identity_recovery_state_survives_keep_data(self):
        self.assertIn('L"identity-rebuilt.notice"', self.inventory)
        self.assertIn('L"snapshot.invalid"', (HERE / "windows.cpp").read_text(encoding="utf-8"))

    def test_runtime_receipts(self):
        def has(field, filename):
            value = re.search(rf'wchar_t {field}\[\] = L"([^"]+)"', self.inventory).group(1)
            self.assertIn(value.lower(), (ROOT / filename).read_text(encoding="utf-8").lower())

        has("provider", "crates/oink-credential-provider/ipc.hpp")
        has("paste", "crates/oink-agent/src/paste_file.rs")
        has("pasteVerb", "crates/oink-agent/src/paste_file.rs")
        has("taskPrefix", "crates/oink-winsvc/src/platform/update/task.rs")
        has("taskPrefix", "tools/oink-cleanup/TaskCleanup.h")

        for field in ("micArchive", "micStage", "micProgress"):
            has(field, "packaging/windows/Microphone.ps1")
        has("vault", "crates/oink-winsvc/native/unlock.cpp")
        if (WINDOWS / "UserRegistrations.h").exists():
            has("setupHivePrefix", "packaging/windows/UserRegistrations.h")
            has("setupRetirementSuffix", "packaging/windows/InstallerCA.cpp")
            has("setupRetiredFile", "packaging/windows/InstallerCA.cpp")

    def test_both_data_roots_use_the_existing_identity_bound_reboot_runner(self):
        profile = (HERE / "profiles.cpp").read_text(encoding="utf-8")
        machine = (HERE / "windows.cpp").read_text(encoding="utf-8")
        walker = (HERE / "files.cpp").read_text(encoding="utf-8")
        self.assertIn("eraseDataTree(report, root, keep)", profile)
        self.assertIn("eraseDataTree(report, productData,", machine)
        self.assertIn('eraseDataTree(report, join(productData, L"Prelogin"),', machine)
        self.assertIn("uninstall_reboot::identify(handle, path, directory, entry.identity, cloud)", walker)
        self.assertEqual(walker.count("uninstall_reboot::stage(GetModuleHandleW(nullptr)"), 1)


if __name__ == "__main__":
    unittest.main()
