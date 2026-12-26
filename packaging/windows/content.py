"""Inspect decompiled MSI contents without installation or custom-action execution."""
import json
from pathlib import Path
import xml.etree.ElementTree as ET
import hashlib
from report_manifest import image_identity
from provenance import verify_no_builder_paths
from identity import windows_product_version
from versioning import release_version


def elements(root, name):
    return [node for node in root.iter() if node.tag.rsplit('}', 1)[-1] == name]


def verify_install_ui(tables):
    source = Path(__file__).resolve().parent
    binary = dict(tables.get('Binary', []))
    for name, asset in [('WixUI_Bmp_Dialog', 'installer-background.bmp'), ('WixUI_Bmp_Banner', 'installer-banner.bmp')]:
        if binary.get(name) != hashlib.sha256((source / asset).read_bytes()).hexdigest():
            raise RuntimeError('MSI dialog/banner must embed the reviewed artwork instead of stock or stale images')
    properties = dict(tables.get('Property', []))
    icons = dict(tables.get('Icon', []))
    expected = hashlib.sha256((Path(__file__).resolve().parents[2] /
                               'apps/oink/src-tauri/icons/icon.ico').read_bytes()).hexdigest()
    if properties.get('ARPPRODUCTICON') != 'OinkIcon.ico' or icons.get('OinkIcon.ico') != expected:
        raise RuntimeError('MSI ARP icon must embed the existing Oink app ICO')
    shortcuts = {row[0]: row for row in tables.get('Shortcut', [])}
    for name, directory, component, target in [('StartMenuEntry', 'ProgramMenuFolder', 'UserEntry', '[#UiExe]'),
                                                 ('DesktopShortcut', 'DesktopFolder', 'DesktopEntry', '[#UiExe]')]:
        row = shortcuts.get(name)
        if not row or (row[1], row[3], row[4], row[8], row[9], row[11]) != (
                directory, component, target, 'OinkIcon.ico', '0', 'INSTALLFOLDER'):
            raise RuntimeError('MSI Start menu and desktop shortcuts must own the Oink icon and target')
    desktop = next((row for row in tables.get('Component', []) if row[0] == 'DesktopEntry'), None)
    if not desktop or desktop[2] != 'DesktopFolder' or not int(desktop[3]) & 64 or desktop[4] != 'OINK_DESKTOP_SHORTCUT = "1"':
        raise RuntimeError('MSI desktop shortcut must be a transitive conditional machine component')
    if ('OINK_DESKTOP_SHORTCUT' not in properties.get('SecureCustomProperties', '').split(';') or
            'OINK_DESKTOP_SHORTCUT' in properties):
        raise RuntimeError('MSI desktop choice must transfer securely without a quiet-install default')
    remembered = [row for row in tables.get('Registry', []) if row[3] == 'DesktopShortcut']
    searches = [row for row in tables.get('RegLocator', []) if row[3] == 'DesktopShortcut']
    if (len(remembered) != 1 or remembered[0][1] != '2' or remembered[0][4:] != ['[OINK_DESKTOP_SHORTCUT]', 'InstallRoot'] or
            len(searches) != 1 or searches[0][1] != '2' or not int(searches[0][4]) & 16 or
            ['OINK_SAVED_DESKTOP', searches[0][0]] not in tables.get('AppSearch', [])):
        raise RuntimeError('MSI desktop choice must be remembered machine-wide for upgrades and repair')
    controls = {(row[0], row[1]): row for row in tables.get('Control', [])}
    dialogs = {row[0]: row for row in tables.get('Dialog', [])}
    for dialog, following in [('OinkWelcomeDlg', 'LicenseText'), ('OinkExitDlg', 'LaunchChoice')]:
        artwork = controls.get((dialog, 'Artwork'))
        if (dialog not in dialogs or dialogs[dialog][7] != 'Artwork' or not artwork or
                artwork[2] != 'Bitmap' or artwork[10] != following):
            raise RuntimeError('MSI artwork must lead the control chain so it cannot repaint over native controls')
    license_text = controls.get(('OinkWelcomeDlg', 'LicenseText'))
    if (not license_text or license_text[2] != 'ScrollableText' or int(license_text[5]) < 200 or
            int(license_text[6]) < 130 or int(license_text[7]) & 3 != 3 or
            not license_text[9].startswith('{\\rtf1') or 'GNU GENERAL PUBLIC LICENSE' not in license_text[9] or
            'Additional terms under GNU GPL' not in license_text[9]):
        raise RuntimeError('MSI license must be complete visible RTF in a readable scrollable viewport')
    row = controls.get(('OinkExitDlg', 'LaunchChoice'))
    if not row or row[2] != 'CheckBox' or row[8:10] != ['OinkLaunch', 'Launch Oink'] or properties.get('OinkLaunch') != '1':
        raise RuntimeError('MSI launch choice must default checked')
    if ['OinkExitDlg', 'LaunchChoice', 'Show', 'UILevel = 5 AND NOT Installed AND NOT REMOVE AND NOT WIX_UPGRADE_DETECTED'] not in tables.get('ControlCondition', []):
        raise RuntimeError('MSI launch choice must only appear after a successful full-UI fresh install')
    if ('OinkExitDlg', 'LoginChoice') in controls:
        raise RuntimeError('MSI login choice must precede the elevated transaction')
    desktop_control = controls.get(('OinkWelcomeDlg', 'DesktopChoice'))
    if not desktop_control or desktop_control[8:10] != ['OinkDesktop', 'Create a desktop shortcut']:
        raise RuntimeError('MSI desktop choice belongs on the welcome/license page')
    # Launch at login also enables the machine-level pre-login backend, written
    # by the elevated transaction: the choice is made before it, not at Finish.
    login_control = controls.get(('OinkWelcomeDlg', 'LoginChoice'))
    if not login_control or login_control[2] != 'CheckBox' or login_control[8:10] != ['OinkLogin', 'Start Oink when I sign in']:
        raise RuntimeError('MSI login choice belongs on the welcome/license page')
    if ('OINK_START_AT_LOGIN' not in properties.get('SecureCustomProperties', '').split(';') or
            'OINK_START_AT_LOGIN' in properties or 'OinkLogin' in properties):
        raise RuntimeError('MSI login choice must transfer securely without a quiet-install default')
    login_events = [row for row in tables.get('ControlEvent', []) if row[:2] == ['OinkWelcomeDlg', 'Install']]
    for expected in [['OinkWelcomeDlg', 'Install', '[OINK_START_AT_LOGIN]', '0', 'OinkLogin <> "1"', '3'],
                     ['OinkWelcomeDlg', 'Install', '[OINK_START_AT_LOGIN]', '1', 'OinkLogin = "1"', '4'],
                     ['OinkWelcomeDlg', 'Install', 'EndDialog', 'Return', '1', '5']]:
        if expected not in login_events:
            raise RuntimeError('MSI welcome Install must publish the login choice before returning')
    custom = {row[0]: row for row in tables.get('CustomAction', [])}
    if custom.get('EnablePrelogin', [])[1:4] != ['3137', 'InstallerCA', 'EnablePrelogin']:
        raise RuntimeError('MSI pre-login marker must be a deferred, non-impersonating, non-fatal DLL action')
    execute_rows = {row[0]: row for row in tables.get('InstallExecuteSequence', [])}
    if execute_rows.get('EnablePrelogin', ['', ''])[1] != 'OINK_START_AT_LOGIN = "1" AND NOT REMOVE':
        raise RuntimeError('MSI pre-login marker must follow only the explicit login choice')
    checks = dict(tables.get('CheckBox', []))
    if any(checks.get(name) != '1' for name in ('OinkDesktop', 'OinkLaunch', 'OinkLogin')):
        raise RuntimeError('MSI checkbox checked values must be the explicit value one')
    ui_sequence = {row[0]: int(row[2]) for row in tables.get('InstallUISequence', [])}
    order = ['AppSearch', 'DefaultDesktopChoice', 'ShowDesktopChoice', 'OinkWelcomeDlg', 'CostFinalize', 'ExecuteAction']
    if not ui_sequence.get('DefaultLoginChoice', 10**9) < ui_sequence.get('OinkWelcomeDlg', 0):
        raise RuntimeError('MSI login default must be set before the welcome page')
    if any(name not in ui_sequence for name in order) or any(
            ui_sequence[a] >= ui_sequence[b] for a, b in zip(order, order[1:])):
        raise RuntimeError('MSI desktop choice must be finalized before conditional component costing')
    actions = {row[0]: row for row in tables.get('CustomAction', [])}
    if actions.get('FinishInstall', [])[1:4] != ['1', 'InstallerCA', 'FinishInstall']:
        raise RuntimeError('MSI finish action must be immediate, impersonating client DLL code')
    for table in ('InstallExecuteSequence', 'InstallUISequence'):
        if any(row[0] == 'FinishInstall' for row in tables.get(table, [])):
            raise RuntimeError('MSI finish action must never be scheduled by an install sequence')
    event = ['OinkExitDlg', 'Finish', 'DoAction', 'FinishInstall',
             'UILevel = 5 AND NOT Installed AND NOT REMOVE AND (OinkLaunch = "1" OR OINK_START_AT_LOGIN = "1")', '1']
    if event not in tables.get('ControlEvent', []):
        raise RuntimeError('MSI finish action must be gated by the full-UI Finish button')
    events = tables.get('ControlEvent', [])
    for expected in [['OinkExitDlg', 'Finish', '[OinkFinishFailed]', '[OinkFinishFailed]', '1', '2'],
                     ['OinkExitDlg', 'Finish', 'SpawnDialog', 'OinkFinishWarningDlg', 'OinkFinishFailed = "1"', '3'],
                     ['OinkExitDlg', 'Finish', 'EndDialog', 'Return', '1', '999'],
                     ['OinkFinishWarningDlg', 'Done', 'EndDialog', 'Return', '1', '1']]:
        if expected not in events:
            raise RuntimeError('MSI Finish must refresh its result and show the owned warning before closing')
    warning = controls.get(('OinkFinishWarningDlg', 'Description'))
    if not warning or 'Open Oink from the Start menu' not in warning[9]:
        raise RuntimeError('MSI Finish failure dialog must explain how to launch and check login choices')
    default = next((row for row in tables.get('InstallUISequence', []) if row[0] == 'DefaultDesktopChoice'), None)
    if (actions.get('DefaultDesktopChoice', [])[1:4] != ['51', 'OINK_DESKTOP_SHORTCUT', '1'] or
            not default or default[1] != 'UILevel = 5 AND NOT Installed AND NOT WIX_UPGRADE_DETECTED AND NOT OINK_DESKTOP_SHORTCUT' or
            any(row[0] == 'DefaultDesktopChoice' for row in tables.get('InstallExecuteSequence', []))):
        raise RuntimeError('MSI desktop default must be full-UI fresh-install only')

    verify_user_session_ui(tables)
    verify_relaunch(tables)


