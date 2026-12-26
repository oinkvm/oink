"""Cross-language contract for the protected MSI authorization record."""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]


class WindowsAdmission(unittest.TestCase):
    def test_reboot_journal_checked_before_both_staging_and_cleanup(self):
        source = (ROOT / "packaging/windows/Recovery.h").read_text()
        guard, prepare = source.split("inline bool prepare(")
        self.assertIn("can_supersede_journal(install)", guard)
        self.assertLess(prepare.index("can_supersede_journal(install)"), prepare.index("tree.visit("))
        self.assertLess(prepare.index("can_supersede_journal(install)"), prepare.index("reset_tasks("))

    def test_interrupted_update_is_archived_only_after_stop_with_rollback_registered(self):
        package = (ROOT / "packaging/windows/Package.wxs").read_text(encoding='utf-8')
        self.assertIn('Action="RestoreUpdateState" After="StopServices"', package)
        self.assertIn('Action="CheckProtectedState" After="RestoreUpdateState"', package)
        self.assertIn('DllEntry="RestoreUpdateState" Execute="rollback" Impersonate="no"', package)
        source = (ROOT / "packaging/windows/Recovery.h").read_text(encoding='utf-8')
        guard, prepare = source.split("inline bool prepare(")
        self.assertNotIn('move_update(storage, archive', guard)
        self.assertLess(prepare.index('workers(false, alive)'), prepare.index('move_update(storage, archive'))
        self.assertIn('UpdateBoot', guard)
        self.assertIn('worker.exe', guard)
        self.assertIn('candidate.msi', guard)
        ca = (ROOT / "packaging/windows/InstallerCA.cpp").read_text(encoding='utf-8')
        self.assertIn('recovery::restore_update(', ca)
        self.assertIn('MsiSetPropertyW(install, L"RestoreUpdateState"', ca)

    def test_recovery_recognizes_worker_error_names(self):
        source = (ROOT / 'crates/oink-update/src/lib.rs').read_text(encoding='utf-8')
        names = re.findall(r'^    (\w+),', source.split('pub enum Error {')[1].split('}')[0], re.M)
        self.assertIn('RepairRequired', names)
        policy = (ROOT / 'packaging/windows/RecoveryPolicy.h').read_text(encoding='utf-8').split('inline bool valid_journal')[0]
        for name in names:
            self.assertIn('"' + re.sub(r'(?<!^)(?=[A-Z])', '_', name).lower() + '"', policy)

    def test_transaction_worker_location_is_not_msi_admission_authority(self):
        worker = (ROOT / 'crates/oink-winsvc/src/platform/update/worker.rs').read_text()
        common = (ROOT / 'crates/oink-winsvc/src/platform/update/mod.rs').read_text()
        maintenance = (ROOT / 'packaging/windows/Maintenance.h').read_text()
        # Real production relationship that previously disagreed: Rust uses
        # maintenance/transactions/<tx>/worker.exe, the CA expected maintenance/worker.exe.
        self.assertIn('.join("transactions")\n        .join(tx)', common)
        self.assertIn('let worker = directory.join("worker.exe");', worker)
        for removed in ('ID_COPIED_WORKER', 'worker_sha256', 'worker_pid', 'pending_sha256',
                        'DuplicateHandle', 'start_guard', 'nested_authorized'):
            self.assertNotIn(removed, maintenance)
        match = re.search(r'^struct MsiAuthorization \{(.*?)^\}', worker, re.S | re.M)
        self.assertIsNotNone(match)
        authorization = match.group(1)
        fields = set(re.findall(r'^\s*(\w+):', authorization, re.M))
        self.assertEqual(fields, {'schema', 'product_code', 'package_sha256',
                                 'remove_product_code', 'remove_package_sha256'})
        self.assertIn('admission::matches(record, code, hash, remove, remove_hash)', maintenance)

    def test_worker_and_post_stop_ca_cover_the_same_product_roles(self):
        identity = __import__('json').loads((ROOT / 'packaging/identity.json').read_text())
        worker = (ROOT / 'crates/oink-winsvc/src/platform/update/worker.rs').read_text()
        ca = (ROOT / 'packaging/windows/InstallerCA.cpp').read_text()
        scan = worker[worker.index('fn product_processes('):worker.index('fn inherited_lock(')]
        binaries = {identity['binaries'][r] + '.exe' for r in ('ui', 'agent', 'service', 'crash_collector')}
        self.assertEqual(set(re.findall(r'"(oink[\w.-]*\.exe)"', scan)), binaries)
        self.assertIn('{ID_UI, ID_AGENT, ID_SERVICE_EXE, ID_CRASH_COLLECTOR}', ca)
        preflight = ca[ca.index('UINT __stdcall CheckProtectedState('):ca.index('UINT __stdcall CleanupMaintenance(')]
        self.assertNotIn('clients_quiescent', preflight)
        package = (ROOT / 'packaging/windows/Package.wxs').read_text()
        self.assertIn('Action="CheckQuiescence" After="BeginMsiSwitchSignal"', package)
        self.assertNotIn('MaintenanceGuard', package)

    def test_recovery_is_before_old_product_removal_and_never_inherits_user_read(self):
        package = (ROOT / 'packaging/windows/Package.wxs').read_text()
        self.assertIn('Schedule="afterInstallExecute"', package)
        self.assertIn('Action="CheckProtectedState" After="RestoreUpdateState"', package)
        self.assertIn('Action="ForgetManualRecovery" After="InstallInitialize"', package)
        self.assertIn('Action="CheckMaintenanceLock" After="ForgetManualRecovery"', package)
        self.assertIn('Sddl="O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;GRGX;;;BU)"', package)
        recovery = (ROOT / 'packaging/windows/Recovery.h').read_text() + (ROOT / 'packaging/windows/RecoveryTree.h').read_text()
        self.assertIn('FILE_FLAG_OPEN_REPARSE_POINT', recovery)
        self.assertIn('info.nNumberOfLinks == 1', recovery)
        self.assertIn('Cannot pin install ancestor', recovery)
        self.assertIn('!loose || (!approved && !question)', recovery)
