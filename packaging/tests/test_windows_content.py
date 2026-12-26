import importlib.util
import copy
import json
import hashlib
import struct
from pathlib import Path
import tempfile
import unittest
import uuid
import xml.etree.ElementTree as ET
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'build-support'))
from native_image_fixtures import pe_image
from report_manifest import write_manifest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location('windows_content', ROOT / 'packaging/windows/content.py')
C = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(C)
IDENTITY = {**json.loads((ROOT / 'packaging/identity.json').read_text()), 'version': '0.1.0'}  # Historical receipt fixture.
BUILDER_SPEC = importlib.util.spec_from_file_location('windows_packager', ROOT / 'packaging/windows/build.py')
B = importlib.util.module_from_spec(BUILDER_SPEC)
BUILDER_SPEC.loader.exec_module(B)
from identity import artifact_stem, encode_build
BUILD = encode_build('0.1.0', 1)
MSI_VERSION = B.windows_product_version(BUILD)


class MsiContent(unittest.TestCase):
    def test_broken_service_repair_is_owned_stopped_and_admitted(self):
        source = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text()
        action = source.split('UINT __stdcall CheckMaintenanceLock(', 1)[1].split('UINT __stdcall RetireManualRecovery', 1)[0]
        self.assertLess(action.index('recovery::live_guard'), action.index('repair_broken_service('))
        repair = source.split('static int repair_broken_service(', 1)[1].split('extern "C"', 1)[0]
        for guard in ('SERVICE_STOPPED', 'SERVICE_WIN32_OWN_PROCESS', 'verified_service_owner(', 'QueryServiceConfigW'):
            self.assertLess(repair.index(guard), repair.index('DeleteService('))
        self.assertIn('ERROR_SERVICE_MARKED_FOR_DELETE', repair)
        self.assertIn('ERROR_SERVICE_DOES_NOT_EXIST', repair)
        self.assertNotIn('RegDelete', repair)
        self.assertIn('service_owner::registered', source.split('static bool verified_service_owner(', 1)[1].split('static int repair_broken_service(', 1)[0])
        self.assertIn('MsiGetProductInfoExW', (ROOT/'packaging/windows/ServiceOwnership.h').read_text(encoding='utf-8'))

    def test_running_broken_service_offers_restart_only_after_ownership_checks(self):
        source = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        repair = source.split('static int repair_broken_service(', 1)[1].split('extern "C"', 1)[0]
        before, running, after = repair.partition('if (status.dwCurrentState == SERVICE_RUNNING) return 50;')
        self.assertTrue(running)
        for guard in ('!QueryServiceStatus(', '!= SERVICE_WIN32_OWN_PROCESS',
                      '!verified_service_owner(previous)', '!service_owner::display_matches('):
            self.assertIn(guard, before)
            self.assertIn('return 49;', before.split(guard, 1)[1])
        self.assertNotIn('ControlService(', repair)
        self.assertNotIn('SERVICE_STOP', before)
        self.assertLess(after.index('if (status.dwCurrentState != SERVICE_STOPPED) return 49;'),
                        after.index('DeleteService('))

    def test_five_messages_preserve_numbered_log_and_offer_user_download(self):
        messages = (ROOT / 'packaging/windows/SetupErrors.h').read_text(encoding='utf-8')
        for phrase in ('无法读取安装包，请将安装包复制到本机后重试',
                       '有其它安装程序在运行，请关闭另一个安装程序或重启计算机后重试',
                       '安装失败，请重启计算机后重试。如仍出现此提示，请下载清理工具运行后重试。',
                       '“{path}”的权限过于宽松，可能导致恶意程序借助 Oink 获得管理员权限。确认安装吗？',
                       '“{path}”已被重定向到其他位置，Oink 无法安装。请先取消重定向。'):
            self.assertIn(phrase, messages)
        self.assertEqual(messages.count('{path}'), 12)
        ca = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        self.assertIn('Oink setup refusal ', ca)
        self.assertIn('setup::reason(code)', ca)
        self.assertIn('if (number == 2)', ca)
        dialogs = ET.parse(ROOT / 'packaging/windows/Dialogs.wxs')
        link = dialogs.find(".//{*}Publish[@Value='OpenCleanup']")
        self.assertEqual(link.get('Event'), 'DoAction')
        self.assertIsNotNone(dialogs.find(".//{*}Control[@Text='$(var.CleanupUrl)']"))
        self.assertEqual(B.CLEANUP_URL, 'https://oink.hachiwii.com/cleanup')
        opener = (ROOT / 'packaging/windows/CleanupLink.h').read_text(encoding='utf-8')
        self.assertIn('TokenElevation', opener)
        self.assertIn('GetShellWindow()', opener)
        self.assertNotIn('ShellExecuteW(', opener)

    def test_parent_question_precedes_quit_and_only_waives_parent_permissions(self):
        package = ET.parse(ROOT / 'packaging/windows/Package.wxs')
        gate = package.find(".//{*}Custom[@Action='CheckInstallPath']")
        self.assertEqual(gate.get('Before'), 'PrepareUserSessions')
        self.assertIn('&Product <> 2', gate.get('Condition'))
        ca = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        self.assertIn('MB_YESNO | MB_DEFBUTTON2', ca)
        self.assertIn('ERROR_INSTALL_USEREXIT', ca)
        self.assertIn('admission::worker_shape', ca)
        recovery = (ROOT / 'packaging/windows/Recovery.h').read_text(encoding='utf-8')
        self.assertIn('PROTECTED_DACL_SECURITY_INFORMATION', recovery)
        self.assertIn('pinned.check_parent(parent, approved, question', recovery)
        self.assertIn('if (ok && tree.widened) ok = discard_contents', recovery)
        policies = (ROOT / 'packaging/windows/RecoveryTree.h').read_text(encoding='utf-8')
        for component in ('InstallRoot', 'MaintenanceRoot'):
            acl = package.find(f".//{{*}}Component[@Id='{component}']/{{*}}CreateFolder/{{*}}PermissionEx")
            self.assertIn(acl.get('Sddl'), policies)
        self.assertIn('ensure_directory(root(), product_acl)', recovery)
        self.assertIn('set_acl(handle, acl)', recovery)

    def test_loose_parent_preflight_rejects_only_legacy_nested_check_before_question(self):
        ca = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        gate = ca.split('UINT __stdcall CheckInstallPath(', 1)[1].split('static void process_diagnostic', 1)[0]
        loose = gate.index('if (!question.empty())')
        prompt = gate.index('setup_message(install, 3')
        self.assertIn('WIX_UPGRADE_DETECTED', gate)
        self.assertIn('INSTALLPROPERTY_VERSIONSTRING', gate[loose:prompt])
        self.assertIn('legacy_parent_check(', gate[loose:prompt])
        self.assertIn('return fail(install, 26)', gate[loose:prompt])
        policy = (ROOT / 'packaging/windows/RecoveryPolicy.h').read_text(encoding='utf-8')
        self.assertIn(f'L"{B.windows_product_version(307005)}"', policy)

    def test_service_does_not_depend_on_program_files_acl(self):
        platform = ROOT / 'crates/oink-winsvc/src/platform'
        security = (platform / 'security.rs').read_text(encoding='utf-8')
        gate = (platform / 'startup_gate.rs').read_text(encoding='utf-8')
        self.assertNotIn('acl_safe(dir.parent()', security)
        self.assertNotIn('directory.ancestors().take(3)', gate)
        self.assertIn('FILE_ATTRIBUTE_REPARSE_POINT', security)
        self.assertIn('acl_safe_handle', gate)

    def test_plain_same_msi_schedules_service_install_but_not_removal_or_fresh_install(self):
        wxs = ET.parse(ROOT / 'packaging/windows/Package.wxs')
        action = wxs.find(".//{*}SetProperty[@Id='REINSTALL']")
        self.assertIsNotNone(action)
        self.assertEqual(action.get('Before'), 'CostInitialize')
        self.assertEqual(action.get('Value'), 'ALL')
        for condition in ('Installed', 'NOT REMOVE', 'NOT REINSTALL', 'NOT UPGRADINGPRODUCTCODE'):
            self.assertIn(condition, action.get('Condition'))

    def test_update_and_rollback_use_the_release_msi_as_the_persistent_source(self):
        worker = (ROOT / 'crates/oink-winsvc/src/platform/update/worker.rs').read_text().split('#[cfg(test)]\nmod tests')[0]
        template = artifact_stem('{version}', 'windows', 'x64') + '.msi'
        self.assertIn(f'format!("{template}")', worker)
        install = worker.split('fn install(&self, rollback: bool)', 1)[1].split('fn commit_receipt', 1)[0]
        for role in ('previous', 'candidate'):
            self.assertIn(f'cached_msi(&self.plan.{role})?', install)
        self.assertNotIn('repair-source', install)
        self.assertNotIn('join("candidate.msi")', install)
        self.assertIn('MsiSourceListSetInfoW(', worker)

    @unittest.skipUnless((ROOT / 'tools/windows-release-gate').is_dir(), 'the test lab is not part of the public source')
    def test_lab_tracks_the_transaction_log_across_installer_source_layouts(self):
        watcher = (ROOT / 'tools/windows-release-gate/watch.ps1').read_text()
        self.assertTrue(r'$m\transactions\$tx\install.log' in watcher)
        self.assertNotIn('$tx*candidate.msi', watcher)

    def test_standalone_uninstall_keeps_product_metadata_until_commit_cleanup(self):
        wxs = ET.parse(ROOT / 'packaging/windows/Package.wxs')
        ns = {'w': 'http://wixtoolset.org/schemas/v4/wxs'}
        actions = wxs.find('.//w:InstallExecuteSequence', ns)
        self.assertEqual(actions.find('w:RemoveRegistryValues', ns).get('Condition'), f'NOT ({C.USER_CLEANUP})')

    def test_standalone_uninstall_records_intent_before_stopping_oink(self):
        wxs = ET.parse(ROOT / 'packaging/windows/Package.wxs')
        ns = {'w': 'http://wixtoolset.org/schemas/v4/wxs'}
        actions = {row.get('Action'): row.attrib for row in wxs.findall('.//w:InstallExecuteSequence/w:Custom', ns)}
        self.assertEqual(actions.get('RecordUninstallIntent', {}).get('After'), 'ForgetUninstallIntent')
        self.assertIn('PrepareRemovalRecovery', actions)
        self.assertEqual(actions['ForgetRemovalRecovery']['After'], 'RecordUninstallIntent')
        self.assertEqual(actions['PrepareRemovalRecovery']['After'], 'ForgetRemovalRecovery')
        self.assertEqual(actions['QuiesceUninstall']['After'], 'PrepareRemovalRecovery')
        self.assertEqual(actions['FinishRemovalRecovery']['After'], 'CheckMicrophoneRestart')

    def test_uninstall_recovery_resolves_the_cache_before_native_product_unregister(self):
        source = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        bind, deferred = source.split('UINT __stdcall BindRemovalRecovery', 1)[1].split(
            'UINT __stdcall PrepareRemovalRecovery', 1)
        prepare = deferred.split('UINT __stdcall FinishRemovalRecovery', 1)[0]
        self.assertIn('INSTALLPROPERTY_PACKAGECODE', bind)
        self.assertIn('INSTALLPROPERTY_LOCALPACKAGE', bind)
        self.assertIn('MsiGetActiveDatabase(install)', bind)
        self.assertIn('property(install, L"PackageCode")', bind)
        self.assertIn('installer_hash::sha256', bind)
        self.assertIn('nonce + L"|" + source + L"|" + maintenance::wide(hash)', bind)
        self.assertIn('manual_recovery::stage', prepare)
        self.assertNotIn('MsiGetProductInfoExW', prepare)
        stage = (ROOT / 'packaging/windows/ManualRecoveryStage.h').read_text(encoding='utf-8')
        self.assertIn('source_hash != hash', stage)
        self.assertNotIn('recovery_msi::identity', stage)

    def test_uninstall_intent_uses_the_windows_registry_product_code_shape(self):
        source = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        action = source.split('UINT __stdcall UninstallIntent(MSIHANDLE install)', 1)[1].split(
            'UINT __stdcall QuiesceUninstall', 1)[0]
        self.assertIn('constexpr wchar_t product[] = L"{" ID_PRODUCT_CODE L"}";', action)
        self.assertIn('wchar_t current[std::size(product)]', action)

    def test_update_authorizes_the_installed_cache_from_the_system_actions(self):
        source = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        bind = source.split('static int bind_package', 1)[1].split('UINT __stdcall CheckInstallPath', 1)[0]
        first = source.split('UINT __stdcall CheckMaintenanceLock', 1)[1].split('UINT __stdcall RetireManualRecovery', 1)[0]
        second = source.split('UINT __stdcall CheckProtectedState', 1)[1].split('static void cleanup_log', 1)[0]
        self.assertIn('INSTALLPROPERTY_LOCALPACKAGE', bind)
        self.assertNotIn('maintenance::sha256(cached)', bind)
        self.assertIn('previous_cache_hash(install, parts)', first)
        self.assertIn('previous_cache_hash(install, parts)', second)
        cache = source.split('static std::string previous_cache_hash', 1)[1].split('UINT __stdcall CheckMaintenanceLock', 1)[0]
        self.assertIn('GetSystemWindowsDirectoryW', cache)
        self.assertIn('uninstall_reboot::pin_program_files(parent, parents, same_volume_approved)', cache)
        self.assertIn('_wcsnicmp(path.c_str(), directory.c_str(), 3)', cache)
        self.assertIn('manual_recovery::owned_file(path, file.handle)', cache)
        self.assertIn('installer_hash::sha256(file.handle)', cache)

    def test_numeric_upgrade_order_is_independent_of_beta_display_versions(self):
        builds = [1, 2, 3, 65535, 65536, 16777215, 16777216, 2147483647]
        versions = [tuple(map(int, B.windows_product_version(build).split('.'))) for build in builds]
        self.assertEqual(versions, sorted(set(versions)))
        self.assertEqual(B.windows_product_version(1), '0.0.1')
        self.assertEqual(B.windows_product_version(2), '0.0.2')
        for build in (0, -1, 2147483648, True, '2', 306000):
            with self.assertRaises(ValueError):
                B.windows_product_version(build)

    def test_receipt_contract_excludes_detached_release_fields(self):
        fixture = json.loads((ROOT / 'packaging/tests/fixtures/windows-receipt.json').read_text())
        record = {**fixture, 'provenance': 'source-tree', 'signing': 'unsigned'}
        self.assertEqual(B.installed_receipt(record), fixture)

    def fixture(self, root):
        xml = ET.Element('Wix')
        extracted = root / 'extracted'
        (extracted / 'File').mkdir(parents=True)
        for role in ('ui', 'agent', 'service', 'update_worker', 'crash_collector'):
            ET.SubElement(xml, 'File', Name=IDENTITY['binaries'][role] + '.exe', Id=role)
            guid = uuid.UUID('11223344-5566-7788-99aa-bbccddeeff00') if role == 'agent' else None
            (extracted / 'File' / role).write_bytes(pe_image(guid) if guid else pe_image())
        ET.SubElement(xml, 'File', Name='OinkPasteMenu.dll', Id='paste_menu')
        (extracted / 'File' / 'paste_menu').write_bytes(pe_image())
        ET.SubElement(xml, 'File', Name='OinkCredentialProvider.dll', Id='provider')
        (extracted / 'File' / 'provider').write_bytes(pe_image())
        for name in ('installed.json', 'oink-build.json'):
            ET.SubElement(xml, 'File', Name=name, Id=name)
            (extracted / 'File' / name).write_text(json.dumps({
                'source_tree_sha256': 'a' * 64,
                'version': '0.1.0', 'build': BUILD}))
        ET.SubElement(xml, 'File', Name='report-manifest.json', Id='report')
        write_manifest(extracted / 'File/report', 'a' * 64, '0.1.0', BUILD,
                       [('agent', extracted / 'File/ui'), ('agent', extracted / 'File/agent'),
                        ('ui_rust', extracted / 'File/ui')])
        ET.SubElement(xml, 'ServiceInstall', Name='OinkInput', Account='LocalSystem', Start='auto')
        for protocol in ('udp', 'tcp'):
            ET.SubElement(xml, 'FirewallException', Protocol=protocol, Program='[#ui]', Profile='all', Scope='any',
                          Name='Oink - Bulk transfer (TCP)', Description='Oink - Bulk transfer (TCP)')
        acl = {'MsiLockPermissionsEx': [
            ['root-acl', 'INSTALLFOLDER', 'CreateFolder', 'O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)', ''],
            ['maintenance-acl', 'MAINTENANCEFOLDER', 'CreateFolder', 'O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;GRGX;;;BU)', ''],
            ['service-acl', 'InputServiceInstall', 'ServiceInstall',
             'D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)', '']],
            'CreateFolder': [['INSTALLFOLDER', 'InstallRoot'], ['MAINTENANCEFOLDER', 'MaintenanceRoot']]}
        arp_key = r'Software\Microsoft\Windows\CurrentVersion\Uninstall\[ProductCode]'
        upgrade = '{' + IDENTITY['windows']['upgrade_code'] + '}'
        acl.update({
            'Property': [['ProductVersion', MSI_VERSION]],
            'Registry': [['ArpDisplayVersion', '2', arp_key, 'DisplayVersion', '0.1.0', 'InstallRoot']],
            'RemoveRegistry': [['RemoveUninstallIntentOnInstall', '2', IDENTITY['windows']['registry_key'],
                                'UninstallProductCode', 'InstallRoot']],
            'Component': [['InstallRoot', '', 'INSTALLFOLDER', '260', '', 'InstallRootKey'],
                          ['MaintenanceRoot', '', 'MAINTENANCEFOLDER', '256', '', '']],
            'CustomAction': [['CleanupMaintenance', '3649', 'InstallerCA', 'CleanupMaintenance'],
                             ['CleanupUserData', '3649', 'InstallerCA', 'CleanupUserData'],
                             ['CleanupInstalledFiles', '3649', 'InstallerCA', 'CleanupInstalledFiles'],
                             ['RemoveLoginEntry', '3649', 'InstallerCA', 'RemoveLoginEntry'],
                             ['CleanupUninstallService', '3649', 'InstallerCA', 'CleanupUninstallService'],
                             ['CleanupFirewall', '3649', 'InstallerCA', 'CleanupFirewall'],
                             ['ForgetUninstallIntent', '3393', 'InstallerCA', 'UninstallIntent'],
                             ['RecordUninstallIntent', '3137', 'InstallerCA', 'UninstallIntent'],
                             ['BindRemovalRecovery', '65', 'InstallerCA', 'BindRemovalRecovery'],
                             ['ForgetRemovalRecovery', '3393', 'InstallerCA', 'RetireManualRecovery'],
                             ['PrepareRemovalRecovery', '3137', 'InstallerCA', 'PrepareRemovalRecovery'],
                             ['FinishRemovalRecovery', '65', 'InstallerCA', 'FinishRemovalRecovery'],
                             ['CheckMaintenanceLock', '3073', 'InstallerCA', 'CheckMaintenanceLock'],
                             ['RestoreUpdateState', '3393', 'InstallerCA', 'RestoreUpdateState'],
                             ['FinishUpdateState', '3649', 'InstallerCA', 'RestoreUpdateState'],
                             ['ForgetManualRecovery', '3393', 'InstallerCA', 'RetireManualRecovery'],
                             ['FinishManualRecovery', '3649', 'InstallerCA', 'RetireManualRecovery'],
                             ['RollbackMsiSwitchSignal', '3393', 'InstallerCA', 'ReleaseMsiSwitchSignal'],
                             ['BeginMsiSwitchSignal', '3073', 'InstallerCA', 'BeginMsiSwitchSignal'],
                             ['CheckReplacedProcesses', '3073', 'InstallerCA', 'CheckReplacedProcesses'],
                             ['FlushUpgradePayload', '3073', 'InstallerCA', 'FlushUpgradePayload'],
                             ['ReleaseMsiSwitchSignal', '3649', 'InstallerCA', 'ReleaseMsiSwitchSignal'],
                             ['RepairServiceRegistration', '3073', 'InstallerCA', 'RepairServiceRegistration'],
                             ['ConfigureServiceRecovery', '3073', 'InstallerCA', 'ConfigureServiceRecovery']],
            'InstallExecuteSequence': [[action, '', str(sequence)] for action, sequence in [
                ('InstallInitialize', 1500), ('RemoveRegistryValues', 2600), ('InstallExecute', 6500),
                ('RemoveExistingProducts', 6501), ('RegisterUser', 6502), ('RegisterProduct', 6503),
                ('WriteRegistryValues', 6504), ('PublishFeatures', 6505), ('PublishProduct', 6506),
                ('InstallFinalize', 6600), ('ConfigureServiceRecovery', 6507), ('StartServices', 6508),
                ('ReleaseMsiSwitchSignal', 6520), ('FinishManualRecovery', 6521),
                ('ClassifyRemoval', 1401), ('BindRemovalRecovery', 1402), ('FinishRemovalRecovery', 6602), ('CheckInstallPath', 1398),
                ('ForgetManualRecovery', 1501), ('CheckMaintenanceLock', 1502), ('ProcessComponents', 1600), ('StopServices', 1900),
                ('RestoreUpdateState', 1901), ('CheckProtectedState', 1902), ('FinishUpdateState', 1903),
                ('RollbackMsiSwitchSignal', 1904), ('BeginMsiSwitchSignal', 1905), ('CheckQuiescence', 1906), ('QuiesceUninstall', 1912), ('ForgetRemovalRecovery', 1910), ('PrepareRemovalRecovery', 1911),
                ('ForgetUninstallIntent', 1907), ('RecordUninstallIntent', 1909),
                ('CostFinalize', 1000), ('InstallValidate', 1400), ('SetARPINSTALLLOCATION', 1001), ('DeleteServices', 2000),
                ('RemoveFiles', 3500), ('RemoveFolders', 3600), ('InstallFiles', 4000),
                ('CheckReplacedProcesses', 4001), ('FlushUpgradePayload', 4002), ('RepairServiceRegistration', 5799), ('InstallServices', 5800)]],
            'Upgrade': [[upgrade, '', MSI_VERSION, '', '1', '', 'WIX_UPGRADE_DETECTED'],
                        [upgrade, MSI_VERSION, '', '', '2', '', 'WIX_DOWNGRADE_DETECTED']],
        })
        conditions = {'CheckInstallPath': 'NOT UPGRADINGPRODUCTCODE AND NOT REMOVE~="ALL" AND &Product <> 2', 'CheckMaintenanceLock': 'NOT REMOVE~="ALL"',
                      'RestoreUpdateState': 'NOT REMOVE~="ALL"', 'FinishUpdateState': 'NOT REMOVE~="ALL"',
                      'CheckProtectedState': 'NOT REMOVE~="ALL"', 'CheckQuiescence': 'NOT REMOVE~="ALL" AND $InputService = 3',
                      'QuiesceUninstall': C.FINAL_UNINSTALL, 'ClassifyRemoval': C.FULL_UNINSTALL, 'RepairServiceRegistration': 'NOT REMOVE~="ALL" AND $InputService = 3',
                      'ConfigureServiceRecovery': 'NOT REMOVE~="ALL" AND $InputService = 3',
                      'RemoveRegistryValues': f'NOT ({C.USER_CLEANUP})',
                      'ForgetUninstallIntent': C.USER_CLEANUP, 'RecordUninstallIntent': C.USER_CLEANUP,
                      **dict.fromkeys(('BindRemovalRecovery', 'ForgetRemovalRecovery',
                                       'PrepareRemovalRecovery', 'FinishRemovalRecovery'), C.USER_CLEANUP),
                      **{action: 'WIX_UPGRADE_DETECTED AND NOT REMOVE~="ALL" AND $InputService = 3' for action in
                         ('ForgetManualRecovery', 'FinishManualRecovery', 'RollbackMsiSwitchSignal', 'BeginMsiSwitchSignal',
                          'CheckReplacedProcesses', 'FlushUpgradePayload', 'ReleaseMsiSwitchSignal')},
                      **{action: f'NOT ({C.FULL_UNINSTALL})' for action in ('StopServices', 'DeleteServices', 'RemoveFiles', 'RemoveFolders')}}
        for row in acl['InstallExecuteSequence']:
            row[1] = conditions.get(row[0], row[1])
        acl['InstallExecuteSequence'].extend([
            ['CleanupMaintenance', C.USER_CLEANUP, '6599'],
            ['CleanupInstalledFiles', C.FINAL_UNINSTALL, '6598'],
            ['CleanupUserData', C.USER_CLEANUP, '6597'],
            ['RemoveLoginEntry', C.USER_CLEANUP, '6596'],
            ['CleanupUninstallService', C.FINAL_UNINSTALL, '6593'],
            ['CleanupFirewall', C.FINAL_UNINSTALL, '6592'],
            ['Wix5SchedFirewallExceptionsInstall_X64', 'VersionNT >= 600 AND NOT OinkFirewallCurrent', '4003'],
            ['Wix5SchedFirewallExceptionsUninstall_X64', f'VersionNT >= 600 AND NOT ({C.FULL_UNINSTALL})', '3499'],
        ])
        acl['Property'] += [['ARPPRODUCTICON', 'OinkIcon.ico'], ['OinkLaunch', '1'],
                            ['SecureCustomProperties', 'OINK_DESKTOP_SHORTCUT;OINK_START_AT_LOGIN'],
                            ['ALLUSERS', '1'], ['MSIRESTARTMANAGERCONTROL', 'Disable']]
        acl['Icon'] = [['OinkIcon.ico', hashlib.sha256((ROOT / 'apps/oink/src-tauri/icons/icon.ico').read_bytes()).hexdigest()]]
        acl['Binary'] = [[name, hashlib.sha256((ROOT / 'packaging/windows' / asset).read_bytes()).hexdigest()]
                         for name, asset in [('WixUI_Bmp_Dialog', 'installer-background.bmp'), ('WixUI_Bmp_Banner', 'installer-banner.bmp')]]
        acl['Dialog'] = [[name, '50', '50', '370', '270', '3', 'Oink Setup', 'Artwork', default, default]
                         for name, default in [('OinkWelcomeDlg', 'Install'), ('OinkExitDlg', 'Finish')]]
        acl['Shortcut'] = [[name, directory, 'Oink', component, target, '', '', '', 'OinkIcon.ico', '0', '', 'INSTALLFOLDER']
                           for name, directory, component, target in [
                               ('StartMenuEntry', 'ProgramMenuFolder', 'UserEntry', '[#UiExe]'),
                               ('DesktopShortcut', 'DesktopFolder', 'DesktopEntry', '[#UiExe]')]]
        acl['MsiShortcutProperty'] = [[name + 'Identity', name, 'System.AppUserModel.ID', IDENTITY['bundle_id'] + '.ui']
                                      for name in ('StartMenuEntry', 'DesktopShortcut')]
        acl['CustomAction'].append(['SetARPINSTALLLOCATION', '51', 'ARPINSTALLLOCATION', '[INSTALLFOLDER]'])
        acl['Component'] += [['DesktopEntry', '', 'DesktopFolder', '324', 'OINK_DESKTOP_SHORTCUT = "1"', 'DesktopKey']]
        acl['Registry'] += [['DesktopChoice', '2', 'Software\\Oink', 'DesktopShortcut', '[OINK_DESKTOP_SHORTCUT]', 'InstallRoot']]
        acl['RegLocator'] = [['SavedDesktopChoice', '2', 'Software\\Oink', 'DesktopShortcut', '18']]
        acl['AppSearch'] = [['OINK_SAVED_DESKTOP', 'SavedDesktopChoice']]
        acl['RegLocator'].append(['SavedLoginChoice', '1', r'Software\Microsoft\Windows\CurrentVersion\Run', 'Oink', '2'])
        acl['AppSearch'].append(['OINK_SAVED_LOGIN', 'SavedLoginChoice'])
        acl['Control'] = [[dialog, control, 'CheckBox', '0', '0', '200', '18', '3', prop, label]
                          for dialog, control, prop, label in [
                              ('OinkExitDlg', 'LaunchChoice', 'OinkLaunch', 'Launch Oink'),
                              ('OinkWelcomeDlg', 'LoginChoice', 'OinkLogin', 'Start Oink when I sign in'),
                              ('OinkWelcomeDlg', 'DesktopChoice', 'OinkDesktop', 'Create a desktop shortcut')]]
        license_rtf = root / 'license.rtf'
        B.write_license_rtf(license_rtf)
        acl['Control'] += [['OinkWelcomeDlg', 'LicenseText', 'ScrollableText', '130', '36', '226', '142', '7', '', license_rtf.read_text(), 'DesktopChoice'],
                           ['OinkWelcomeDlg', 'Artwork', 'Bitmap', '0', '0', '370', '234', '1', '', 'WixUI_Bmp_Dialog', 'LicenseText'],
                           ['OinkExitDlg', 'Artwork', 'Bitmap', '0', '0', '370', '234', '1', '', 'WixUI_Bmp_Dialog', 'LaunchChoice']]
        acl['ControlCondition'] = [['OinkExitDlg', 'LaunchChoice', 'Show',
                                    'UILevel = 5 AND NOT Installed AND NOT REMOVE AND NOT WIX_UPGRADE_DETECTED'],
                                   ['OinkExitDlg', 'RestartNote', 'Show',
                                    'UILevel = 5 AND NOT REMOVE AND WixUI_InstallMode <> "Remove" AND (Installed OR WIX_UPGRADE_DETECTED)']]
        acl['ControlEvent'] = [['OinkExitDlg', 'Finish', 'DoAction', 'FinishInstall',
                               'UILevel = 5 AND NOT Installed AND NOT REMOVE AND (OinkLaunch = "1" OR OINK_START_AT_LOGIN = "1")', '1']]
        acl['Control'] += [['OinkFinishWarningDlg', 'Description', 'Text', '20', '49', '330', '58', '3', '',
                            'Open Oink from the Start menu and check Start at login in Settings.']]
        acl['ControlEvent'] += [['OinkExitDlg', 'Finish', '[OinkFinishFailed]', '[OinkFinishFailed]', '1', '2'],
                                ['OinkExitDlg', 'Finish', 'SpawnDialog', 'OinkFinishWarningDlg', 'OinkFinishFailed = "1"', '3'],
                                ['OinkExitDlg', 'Finish', 'EndDialog', 'Return', '1', '999'],
                                ['OinkFinishWarningDlg', 'Done', 'EndDialog', 'Return', '1', '1']]
        acl['ControlEvent'] += [['OinkWelcomeDlg', 'Install', '[OINK_DESKTOP_SHORTCUT]', '0', 'OinkDesktop <> "1"', '1'],
                                ['OinkWelcomeDlg', 'Install', '[OINK_DESKTOP_SHORTCUT]', '1', 'OinkDesktop = "1"', '2'],
                                ['OinkWelcomeDlg', 'Install', '[OINK_START_AT_LOGIN]', '0', 'OinkLogin <> "1"', '3'],
                                ['OinkWelcomeDlg', 'Install', '[OINK_START_AT_LOGIN]', '1', 'OinkLogin = "1"', '4'],
                                ['OinkWelcomeDlg', 'Install', 'EndDialog', 'Return', '1', '5']]
        acl['CheckBox'] = [[name, '1'] for name in ('OinkDesktop', 'OinkLaunch', 'OinkLogin')]
        acl['CustomAction'] += [['FinishInstall', '1', 'InstallerCA', 'FinishInstall'],
                                ['DefaultDesktopChoice', '51', 'OINK_DESKTOP_SHORTCUT', '1'],
                                ['DefaultLoginChoice', '51', 'OinkLogin', '1'],
                                ['SetEnablePrelogin', '51', 'EnablePrelogin', '[UserSID]'],
                                ['EnablePrelogin', '3137', 'InstallerCA', 'EnablePrelogin']]
        acl['InstallExecuteSequence'] += [['SetEnablePrelogin', 'OINK_START_AT_LOGIN = "1" AND NOT REMOVE', '6511'],
                                          ['EnablePrelogin', 'OINK_START_AT_LOGIN = "1" AND NOT REMOVE', '6512']]
        acl['InstallUISequence'] = [['DefaultDesktopChoice',
                                    'UILevel = 5 AND NOT Installed AND NOT WIX_UPGRADE_DETECTED AND NOT OINK_DESKTOP_SHORTCUT', '997'],
                                   ['AppSearch', '', '400'], ['ShowDesktopChoice', '', '998'],
                                   ['OinkWelcomeDlg', 'NOT Installed', '999'], ['CostFinalize', '', '1000'],
                                   ['MaintenanceWelcomeDlg', 'Installed AND NOT RESUME AND NOT Preselected AND NOT PATCH', '1298'],
                                   ['ProgressDlg', '', '1299'], ['ExecuteAction', '', '1300']]
        acl['InstallUISequence'].append(['DefaultLoginChoice',
                                        'UILevel = 5 AND NOT Installed AND (NOT WIX_UPGRADE_DETECTED OR OINK_SAVED_LOGIN)', '998'])
        acl['CustomAction'].append(['PrepareUserSessions', '65', 'InstallerCA', 'PrepareUserSessions'])
        acl['InstallExecuteSequence'] += [['PrepareUserSessions', 'NOT UPGRADINGPRODUCTCODE AND ($InputService = 3 OR &Product = 2 OR REMOVE~="ALL")', '1399']]
        acl['CustomAction'] += [['RelaunchUserSessions', '3649', 'InstallerCA', 'RelaunchUserSessions'],
                                ['NoUpgradeLaunch', '51', 'OinkLaunch', '0']]
        acl['InstallExecuteSequence'].append(['RelaunchUserSessions', 'NOT REMOVE', '6522'])
        acl['InstallUISequence'] += [['FindRelatedProducts', '', '25'], ['NoUpgradeLaunch', 'WIX_UPGRADE_DETECTED', '26']]
        ET.SubElement(xml, 'Launch', Condition='Installed OR WEBVIEW2RUNTIME')
        return xml, extracted, acl

    def test_login_choice_precedes_elevation_without_a_quiet_default(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_install_ui(tables)
            for mutation in ('finish_page', 'quiet_default', 'missing_secure_property',
                             'impersonated_action', 'broad_action_condition', 'late_ui_default'):
                changed = copy.deepcopy(tables)
                if mutation == 'finish_page':
                    next(row for row in changed['Control'] if row[1] == 'LoginChoice')[0] = 'OinkExitDlg'
                elif mutation == 'quiet_default':
                    changed['Property'].append(['OINK_START_AT_LOGIN', '1'])
                elif mutation == 'missing_secure_property':
                    next(row for row in changed['Property'] if row[0] == 'SecureCustomProperties')[1] = 'OINK_DESKTOP_SHORTCUT'
                elif mutation == 'impersonated_action':
                    next(row for row in changed['CustomAction'] if row[0] == 'EnablePrelogin')[1] = '1089'
                elif mutation == 'broad_action_condition':
                    next(row for row in changed['InstallExecuteSequence'] if row[0] == 'EnablePrelogin')[1] = 'NOT REMOVE'
                else:
                    next(row for row in changed['InstallUISequence'] if row[0] == 'DefaultLoginChoice')[2] = '1001'
                with self.subTest(mutation=mutation), self.assertRaises(RuntimeError):
                    C.verify_install_ui(changed)

    def test_start_menu_maps_to_removable_machine_product(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_start_registration(tables, IDENTITY)
            for table, name, column, value in [
                    ('CustomAction', 'SetARPINSTALLLOCATION', 3, 'INSTALLFOLDER'),
                    ('InstallExecuteSequence', 'SetARPINSTALLLOCATION', 2, '999'),
                    ('InstallExecuteSequence', 'SetARPINSTALLLOCATION', 1, 'NOT Installed'),
                    ('Shortcut', 'StartMenuEntry', 4, 'Product'),
                    ('MsiShortcutProperty', 'StartMenuEntryIdentity', 3, 'unstable.id'),
                    ('Property', 'ALLUSERS', 1, '2')]:
                changed = copy.deepcopy(tables)
                next(row for row in changed[table] if row[0] == name)[column] = value
                with self.subTest(table=table), self.assertRaisesRegex(RuntimeError, 'Start menu registration'):
                    C.verify_start_registration(changed, IDENTITY)
            for flag in ('ARPNOREMOVE', 'ARPSYSTEMCOMPONENT'):
                changed = copy.deepcopy(tables)
                changed['Property'].append([flag, '1'])
                with self.assertRaisesRegex(RuntimeError, 'Start menu registration'):
                    C.verify_start_registration(changed, IDENTITY)

    def test_real_uninstall_deletes_data_but_upgrade_does_not(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_data_cleanup(tables)
            for table, column, value in [('CustomAction', 1, '3585'),
                                         ('CustomAction', 1, '3073'),
                                         ('InstallExecuteSequence', 1, 'REMOVE~="ALL"'),
                                         ('InstallExecuteSequence', 1, ''),
                                         ('InstallExecuteSequence', 2, '6601')]:
                changed = copy.deepcopy(tables)
                next(row for row in changed[table] if row[0] == 'CleanupUserData')[column] = value
                with self.subTest(table=table), self.assertRaisesRegex(RuntimeError, 'ordered before maintenance cleanup'):
                    C.verify_data_cleanup(changed)

    def test_post_uninstall_cleanup_cannot_rollback_product_removal(self):
        source = (ROOT / 'packaging/windows/Package.wxs').read_text()
        actions = {node.get('Id'): node for node in ET.fromstring(source).iter()
                   if node.tag.rsplit('}', 1)[-1] == 'CustomAction'}
        for name in ('CleanupUserData', 'CleanupMaintenance'):
            with self.subTest(action=name):
                self.assertEqual(actions[name].get('Return'), 'ignore')

    def test_manual_upgrade_recovery_outlives_file_replacement_but_retires_on_commit(self):
        nodes = list(ET.parse(ROOT / 'packaging/windows/Package.wxs').getroot().iter())
        actions = {node.get('Id'): node for node in nodes
                   if node.tag.rsplit('}', 1)[-1] == 'CustomAction'}
        sequence = {node.get('Action'): node for node in nodes
                    if node.tag.rsplit('}', 1)[-1] == 'Custom'}
        for name, mode in [('ForgetManualRecovery', 'rollback'), ('FinishManualRecovery', 'commit')]:
            with self.subTest(action=name):
                self.assertIn(name, actions)
                self.assertEqual(actions[name].get('Execute'), mode)
                self.assertEqual(actions[name].get('Impersonate'), 'no')
                self.assertEqual(actions[name].get('Return'), 'ignore')
                self.assertIn('WIX_UPGRADE_DETECTED', sequence[name].get('Condition'))
        self.assertEqual(sequence['ForgetManualRecovery'].get('After'), 'InstallInitialize')
        self.assertEqual(sequence['CheckMaintenanceLock'].get('After'), 'ForgetManualRecovery')
        self.assertEqual(sequence['RestoreUpdateState'].get('After'), 'StopServices')
        self.assertEqual(sequence['CheckProtectedState'].get('After'), 'RestoreUpdateState')
        self.assertEqual(sequence['FinishManualRecovery'].get('After'), 'ReleaseMsiSwitchSignal')
        self.assertEqual(actions['CheckMicrophoneRestart'].get('Return'), 'ignore')

    def test_same_product_maintenance_does_not_require_a_major_upgrade_nonce(self):
        source = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        action = source.split('UINT __stdcall CheckMaintenanceLock(MSIHANDLE install)', 1)[1].split(
            'UINT __stdcall RetireManualRecovery', 1)[0]
        self.assertLess(action.index('parts[6].empty()'), action.index('manual_recovery::stage('))
        self.assertLess(action.index('recovery::live_guard('), action.index('manual_recovery::stage('))

    def test_major_upgrade_flushes_payload_then_retires_old_before_publishing_new(self):
        root = ET.parse(ROOT / 'packaging/windows/Package.wxs').getroot()
        execute = root.find('.//{*}InstallExecuteSequence')
        standard = {node.tag.rsplit('}', 1)[-1]: node for node in execute if not node.get('Action')}
        custom = {node.get('Action'): node for node in execute if node.get('Action')}
        definition = root.find('.//{*}CustomAction[@Id="FlushUpgradePayload"]')
        self.assertIsNotNone(definition)
        self.assertEqual((definition.get('Execute'), definition.get('Impersonate'), definition.get('Return')),
                         ('deferred', 'no', 'check'))
        self.assertEqual(custom['FlushUpgradePayload'].get('After'), 'CheckReplacedProcesses')
        self.assertEqual(custom['FlushUpgradePayload'].get('Condition'), custom['CheckReplacedProcesses'].get('Condition'))

        # WiX's afterInstallExecute major upgrade links REP at 6501. The
        # native table verifier also checks the exact resulting action order.
        order = [6501, *(int(standard[name].get('Sequence')) for name in
                         ('RegisterUser', 'RegisterProduct', 'WriteRegistryValues', 'PublishFeatures', 'PublishProduct')),
                 int(custom['ConfigureServiceRecovery'].get('Sequence')), int(standard['StartServices'].get('Sequence'))]
        self.assertEqual(order, sorted(set(order)))

    def test_license_cannot_be_empty_hidden_or_painted_over(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_install_ui(tables)
            for table, name, column, value in [('Control', 'LicenseText', 9, ''), ('Control', 'LicenseText', 7, '4'),
                                              ('Control', 'LicenseText', 5, '20'), ('Control', 'Artwork', 10, ''),
                                              ('Dialog', 'OinkWelcomeDlg', 7, 'LicenseText'),
                                              ('Binary', 'WixUI_Bmp_Dialog', 1, '0' * 64),
                                              ('Binary', 'WixUI_Bmp_Banner', 1, '0' * 64)]:
                changed = copy.deepcopy(tables)
                row = next(row for row in changed[table] if row[1 if table == 'Control' else 0] == name)
                row[column] = value
                with self.subTest(table=table, name=name), self.assertRaises(RuntimeError):
                    C.verify_install_ui(changed)

    def test_running_session_quit_is_execute_only_at_every_ui_level(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_user_session_ui(tables)
            for table, name, column, value in [
                    ('CustomAction', 'PrepareUserSessions', 1, '3073'),
                    ('CustomAction', 'PrepareUserSessions', 1, '257'),
                    ('InstallUISequence', 'ProgressDlg', 2, '1301'),
                    ('InstallUISequence', 'MaintenanceWelcomeDlg', 2, '1301'),
                    ('InstallExecuteSequence', 'PrepareUserSessions', 1, 'UILevel = 5'),
                    ('InstallExecuteSequence', 'PrepareUserSessions', 2, '1401'),
                    ('Property', 'MSIRESTARTMANAGERCONTROL', 1, '')]:
                changed = copy.deepcopy(tables)
                next(row for row in changed[table] if row[0] == name)[column] = value
                with self.subTest(table=table, name=name), self.assertRaises(RuntimeError):
                    C.verify_user_session_ui(changed)
            changed = copy.deepcopy(tables)
            changed['Property'].append(['OINK_GRACEFUL_STOP', '1'])
            with self.assertRaises(RuntimeError):
                C.verify_user_session_ui(changed)
            # WiX linked the old Before=ExecuteAction row at 1296, ahead of the
            # first maintenance dialog (1298), despite the fresh welcome (999).
            for name in ('PrepareUserSessions', 'AliasedStop'):
                changed = copy.deepcopy(tables)
                changed['CustomAction'].append([name, '1', 'InstallerCA', 'PrepareUserSessions'])
                changed['InstallUISequence'].append([name, 'UILevel = 5 AND NOT UPGRADINGPRODUCTCODE', '1296'])
                with self.subTest(name=name), self.assertRaises(RuntimeError):
                    C.verify_user_session_ui(changed)
            changed = copy.deepcopy(tables)
            changed['ControlEvent'].append(['OinkWelcomeDlg', 'Install', 'DoAction', 'PrepareUserSessions', '1', '1'])
            with self.assertRaises(RuntimeError):
                C.verify_user_session_ui(changed)

    def test_restart_note_excludes_remove_in_the_client_even_when_remove_property_is_absent(self):
        dialogs = ET.parse(ROOT / 'packaging/windows/Dialogs.wxs')
        note = dialogs.find(".//{*}Dialog[@Id='OinkExitDlg']/{*}Control[@Id='RestartNote']")
        self.assertEqual(note.get('Hidden'), 'yes')
        self.assertEqual(note.get('ShowCondition'),
                         'UILevel = 5 AND NOT REMOVE AND WixUI_InstallMode <> "Remove" AND (Installed OR WIX_UPGRADE_DETECTED)')
        self.assertEqual(note.get('Text'), 'If Oink was running before Setup, it starts again automatically.')

    def test_standalone_upgrade_relaunches_without_a_finish_click(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_install_ui(tables)
            for table, name, column, value in [
                    ('CustomAction', 'RelaunchUserSessions', 1, '3137'),   # Deferred: before commit/rollback.
                    ('CustomAction', 'RelaunchUserSessions', 1, '1601'),   # Impersonated user/elevated token.
                    ('CustomAction', 'RelaunchUserSessions', 1, '3585'),   # Fatal after commit.
                    ('InstallExecuteSequence', 'RelaunchUserSessions', 1, ''),
                    ('InstallExecuteSequence', 'RelaunchUserSessions', 2, '6501'),
                    ('CustomAction', 'NoUpgradeLaunch', 3, '1'),
                    ('InstallUISequence', 'NoUpgradeLaunch', 1, ''),
                    ('InstallUISequence', 'NoUpgradeLaunch', 2, '1301'),
                    ('ControlCondition', 'OinkExitDlg', 3, 'UILevel = 5 AND NOT REMOVE AND (Installed OR WIX_UPGRADE_DETECTED)'),
                    ('ControlCondition', 'OinkExitDlg', 3, 'UILevel = 5 AND NOT REMOVE')]:
                changed = copy.deepcopy(tables)
                row = next(row for row in changed[table] if row[0] == name and
                           (table != 'ControlCondition' or row[1] == 'RestartNote'))
                row[column] = value
                with self.subTest(table=table, name=name, value=value), self.assertRaises(RuntimeError):
                    C.verify_install_ui(changed)
            changed = copy.deepcopy(tables)
            next(row for row in changed['ControlCondition'] if row[1] == 'LaunchChoice')[3] = \
                'UILevel = 5 AND NOT Installed AND NOT REMOVE'
            with self.assertRaisesRegex(RuntimeError, 'fresh install'):
                C.verify_install_ui(changed)
            changed = copy.deepcopy(tables)
            changed['InstallUISequence'].append(['RelaunchUserSessions', '', '1301'])
            with self.assertRaisesRegex(RuntimeError, 'commit action'):
                C.verify_install_ui(changed)

    def test_finish_failure_is_a_conditional_child_dialog_before_setup_closes(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_install_ui(tables)
            for event in tables['ControlEvent'][1:5]:
                changed = copy.deepcopy(tables)
                changed['ControlEvent'].remove(event)
                with self.subTest(event=event), self.assertRaisesRegex(RuntimeError, 'warning before closing'):
                    C.verify_install_ui(changed)
            changed = copy.deepcopy(tables)
            next(row for row in changed['Control'] if row[:2] == ['OinkFinishWarningDlg', 'Description'])[9] = ''
            with self.assertRaisesRegex(RuntimeError, 'explain how to launch'):
                C.verify_install_ui(changed)

    def test_native_controls_have_plain_matching_bitmap_backgrounds(self):
        # Three-times vector rasterization remains sharp at 100/150/200% DPI.
        # The banner mark occupies only its rightmost reserved strip; the
        # welcome/finish controls all sit to the right of the logo gutter.
        for name, height, start_x, end_x in [
                ('installer-background.bmp', 312, 151, 493),
                ('installer-banner.bmp', 58, 0, 449)]:
            data = (ROOT / 'packaging/windows' / name).read_bytes()
            offset = struct.unpack_from('<I', data, 10)[0]
            width, signed_height, planes, bits = struct.unpack_from('<iiHH', data, 18)
            self.assertEqual((width, abs(signed_height), planes, bits), (1479, height * 3, 1, 24))
            stride = (width * 3 + 3) & ~3
            for y in range(height * 3):
                row = data[offset + y * stride + start_x * 9:offset + y * stride + end_x * 9]
                self.assertEqual(row, b'\xf0' * (end_x - start_x) * 9, (name, y))
            # Both images contain the existing dark cursor and pink B2 tail,
            # so a blank or old kite/animal asset cannot satisfy the layout.
            self.assertIn(bytes.fromhex('281e1b'), data[offset:])
            self.assertIn(bytes.fromhex('916fff'), data[offset:])

    def test_icons_and_finish_actions_cannot_escape_client_ui(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            C.verify_install_ui(tables)
            for table, row, field, value in [
                    ('Icon', 0, 1, '0' * 64), ('Shortcut', 0, 8, ''), ('Shortcut', 1, 8, ''),
                    ('Shortcut', 1, 1, 'ProgramMenuFolder'), ('Control', 0, 9, 'Wrong'),
                    ('ControlCondition', 0, 3, '1'), ('ControlEvent', 0, 4, '1'),
                    ('CheckBox', 0, 1, '0'), ('InstallUISequence', 3, 2, '1299')]:
                changed = copy.deepcopy(tables)
                changed[table][row][field] = value
                with self.subTest(table=table, field=field), self.assertRaises(RuntimeError):
                    C.verify_install_ui(changed)
            for action_type in ('3073', '2049', '1025'):
                changed = copy.deepcopy(tables)
                next(row for row in changed['CustomAction'] if row[0] == 'FinishInstall')[1] = action_type
                with self.assertRaisesRegex(RuntimeError, 'client DLL'):
                    C.verify_install_ui(changed)
            for table in ('InstallExecuteSequence', 'InstallUISequence'):
                changed = copy.deepcopy(tables)
                changed[table].append(['FinishInstall', '1', '6700'])
                with self.assertRaisesRegex(RuntimeError, 'never be scheduled'):
                    C.verify_install_ui(changed)

    def test_desktop_is_remembered_conditional_and_has_no_quiet_default(self):
        with tempfile.TemporaryDirectory() as temp:
            _, _, tables = self.fixture(Path(temp))
            for table, predicate, field, value in [
                    ('Component', 'DesktopEntry', 4, ''), ('Component', 'DesktopEntry', 3, '260'),
                    ('Registry', 'DesktopChoice', 1, '1'), ('RegLocator', 'SavedDesktopChoice', 4, '2'),
                    ('InstallUISequence', 'DefaultDesktopChoice', 1, 'NOT Installed')]:
                changed = copy.deepcopy(tables)
                next(row for row in changed[table] if row[0] == predicate)[field] = value
                with self.subTest(table=table), self.assertRaises(RuntimeError):
                    C.verify_install_ui(changed)
            changed = copy.deepcopy(tables)
            changed['Property'].append(['OINK_DESKTOP_SHORTCUT', '1'])
            with self.assertRaisesRegex(RuntimeError, 'quiet-install default'):
                C.verify_install_ui(changed)

    def test_cleanup_is_commit_only_full_uninstall_after_service_restart(self):
        with tempfile.TemporaryDirectory() as temp:
            xml, extracted, tables = self.fixture(Path(temp))
            manifest = Path(temp) / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            C.verify_msi(manifest, extracted, IDENTITY, tables)
            for action, value in [('CleanupMaintenance', ''), ('CleanupMaintenance', 'REMOVE~="ALL"'),
                                  ('CleanupMaintenance', 'NOT Installed')]:
                changed = copy.deepcopy(tables)
                next(row for row in changed['InstallExecuteSequence'] if row[0] == action)[1] = value
                with self.assertRaises(RuntimeError):
                    C.verify_msi(manifest, extracted, IDENTITY, changed)
            for table, row, field, value in [('CustomAction', 0, 1, '3073'), # Deferred, before commit.
                                             ('CustomAction', 0, 3, 'ReleaseMaintenance'),
                                             ('Component', 1, 3, '272')]: # Permanent directory.
                changed = copy.deepcopy(tables)
                changed[table][row][field] = value
                with self.assertRaises(RuntimeError):
                    C.verify_msi(manifest, extracted, IDENTITY, changed)
            changed = copy.deepcopy(tables)
            next(row for row in changed['InstallExecuteSequence'] if row[0] == 'CleanupMaintenance')[2] = '6501'
            with self.assertRaises(RuntimeError):
                C.verify_msi(manifest, extracted, IDENTITY, changed)

    def test_service_restart_and_install_only_maintenance_guards(self):
        with tempfile.TemporaryDirectory() as temp:
            xml, extracted, tables = self.fixture(Path(temp))
            manifest = Path(temp) / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            C.verify_msi(manifest, extracted, IDENTITY, tables)
            for action, field, value in [
                    ('StartServices', 2, '5900'), # Old MSI must see the broker stopped.
                    ('CheckMaintenanceLock', 1, 'NOT Installed'),
                    ('CheckMaintenanceLock', 2, '1601'), # Component registration before the first SYSTEM action.
                    ('CheckMaintenanceLock', 2, '1901'),
                    ('RestoreUpdateState', 2, '1903'),  # Must roll back before the old broker starts.
                    ('FinishUpdateState', 1, 'NOT Installed'),
                    ('CheckProtectedState', 1, 'NOT Installed'),
                    ('CheckQuiescence', 1, 'NOT REMOVE'),
                    ('CheckProtectedState', 2, '1502'),
                    ('CheckQuiescence', 2, '1899')]:
                with self.subTest(action=action, value=value):
                    changed = copy.deepcopy(tables)
                    next(row for row in changed['InstallExecuteSequence'] if row[0] == action)[field] = value
                    with self.assertRaises(RuntimeError):
                        C.verify_msi(manifest, extracted, IDENTITY, changed)

    def test_arp_display_and_numeric_upgrade_registration_cannot_drift(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            xml, extracted, tables = self.fixture(root)
            manifest = root / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            C.verify_msi(manifest, extracted, IDENTITY, tables)
            registry_write = next(i for i, row in enumerate(tables['InstallExecuteSequence'])
                                  if row[0] == 'WriteRegistryValues')
            for table, row, field, value in [
                    ('Property', 0, 1, '0.1.0'),
                    ('Registry', 0, 1, '1'),
                    ('Registry', 0, 2, r'Software\Oink'),
                    ('Registry', 0, 4, '0.0.1'),
                    ('Registry', 0, 5, 'UnrelatedComponent'),
                    ('Component', 0, 3, '4'),
                    ('InstallExecuteSequence', registry_write, 1, 'NOT Installed'),
                    ('InstallExecuteSequence', registry_write, 2, '5000'),
                    ('InstallExecuteSequence', registry_write, 2, '6700'),
                    ('Upgrade', 0, 2, B.windows_product_version(BUILD + 1)),
                    ('Upgrade', 0, 4, '513'),
                    ('Upgrade', 1, 4, '0')]:
                with self.subTest(table=table, field=field, value=value):
                    changed = copy.deepcopy(tables)
                    changed[table][row][field] = value
                    with self.assertRaises(RuntimeError):
                        C.verify_msi(manifest, extracted, IDENTITY, changed)

    def test_build_label_is_accepted_as_arp_and_receipt_version(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            xml, extracted, tables = self.fixture(root)
            display = f"{IDENTITY['inhouse_version']}-inhouse.1"
            build = encode_build(IDENTITY['inhouse_version'], 1)
            for name in ('installed.json', 'oink-build.json'):
                path = extracted / 'File' / name
                receipt = json.loads(path.read_text())
                receipt.update(version=display, build=build)
                if name == 'oink-build.json':
                    receipt['source_commit'] = '0123abcd' * 5
                path.write_text(json.dumps(receipt))
            tables['Registry'][0][4] = display
            tables['Property'][0][1] = tables['Upgrade'][0][2] = tables['Upgrade'][1][1] = B.windows_product_version(build)
            write_manifest(extracted / 'File/report', 'a' * 64, display, build,
                           [('agent', extracted / 'File/ui'), ('agent', extracted / 'File/agent'),
                            ('ui_rust', extracted / 'File/ui')])
            manifest = root / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            C.verify_msi(manifest, extracted, IDENTITY, tables)
            tables['Registry'][0][4] = '0.1.0'
            with self.assertRaisesRegex(RuntimeError, 'human release version'):
                C.verify_msi(manifest, extracted, IDENTITY, tables)

    def test_existing_firewall_pair_is_not_enrolled_in_wix_install_rollback(self):
        with tempfile.TemporaryDirectory() as temp:
            xml, extracted, tables = self.fixture(Path(temp))
            manifest = Path(temp) / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            row = next(row for row in tables['InstallExecuteSequence'] if row[0] == 'Wix5SchedFirewallExceptionsInstall_X64')
            row[1] = 'VersionNT >= 600'
            with self.assertRaisesRegex(RuntimeError, 'firewall'):
                C.verify_msi(manifest, extracted, IDENTITY, tables)
        package = ET.parse(ROOT/'packaging/windows/Package.wxs')
        install = package.find(".//{*}Custom[@Action='override Wix5SchedFirewallExceptionsInstall_X64']")
        self.assertEqual(install.get('Condition'), 'VersionNT >= 600 AND NOT OinkFirewallCurrent')
        source = (ROOT/'packaging/windows/InstallerCA.cpp').read_text(encoding='utf-8')
        self.assertIn('MsiSetPropertyW(install, L"OinkFirewallCurrent"', source)
        self.assertIn('firewall_current(expected', source)

    def test_payload_service_acl_prerequisite_and_firewall_contract(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            xml, extracted, acl = self.fixture(root)
            manifest = root / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            C.verify_msi(manifest, extracted, IDENTITY, acl)
            for node, attribute, value in [
                    (xml.find('ServiceInstall'), 'Account', 'LocalService'),
                    (xml.find('FirewallException'), 'Program', '[#service]'),
                    (xml.find('FirewallException'), 'Profile', 'private')]:
                previous = node.get(attribute)
                node.set(attribute, value)
                ET.ElementTree(xml).write(manifest)
                with self.assertRaises(RuntimeError):
                    C.verify_msi(manifest, extracted, IDENTITY, acl)
                node.set(attribute, previous)

    def test_cli_crash_identity_cannot_be_omitted_or_replaced_by_ui(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            xml, extracted, acl = self.fixture(root)
            manifest = root / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            report_path = extracted / 'File/report'
            original = json.loads(report_path.read_text())
            for images in (original['images'][:1] + original['images'][2:],
                           [original['images'][0], original['images'][0], original['images'][2]]):
                report_path.write_text(json.dumps({**original, 'images': images}))
                with self.assertRaisesRegex(RuntimeError, 'differs from shipped images'):
                    C.verify_msi(manifest, extracted, IDENTITY, acl)

    def test_acl_must_protect_the_actual_folders_unconditionally(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            xml, extracted, acl = self.fixture(root)
            manifest = root / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            for table, row, field, value in [
                    ('MsiLockPermissionsEx', 0, 1, 'OTHERFOLDER'),
                    ('MsiLockPermissionsEx', 0, 2, 'File'),
                    ('MsiLockPermissionsEx', 0, 3, 'D:(A;;FA;;;WD)'),
                    ('MsiLockPermissionsEx', 1, 4, 'Installed'),
                    ('CreateFolder', 1, 1, 'UnrelatedComponent')]:
                changed = copy.deepcopy(acl)
                changed[table][row][field] = value
                with self.assertRaisesRegex(RuntimeError, 'protected installation/maintenance ACLs'):
                    C.verify_msi(manifest, extracted, IDENTITY, changed)
            with self.assertRaisesRegex(RuntimeError, 'protected installation/maintenance ACLs'):
                C.verify_msi(manifest, extracted, IDENTITY, {})

    def test_unexpected_executable_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            xml, extracted, acl = self.fixture(root)
            ET.SubElement(xml, 'File', Name='fixture-tool.exe', Id='tool')
            manifest = root / 'decompiled.wxs'
            ET.ElementTree(xml).write(manifest)
            with self.assertRaisesRegex(RuntimeError, 'five product roles'):
                C.verify_msi(manifest, extracted, IDENTITY, acl)