def verify_relaunch(tables):
    # Issue #36: a standalone MSI reopens Oink where it ran before Setup, with no
    # Finish click. The commit-only SYSTEM action hands sessions to OinkInput.
    actions = {row[0]: row for row in tables.get('CustomAction', [])}
    execute = {row[0]: row for row in tables.get('InstallExecuteSequence', [])}
    ui = {row[0]: row for row in tables.get('InstallUISequence', [])}
    if (actions.get('RelaunchUserSessions', [])[1:4] != ['3649', 'InstallerCA', 'RelaunchUserSessions'] or
            execute.get('RelaunchUserSessions', ['', ''])[1] != 'NOT REMOVE' or 'RelaunchUserSessions' in ui or
            not int(execute['StartServices'][2]) < int(execute['RelaunchUserSessions'][2]) < int(execute['InstallFinalize'][2])):
        raise RuntimeError('MSI relaunch must be a non-fatal SYSTEM commit action after the new service starts')
    if (actions.get('NoUpgradeLaunch', [])[1:4] != ['51', 'OinkLaunch', '0'] or
            ui.get('NoUpgradeLaunch', ['', ''])[1] != 'WIX_UPGRADE_DETECTED' or 'NoUpgradeLaunch' in execute or
            not int(ui['FindRelatedProducts'][2]) < int(ui['NoUpgradeLaunch'][2]) < int(ui['ExecuteAction'][2])):
        raise RuntimeError('MSI upgrade must not offer or perform a second Finish launch')
    restart = 'UILevel = 5 AND NOT REMOVE AND WixUI_InstallMode <> "Remove" AND (Installed OR WIX_UPGRADE_DETECTED)'
    if ['OinkExitDlg', 'RestartNote', 'Show', restart] not in tables.get('ControlCondition', []):
        raise RuntimeError('MSI automatic restart notice must appear only on upgrade or repair')


def verify_user_session_ui(tables):
    actions = {row[0]: row for row in tables.get('CustomAction', [])}
    if actions.get('PrepareUserSessions', [])[1:4] != ['65', 'InstallerCA', 'PrepareUserSessions']:
        raise RuntimeError('MSI graceful Quit must be immediate impersonating execute-sequence code')
    properties = dict(tables.get('Property', []))
    if ('OINK_GRACEFUL_STOP' in properties or
            'OINK_GRACEFUL_STOP' in properties.get('SecureCustomProperties', '').split(';') or
            properties.get('MSIRESTARTMANAGERCONTROL') != 'Disable'):
        raise RuntimeError('MSI normal Quit must not require opt-in or force-close via Restart Manager')
    ui = {row[0]: row for row in tables.get('InstallUISequence', [])}
    execute = {row[0]: row for row in tables.get('InstallExecuteSequence', [])}
    stop_actions = {name for name, row in actions.items() if row[2:4] == ['InstallerCA', 'PrepareUserSessions']}
    if (any(name in ui for name in stop_actions) or
            any(row[2] == 'DoAction' and row[3] in stop_actions for row in tables.get('ControlEvent', [])) or
            not int(ui['OinkWelcomeDlg'][2]) < int(ui['ProgressDlg'][2]) < int(ui['ExecuteAction'][2]) or
            not int(ui['MaintenanceWelcomeDlg'][2]) < int(ui['ProgressDlg'][2]) or
            execute.get('PrepareUserSessions', ['', ''])[1] != 'NOT UPGRADINGPRODUCTCODE AND ($InputService = 3 OR &Product = 2 OR REMOVE~="ALL")' or
            not int(execute['CostFinalize'][2]) < int(execute['CheckInstallPath'][2]) < int(execute['PrepareUserSessions'][2]) < int(execute['InstallValidate'][2]) < int(execute['InstallInitialize'][2]) or
            any(name in ui or name in execute or name in actions for name in ('RefreshUserSessions', 'OinkRunningDlg'))):
        raise RuntimeError('MSI must request Quit only in the execute sequence, after full-UI confirmation and before files-in-use detection')


def verify_start_registration(tables, identity):
    properties = dict(tables.get('Property', []))
    actions = {row[0]: row for row in tables.get('CustomAction', [])}
    execute = {row[0]: row for row in tables.get('InstallExecuteSequence', [])}
    app_id = identity['bundle_id'] + '.ui'
    links = {row[0]: row for row in tables.get('Shortcut', [])}
    metadata = {(row[1], row[2]): row[3] for row in tables.get('MsiShortcutProperty', [])}
    if (properties.get('ALLUSERS') != '1' or 'ARPNOREMOVE' in properties or 'ARPSYSTEMCOMPONENT' in properties or
            actions.get('SetARPINSTALLLOCATION', [])[1:4] != ['51', 'ARPINSTALLLOCATION', '[INSTALLFOLDER]'] or
            execute.get('SetARPINSTALLLOCATION', ['', ''])[1] or
            not int(execute['CostFinalize'][2]) < int(execute['SetARPINSTALLLOCATION'][2]) < int(execute['RegisterProduct'][2]) or
            any(links.get(name, ['', '', '', '', ''])[4] != '[#UiExe]' or
                metadata.get((name, 'System.AppUserModel.ID')) != app_id
                for name in ('StartMenuEntry', 'DesktopShortcut'))):
        raise RuntimeError('MSI Start menu registration must map real app targets and stable identity to a removable ARP product')


FULL_UNINSTALL = 'REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE'
FINAL_UNINSTALL = FULL_UNINSTALL + ' AND NOT OinkSharedRemoval'
USER_CLEANUP = FINAL_UNINSTALL + ' AND NOT OinkWorkerRemoval'


def verify_credential_provider_unregister(tables):
    # The immutable provider binary can be gone already: the MSI embeds its
    # cleanup code and only deletes credentials in the non-fatal commit script.
    actions = {row[0]: row for row in tables.get('CustomAction', [])}
    execute = {row[0]: row for row in tables.get('InstallExecuteSequence', [])}
    row = execute.get('UnregisterCredentialProvider')
    if (actions.get('UnregisterCredentialProvider', [])[1:4] != ['3649', 'InstallerCA', 'UnregisterCredentialProvider'] or
            not row or row[1] != USER_CLEANUP or
            not int(execute['QuiesceUninstall'][2]) < int(row[2]) < int(execute['CleanupUserData'][2]) < int(execute['InstallFinalize'][2]) or
            any(r[0] == 'UnregisterCredentialProvider' for r in tables.get('InstallUISequence', []))):
        raise RuntimeError('MSI credential provider removal must be a non-fatal SYSTEM commit action on standalone uninstall')


def verify_data_cleanup(tables):
    actions = {row[0]: row for row in tables.get('CustomAction', [])}
    execute = {row[0]: row for row in tables.get('InstallExecuteSequence', [])}
    cleanups = {'RemoveLoginEntry': USER_CLEANUP, 'CleanupUserData': USER_CLEANUP, 'CleanupInstalledFiles': FINAL_UNINSTALL, 'CleanupUninstallService': FINAL_UNINSTALL, 'CleanupFirewall': FINAL_UNINSTALL}
    for action, condition in cleanups.items():
        if (actions.get(action, [])[1:4] != ['3649', 'InstallerCA', action] or
                execute.get(action, ['', ''])[1] != condition or
                not int(execute['QuiesceUninstall'][2]) < int(execute[action][2]) < int(execute['CleanupMaintenance'][2]) or
                any(row[0] == action for row in tables.get('InstallUISequence', []))):
            raise RuntimeError(f'MSI {action} must be non-fatal, SYSTEM commit-only and ordered before maintenance cleanup')
    if execute.get('Wix5SchedFirewallExceptionsInstall_X64', ['', ''])[1] != 'VersionNT >= 600 AND NOT OinkFirewallCurrent':
        raise RuntimeError('MSI must exclude existing Oink firewall rules from install rollback')
    if execute.get('Wix5SchedFirewallExceptionsUninstall_X64', ['', ''])[1] != f'VersionNT >= 600 AND NOT ({FULL_UNINSTALL})':
        raise RuntimeError('MSI firewall cleanup must use owned rule objects on standalone uninstall')
    for action in ('RemoveFiles', 'RemoveFolders'):
        if execute.get(action, ['', ''])[1] != f'NOT ({FULL_UNINSTALL})':
            raise RuntimeError(f'MSI {action} cannot traverse product paths during standalone uninstall')


def verify_registration(tables, metadata, identity):
    if metadata['version'] != release_version(identity['version'], metadata.get('source_commit'), metadata['build']):
        raise RuntimeError('MSI display version differs from the release build')
    properties = dict(tables.get('Property', []))
    numeric = windows_product_version(metadata['build'])
    if properties.get('ProductVersion') != numeric:
        raise RuntimeError('MSI numeric upgrade version differs from its release build')
    key = r'Software\Microsoft\Windows\CurrentVersion\Uninstall\[ProductCode]'
    display = [row for row in tables.get('Registry', []) if row[2] == key and row[3] == 'DisplayVersion']
    if (len(display) != 1 or display[0][1:] !=
            ['2', key, 'DisplayVersion', metadata['version'], 'InstallRoot']):
        raise RuntimeError('MSI ARP display version must contain the human release version')
    root = [row for row in tables.get('Component', []) if row[0] == 'InstallRoot']
    if len(root) != 1 or root[0][2] != 'INSTALLFOLDER' or not int(root[0][3]) & 256:
        raise RuntimeError('MSI ARP display version must use the machine-wide 64-bit component')
    sequence = {row[0]: int(row[2]) for row in tables.get('InstallExecuteSequence', [])}
    publication = ('RegisterUser', 'RegisterProduct', 'WriteRegistryValues', 'PublishFeatures', 'PublishProduct')
    ordered = ['InstallInitialize', 'RemoveRegistryValues', 'InstallExecute', 'RemoveExistingProducts',
               *publication, 'ConfigureServiceRecovery', 'StartServices', 'InstallFinalize']
    if any(name not in sequence for name in ordered) or any(
            sequence[left] >= sequence[right] for left, right in zip(ordered, ordered[1:])) or any(
            row[1] for row in tables.get('InstallExecuteSequence', [])
            if row[0] in publication):
        raise RuntimeError('MSI registration sequence would publish the new product before nested removal or overwrite ARP')
    guards = ['InstallInitialize', 'ForgetManualRecovery', 'CheckMaintenanceLock', 'ProcessComponents', 'StopServices',
              'RestoreUpdateState', 'CheckProtectedState', 'FinishUpdateState',
              'RollbackMsiSwitchSignal', 'BeginMsiSwitchSignal', 'CheckQuiescence', 'QuiesceUninstall',
              'DeleteServices', 'RemoveFiles', 'InstallFiles', 'CheckReplacedProcesses', 'FlushUpgradePayload', 'RepairServiceRegistration', 'InstallServices', 'InstallExecute',
              'RemoveExistingProducts', 'ReleaseMsiSwitchSignal', 'FinishManualRecovery', 'RelaunchUserSessions', 'InstallFinalize']
    conditions = {row[0]: row[1] for row in tables.get('InstallExecuteSequence', [])}
    expected = {action: 'NOT REMOVE~="ALL"' for action in (
        'CheckMaintenanceLock', 'RestoreUpdateState', 'CheckProtectedState', 'FinishUpdateState')}
    expected['CheckInstallPath'] = 'NOT UPGRADINGPRODUCTCODE AND NOT REMOVE~="ALL" AND &Product <> 2'
    expected.update(ClassifyRemoval=FULL_UNINSTALL, CheckQuiescence='NOT REMOVE~="ALL" AND $InputService = 3',
                    QuiesceUninstall=FINAL_UNINSTALL,
                    RepairServiceRegistration='NOT REMOVE~="ALL" AND $InputService = 3',
                    ConfigureServiceRecovery='NOT REMOVE~="ALL" AND $InputService = 3')
    expected.update({action: f'NOT ({FULL_UNINSTALL})' for action in ('StopServices', 'DeleteServices')})
    expected['RemoveRegistryValues'] = f'NOT ({USER_CLEANUP})'
    # Full uninstall leaves these rows to CleanupMaintenance and MSI's own
    # ARP unpublishing. A new namespace would otherwise survive cleanup.
    owned_registry = {identity['windows']['registry_key'].casefold(), key.casefold()}
    if any(row[1] != '2' or row[2].casefold() not in owned_registry for row in tables.get('Registry', [])):
        raise RuntimeError('MSI registry row is outside the standalone uninstall inventory')
    if tables.get('RemoveRegistry') != [['RemoveUninstallIntentOnInstall', '2', identity['windows']['registry_key'],
                                         'UninstallProductCode', 'InstallRoot']]:
        raise RuntimeError('MSI install and repair must transactionally clear only the standalone uninstall intent')
    intent = ('ForgetUninstallIntent', 'RecordUninstallIntent')
    if (any(conditions.get(action) != USER_CLEANUP for action in intent) or
            not sequence['CheckQuiescence'] < sequence.get(intent[0], 0) < sequence.get(intent[1], 0) < sequence['QuiesceUninstall']):
        raise RuntimeError('MSI must schedule intent rollback and persist the uninstall intent before stopping Oink')
    removal = {
        'BindRemovalRecovery': ('65', 'BindRemovalRecovery'),
        'ForgetRemovalRecovery': ('3393', 'RetireManualRecovery'),
        'PrepareRemovalRecovery': ('3137', 'PrepareRemovalRecovery'),
        'FinishRemovalRecovery': ('65', 'FinishRemovalRecovery'),
    }
    if (any(conditions.get(action) != USER_CLEANUP for action in removal) or
            not sequence['ClassifyRemoval'] < sequence.get('BindRemovalRecovery', 0) < sequence['InstallInitialize'] or
            not sequence[intent[1]] < sequence.get('ForgetRemovalRecovery', 0) <
            sequence.get('PrepareRemovalRecovery', 0) < sequence['QuiesceUninstall'] or
            not sequence['InstallFinalize'] < sequence.get('FinishRemovalRecovery', 0)):
        raise RuntimeError('MSI must stage uninstall recovery before stopping Oink and retire only after InstallFinalize')
    switch_actions = {
        'RollbackMsiSwitchSignal': ('3393', 'ReleaseMsiSwitchSignal'),
        'BeginMsiSwitchSignal': ('3073', 'BeginMsiSwitchSignal'),
        'CheckReplacedProcesses': ('3073', 'CheckReplacedProcesses'),
        'FlushUpgradePayload': ('3073', 'FlushUpgradePayload'),
        'ReleaseMsiSwitchSignal': ('3649', 'ReleaseMsiSwitchSignal'),
    }
    expected.update({action: 'WIX_UPGRADE_DETECTED AND NOT REMOVE~="ALL" AND $InputService = 3'
                     for action in (*switch_actions, 'ForgetManualRecovery', 'FinishManualRecovery')})
    if (any(name not in sequence for name in guards) or any(
            sequence[left] >= sequence[right] for left, right in zip(guards, guards[1:])) or any(
            conditions.get(action) != condition for action, condition in expected.items()) or
            not sequence['InstallValidate'] < sequence['ClassifyRemoval'] < sequence['InstallInitialize']):
        raise RuntimeError('MSI replacement gates and non-fatal uninstall quiescence must run at their respective service checkpoints')
    actions = {row[0]: row for row in tables.get('CustomAction', [])}
    if any(actions.get(action, [])[1:4] != [mode, 'InstallerCA', entry]
           for action, (mode, entry) in removal.items()):
        raise RuntimeError('MSI uninstall recovery privilege or failure behavior changed')
    if any(actions.get(action, [])[1:4] != [mode, 'InstallerCA', 'UninstallIntent']
           for action, mode in zip(intent, ('3393', '3137'))):
        raise RuntimeError('MSI standalone uninstall intent must be non-fatal and SYSTEM-owned in both directions')
    if any(actions.get(action, [])[1:4] != [mode, 'InstallerCA', entry]
           for action, (mode, entry) in switch_actions.items()):
        raise RuntimeError('MSI startup signal must start as SYSTEM and release at commit or rollback')
    if actions.get('CheckMaintenanceLock', [])[1:4] != ['3073', 'InstallerCA', 'CheckMaintenanceLock']:
        raise RuntimeError('MSI must arm manual upgrade recovery as SYSTEM before registering components')
    if any(actions.get(action, [])[1:4] != [mode, 'InstallerCA', 'RetireManualRecovery']
           for action, mode in (('ForgetManualRecovery', '3393'), ('FinishManualRecovery', '3649'))):
        raise RuntimeError('MSI manual upgrade recovery must retire through SYSTEM rollback and commit')
    if any(actions.get(action, [])[1:4] != [mode, 'InstallerCA', 'RestoreUpdateState']
           for action, mode in (('RestoreUpdateState', '3393'), ('FinishUpdateState', '3649'))):
        raise RuntimeError('MSI must restore archived updates on rollback and retire their tasks only at commit')
    if actions.get('RepairServiceRegistration', [])[1:4] != ['3073', 'InstallerCA', 'RepairServiceRegistration']:
        raise RuntimeError('Only the elevated service installation may replace an owned broken registration')
    if actions.get('ConfigureServiceRecovery', [])[1:4] != ['3073', 'InstallerCA', 'ConfigureServiceRecovery']:
        raise RuntimeError('MSI service recovery configuration must run as SYSTEM before StartServices')
    cleanup = [row for row in tables.get('CustomAction', []) if row[0] == 'CleanupMaintenance']
    maintenance = [row for row in tables.get('Component', []) if row[0] == 'MaintenanceRoot']
    if (len(cleanup) != 1 or int(cleanup[0][1]) != 3649 or cleanup[0][2:4] != ['InstallerCA', 'CleanupMaintenance'] or
            len(maintenance) != 1 or int(maintenance[0][3]) & 16 or
            conditions.get('CleanupMaintenance') != USER_CLEANUP or
            not sequence.get('StartServices', 0) < sequence.get('CleanupMaintenance', 0) < sequence['InstallFinalize']):
        raise RuntimeError('MSI must clean maintenance non-fatally only on committed standalone full uninstall, after service restart')
    verify_start_registration(tables, identity)
    verify_data_cleanup(tables)
    upgrade = identity['windows']['upgrade_code'].upper()
    ranges = {row[6]: row for row in tables.get('Upgrade', [])}
    older, newer = ranges.get('WIX_UPGRADE_DETECTED'), ranges.get('WIX_DOWNGRADE_DETECTED')
    if (not older or not newer or any(row[0].strip('{}').upper() != upgrade for row in (older, newer)) or
            older[1] or older[2] != numeric or int(older[4]) & (2 | 512) or
            newer[1] != numeric or newer[2] or not int(newer[4]) & 2):
        raise RuntimeError('MSI major upgrade ranges must compare the numeric release build')


def verify_msi(manifest, extracted, identity, tables):
    root = ET.parse(manifest).getroot()
    files = elements(root, 'File')
    names = {node.get('Name'): node for node in files}
    expected = {identity['binaries'][role] + '.exe' for role in
                ('ui', 'agent', 'service', 'update_worker', 'crash_collector')}
    actual = {name for name in names if name and name.lower().endswith('.exe')}
    if actual != expected:
        raise RuntimeError('MSI executable inventory differs from the five product roles')
    components = []
    if "OinkPasteMenu.dll" not in names:
        raise RuntimeError("Paste as File state handler DLL missing from MSI")
    for name in sorted(expected | {"OinkPasteMenu.dll"}):
        path = extracted / 'File' / names[name].get('Id')
        if not path.is_file() or path.read_bytes()[:2] != b'MZ':
            raise RuntimeError('MSI payload executable is missing or invalid')
        image_identity(path)  # Require actual x64 CodeView identity for every role.
        verify_no_builder_paths(path)
        components.append({'path': name, 'sha256': hashlib.sha256(path.read_bytes()).hexdigest()})
    provider_name = 'OinkCredentialProvider.dll'
    if provider_name not in names:
        raise RuntimeError('MSI Credential Provider DLL missing')
    provider = extracted / 'File' / names[provider_name].get('Id')
    image_identity(provider)
    verify_no_builder_paths(provider)
    components.append({'path': provider_name, 'sha256': hashlib.sha256(provider.read_bytes()).hexdigest()})
    service = elements(root, 'ServiceInstall')
    if len(service) != 1 or service[0].get('Name') != identity['windows']['service_name'] or service[0].get('Account') != 'LocalSystem' or service[0].get('Start') != 'auto':
        raise RuntimeError('MSI must install one automatic LocalSystem OinkInput service')
    rules = elements(root, 'FirewallException')
    if len(rules) != 2 or {rule.get('Protocol') for rule in rules} != {'udp', 'tcp'}:
        raise RuntimeError('MSI must contain exactly the UDP and TCP firewall rules')
    ui_id = names[identity['binaries']['ui'] + '.exe'].get('Id')
    for rule in rules:
        # WiX's decompiler emits the resolved formatted Program field, rather
        # than the authoring-time File shortcut.
        if (rule.get('Program') != f'[#{ui_id}]' or rule.get('Profile') != 'all' or
                rule.get('Scope') != 'any' or rule.get('Outbound', 'no') != 'no'):
            raise RuntimeError('MSI firewall rules must target oink.exe on all profiles')
        if rule.get('Protocol') == 'tcp' and (rule.get('Name') != 'Oink - Bulk transfer (TCP)' or
                rule.get('Description') != 'Oink - Bulk transfer (TCP)'):
            raise RuntimeError('MSI TCP rule is not the bulk-transfer rule')
    permissions = tables.get('MsiLockPermissionsEx', [])
    folders = tables.get('CreateFolder', [])
    expected = {
        ('INSTALLFOLDER', 'CreateFolder', 'O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)', ''),
        ('MAINTENANCEFOLDER', 'CreateFolder', 'O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;GRGX;;;BU)', ''),
        ('InputServiceInstall', 'ServiceInstall',
         'D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)', ''),
    }
    if (len(permissions) != len(expected) or {tuple(row[1:]) for row in permissions} != expected or
            len(folders) != 2 or {tuple(row) for row in folders} !=
            {('INSTALLFOLDER', 'InstallRoot'), ('MAINTENANCEFOLDER', 'MaintenanceRoot')}):
        raise RuntimeError('MSI protected installation/maintenance ACLs missing')
    if not any('WEBVIEW2RUNTIME' in node.get('Condition', '') for node in elements(root, 'Launch')):
        raise RuntimeError('MSI WebView2 prerequisite check missing')
    for name in (identity['windows']['receipt'], identity['metadata_file']):
        if name not in names:
            raise RuntimeError('MSI build metadata missing')
        record = json.loads((extracted / 'File' / names[name].get('Id')).read_text())
        if len(record['source_tree_sha256']) != 64:
            raise RuntimeError('MSI build provenance mismatch')
    if 'report-manifest.json' not in names:
        raise RuntimeError('MSI crash report manifest missing')
    report = json.loads((extracted / 'File' / names['report-manifest.json'].get('Id')).read_text())
    ui = extracted / 'File' / ui_id
    cli = extracted / 'File' / names[identity['binaries']['agent'] + '.exe'].get('Id')
    expected = [{'slot': slot, **image_identity(image)} for slot, image in
                [('agent', ui), ('agent', cli), ('ui_rust', ui)]]
    if report['source_tree_sha256'] != record['source_tree_sha256'] or report['images'] != expected:
        raise RuntimeError('MSI crash report manifest differs from shipped images')
    verify_registration(tables, record, identity)
    verify_install_ui(tables)
    return components
