// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, waitFor, within } from '@testing-library/react';
import { OinkProvider, Toaster, toast } from 'oink-ui';
import { agent } from '../api/store';
import type { DiagnosticRecorderStatus, Overview } from '../api/types';
import { ApiFailure, api as backend, shell } from '../api/client';
import type { AutoUnlockStatus } from '../api/client';
import { setLanguage, tr } from '../i18n';
import { flushDragCommits } from './dragCommit';
import type { DeviceCardsView } from '../api/cards';
import { SettingsPage, type PermState } from './SettingsPage';
import { DEFAULT_PREFS, type PermissionId, type PrefsApi } from './prefs';
import { sectionsFor, searchSections } from './schema';
import { createLayoutProfilesFixture } from '../api/layoutProfiles.fixture';
import type { UpdateStatus } from '../api/update';
beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  HTMLElement.prototype.scrollTo = () => {};
  HTMLElement.prototype.scrollIntoView = () => {};
});
afterEach(() => { toast.dismiss(); cleanup(); vi.restoreAllMocks(); agent.adopt('overview', null); agent.adopt('receivedFiles',null); agent.adopt('diagnostics', null); });
const prefs = { prefs: DEFAULT_PREFS, set() {}, canEdit: () => true } as unknown as PrefsApi;
const perms: Record<PermissionId, PermState> = { accessibility: 'granted', input: 'granted', network: 'not_required', files: 'granted', audio: 'granted' };
const view = (platform: 'mac' | 'win' = 'mac', query = '') => <OinkProvider defaultMotion="reduced"><SettingsPage open platform={platform} api={prefs} capsIme={false} query={query} jump={null} onActive={() => {}} version="test" upgrade={{available:false,next:''}} perms={perms} onGrant={() => {}} onLog={() => {}} onAbout={() => {}} onBlocklist={() => {}}/><Toaster/></OinkProvider>;
const usage = (total: number) => ({ categories: [], total_bytes: total, incomplete: true });

it.each(['en', 'zh-Hans', 'zh-Hant', 'ja', 'ko', 'pt-BR'] as const)('shows cached files without an incomplete note or an open-folder button in %s', async language => {
  setLanguage(language);
  agent.adopt('overview', { this_device: { id: 'self' } } as unknown as Overview);
  vi.spyOn(backend, 'cacheUsage').mockResolvedValue([{ device: 'self', usage: usage(2000) }]);
  const clear = vi.spyOn(backend, 'clearCache').mockResolvedValue({ device: 'self', result: { removed_bytes: 1000, kept_bytes: 1000, usage: usage(1000) } });
  const { container } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="cache"]')!;
  await waitFor(() => expect(row.textContent).toContain(language === 'pt-BR' ? '2,0 KB' : '2.0 KB'));
  expect(within(row).getAllByRole('button')).toHaveLength(1);
  expect(row.textContent).not.toMatch(/incomplete|统计未完成|集計|집계/);
  fireEvent.click(within(row).getByRole('button'));
  await waitFor(() => expect(clear).toHaveBeenCalledOnce());
  const kept = { en: 'Kept 1.0 KB', 'zh-Hans': '保留 1.0 KB', 'zh-Hant': '已保留 1.0 KB', ja: '1.0 KB', ko: '1.0 KB', 'pt-BR': '1,0 KB mantidos' }[language];
  await waitFor(() => expect(row.querySelector('.ok-row__desc')?.textContent).toContain(kept));
  expect(row.textContent).not.toMatch(/incomplete|统计未完成|集計|집계/);
});

it.each([
  ['en', 'Automatically check for updates', 'Checks for new versions in the background and lets you know when one is available.'],
  ['zh-Hans', '自动检查更新', '在后台定时检查新版本并提示升级'],
] as const)('titles the update row by its switch in %s', (language, title, description) => {
  setLanguage(language);
  const status = { current_build: 1, version: '1', checks_enabled: true, phase: 'idle', candidate: null, checked_at: null, next_check: null, deferred_until: null, blockers: [], progress: null, error: null, scope: 'user', can_change_policy: true } as const;
  agent.adopt('update', status as unknown as UpdateStatus);
  const { container, rerender } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="updates"]')!;
  expect(row.querySelector('.ok-row__label')?.textContent).toBe(title);
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe(description);
  expect(row.classList.contains('ok-row--fill')).toBe(false);
  expect(within(row).getByRole('switch', { name: title }).closest('.ok-row__text')).toBeNull();
  expect(row.querySelector('label:not(.ok-switch)')).toBeNull();
  agent.adopt('update', { ...status, phase: 'disabled' } as unknown as UpdateStatus);
  rerender(view());
  expect(within(row).queryByRole('switch')).toBeNull();
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe(language === 'en' ? 'Download and install updates manually for this version.' : '此版本需要手动下载并安装更新。');
  agent.adopt('update', null);
});

it.each([['en', 'Software updates'], ['en', 'background'], ['zh-Hans', '软件更新'], ['ja', 'ソフトウェアアップデート'], ['ko', '소프트웨어 업데이트']] as const)('finds the update row by %s keyword %s', (language, query) => {
  setLanguage(language);
  const found = searchSections('mac', query).get('general');
  expect(found === 'all' || found?.has('updates')).toBe(true);
});

it('keeps the per-screen pointer speeds collapsed until the panel is opened', () => {
  setLanguage('en');
  const { container } = render(view());
  const panel = container.querySelector<HTMLElement>('[data-item="screenPointerGains"]')!;
  const head = within(panel).getByRole('button', { name: /Remote pointer speed per screen/ });
  expect(head.getAttribute('aria-expanded')).toBe('false');
  fireEvent.click(head);
  expect(head.getAttribute('aria-expanded')).toBe('true');
  expect(within(panel).getByRole('region').textContent).toContain('Unavailable');
});

it.each(['en', 'zh-Hans', 'zh-Hant', 'ja', 'ko', 'pt-BR'] as const)('shows unavailable diagnostics inline without advertising recording in %s', language => {
  setLanguage(language);
  agent.adopt('diagnostics', {
    enabled: false, configured_enabled: true, recovering: false, suspended: false,
    unavailable: { reason: 'full', operation: 'write', location: 'Logs/Diagnostics/buffer', code: 28 },
  } as DiagnosticRecorderStatus);
  const { container } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="diagnostics"]')!;
  expect(row.textContent).toContain('Logs/Diagnostics/buffer (28)');
  if (language === 'zh-Hans') expect(row.textContent).toContain('诊断记录暂不可用 · 存储空间不足');
  if (language === 'en') expect(row.textContent).toContain('Diagnostic recording is temporarily unavailable · Not enough storage space');
  const toggle = within(row).getByRole('switch', { checked: false });
  expect(toggle.matches(':disabled')).toBe(true);
  const bundle = container.querySelector<HTMLElement>('[data-item="bundle"]')!;
  expect(within(bundle).getAllByRole('button').every(button => button.matches(':disabled'))).toBe(true);
  expect(within(document.body).getAllByText(tr('诊断记录暂不可用'), { exact: false })).toHaveLength(1);
  expect(row.textContent).toContain(tr('诊断记录暂不可用'));
});

it.each([['saves', true], ['fails to save', false]] as const)('offers to open the diagnostics folder when it %s', async (_, ok) => {
  setLanguage('en');
  const open = vi.spyOn(shell, 'openDiagnosticsFolder').mockResolvedValue();
  const save = vi.spyOn(backend, 'exportDiagnostics');
  if (ok) save.mockResolvedValue({ path: 'bundle.zip', bytes: 1, cutoff_complete: true, included_device_count: 2, missing_device_count: 0 });
  else save.mockRejectedValue(new Error('failed'));
  const { container } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="bundle"]')!;
  expect(within(row).getByRole('button', { name: 'Open' }).querySelector('.ok-icon')).not.toBeNull();
  fireEvent.click(within(row).getByRole('button', { name: 'Save' }));
  fireEvent.click(await within(document.body).findByRole('menuitem', { name: 'Last 30 minutes' }));
  const title = await within(document.body).findByText(ok ? 'Diagnostics saved' : 'Could not save diagnostics');
  const item = title.closest<HTMLElement>('.ok-toast')!;
  fireEvent.click(within(item).getByRole('button', { name: 'Open' }));
  expect(open).toHaveBeenCalledOnce();
});

describe('Layout section', () => {
  const self = 'a'.repeat(64);
  const arrangement = (availability: 'ready' | 'unsupported' | 'unavailable') => {
    const devices = createLayoutProfilesFixture().state().devices.map(d => d.device === self ? { ...d, availability } : d);
    const fixture = createLayoutProfilesFixture({ devices });
    agent.adopt('overview', { this_device: { id: self } } as unknown as Overview);
    agent.adopt('layoutProfiles', fixture.state());
    return fixture;
  };
  afterEach(() => agent.adopt('layoutProfiles', null));

  it('sits directly below Appearance', () => {
    setLanguage('en');
    const { container } = render(view());
    const ids = Array.from(container.querySelectorAll<HTMLElement>('[data-section]'), s => s.dataset.section);
    expect(ids.slice(0, 3)).toEqual(['general', 'appearance', 'layout']);
    const section = container.querySelector<HTMLElement>('[data-section="layout"]')!;
    expect(within(section).getByRole('heading', { level: 2 }).textContent).toBe('Layout');
    expect(Array.from(section.querySelectorAll<HTMLElement>('[data-item]'), i => i.dataset.item)).toEqual(['manageLayouts', 'syncSystemArrangement', 'cornerBlock', 'crossingResistance', 'pointerGain', 'screenPointerGains']);
    const input = container.querySelector<HTMLElement>('[data-section="input"]')!;
    expect(input.querySelector('[data-item="pointerGain"], [data-item="screenPointerGains"]')).toBeNull();
  });

  it('turns system arrangement sync on for this device with its preference token', async () => {
    setLanguage('en');
    const fixture = createLayoutProfilesFixture({ devices: createLayoutProfilesFixture().state().devices.map(d => ({ ...d, sync_system_arrangement: false })) });
    agent.adopt('overview', { this_device: { id: self } } as unknown as Overview);
    agent.adopt('layoutProfiles', fixture.state());
    const set = vi.spyOn(backend, 'setSyncSystemArrangement').mockImplementation(request => fixture.api.setSyncSystemArrangement(request));
    const { container } = render(view());
    const row = container.querySelector<HTMLElement>('[data-item="syncSystemArrangement"]')!;
    expect(row.querySelector('.ok-row__desc')?.textContent).toBe('When this device has more than one display, changes on the layout page also apply to the system display arrangement');
    expect(row.querySelector('.ok-row__label')?.textContent).toBe("Allow changing this computer's display arrangement");
    const toggle = within(row).getByRole('switch', { name: "Allow changing this computer's display arrangement" }) as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    expect(toggle.disabled).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle.checked).toBe(true));
    expect(set).toHaveBeenCalledWith(expect.objectContaining({ device: self, enabled: true, expected_preference_token: `preference:${self}:1` }));
  });

  it('hides the switch where the owner cannot write the arrangement and disables it while unavailable', () => {
    setLanguage('en');
    arrangement('unsupported');
    const { container, unmount } = render(view());
    expect(container.querySelector('[data-item="syncSystemArrangement"]')).toBeNull();
    expect(container.querySelector('[data-item="manageLayouts"]')).not.toBeNull();
    unmount();
    arrangement('unavailable');
    const again = render(view()).container.querySelector<HTMLElement>('[data-item="syncSystemArrangement"]')!;
    expect((within(again).getByRole('switch') as HTMLInputElement).disabled).toBe(true);
  });

  it.each([['zh-Hans', '允许修改本机系统屏幕排列'], ['en', "Allow changing this computer's display arrangement"], ['ja', 'このコンピュータのディスプレイ配置の変更を許可'], ['ko', '이 컴퓨터의 디스플레이 정렬 변경 허용']] as const)('names the arrangement permission row in %s', (language, label) => {
    setLanguage(language);
    arrangement('ready');
    const { container } = render(view());
    expect(container.querySelector('[data-item="syncSystemArrangement"] .ok-row__label')?.textContent).toBe(label);
  });

  // The setting's former name stays a search alias.
  it.each([['zh-Hans', '同步调整系统屏幕排列'], ['en', 'Sync system display arrangement'], ['ja', 'システムのディスプレイ配置を同期'], ['ko', '시스템 디스플레이 정렬 동기화']] as const)('finds the permission row by its former %s name', (language, query) => {
    setLanguage(language);
    expect(searchSections('mac', query).get('layout')).toEqual(new Set(['syncSystemArrangement']));
  });

  it.each([['en', 'system display arrangement'], ['zh-Hans', '系统设置'], ['ja', 'ディスプレイ'], ['ko', '레이아웃']] as const)('finds the Layout rows by %s keyword %s', (language, query) => {
    setLanguage(language);
    expect(searchSections('mac', query).get('layout')).toBeDefined();
  });
});

it.each(['en','zh-Hans','zh-Hant','ja','ko','pt-BR'] as const)('received files have one folder action with an icon and received-time policy in %s',async language=>{
  setLanguage(language);
  vi.spyOn(backend,'receivedFilesUsage').mockResolvedValue({materialized_bytes:2000,incomplete:false,time_basis:'received',cleanup:'never'});
  const open=vi.spyOn(backend,'openReceivedFiles').mockResolvedValue(null);
  vi.spyOn(backend,'cacheUsage').mockResolvedValue([]);
  const {container}=render(view());
  const row=container.querySelector<HTMLElement>('[data-item="receivedFiles"]')!;
  await waitFor(()=>expect(row.textContent).toContain(language === 'pt-BR' ? '2,0 KB' : '2.0 KB'));
  const buttons=within(row).getAllByRole('button');expect(buttons).toHaveLength(1);
  expect(buttons[0].querySelector('svg')).not.toBeNull();
  fireEvent.click(buttons[0]);
  await waitFor(()=>expect(open).toHaveBeenCalledTimes(1));
  const policy=container.querySelector<HTMLElement>('[data-item="receivedCleanup"]')!;
  expect(policy).not.toBeNull();
  expect(row.compareDocumentPosition(policy)&Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(policy.compareDocumentPosition(container.querySelector('[data-item="cache"]')!)&Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

it.each([['received','收到 7 天后'],['last_used','7 天未使用']] as const)('received cleanup uses %s age and persists an explicit local choice',async(basis,label)=>{
  setLanguage('zh-Hans');
  const state={materialized_bytes:0,incomplete:false,time_basis:basis,cleanup:'never' as const};
  const usage=vi.spyOn(backend,'receivedFilesUsage').mockResolvedValue(state);
  const save=vi.spyOn(backend,'setReceivedFilesCleanup').mockImplementation(async cleanup=>{usage.mockResolvedValue({...state,cleanup});return null;});
  vi.spyOn(backend,'cacheUsage').mockResolvedValue([]);
  const {container}=render(view());
  const row=container.querySelector<HTMLElement>('[data-item="receivedCleanup"]')!;
  const select=within(row).getByRole('combobox');
  await waitFor(()=>expect((select as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(select);
  fireEvent.click(await within(document.body).findByRole('option',{name:label}));
  await waitFor(()=>expect(save).toHaveBeenCalledWith('days7'));
  await waitFor(()=>expect(select.textContent).toContain(label));
});
it.each([['en','received files'],['zh-Hans','收到'],['ja','受信'],['ko','받은']] as const)('received rows are searchable in %s', (language,query)=>{
 setLanguage(language);const found=searchSections('mac',query).get('clipboard');expect(found==='all'||found?.has('receivedFiles')).toBe(true);
});

it('uses a standard microphone row with secondary copy and a stable anchor', async () => {
  setLanguage('zh-Hans');
  vi.spyOn(backend, 'microphonePluginStatus').mockResolvedValue({state:'not_installed',operation:'idle',input_loaded:false,error_kind:null,last_operation_succeeded:null,last_operation:null});
  const { container } = render(view());
  const row = container.querySelector<HTMLElement>('[data-item="virtualMicrophone"]')!;
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe('安装后，在应用中选择 Oink Microphone，即可使用其他设备共享的麦克风');
  expect(row.id).toBe('settings-virtual-microphone');
  expect(row.classList.contains('ok-row--stack')).toBe(false);
  await waitFor(() => expect(within(row).getByRole('button', {name:'安装'}).hasAttribute('disabled')).toBe(false));
});

it.each(['zh-Hans','zh-Hant','en','ja','ko','pt-BR'] as const)('places the default-on DS_Store switch last in macOS Clipboard in %s', language => {
  setLanguage(language);
  const {container} = render(view());
  const section = container.querySelector('[data-section="clipboard"]')!;
  const rows = section.querySelectorAll('[data-item]');
  const row = rows[rows.length - 1];
  expect(row.getAttribute('data-item')).toBe('removeDsStore');
  expect((within(row as HTMLElement).getByRole('switch') as HTMLInputElement).checked).toBe(true);
  expect(row.textContent).toContain('.DS_Store');
  expect(sectionsFor('win').find(section=>section.id==='clipboard')!.items.some(item=>item.id==='removeDsStore')).toBe(false);
  expect(searchSections('win','.DS_Store').get('clipboard')).toBeUndefined();
});

it('does not render the DS_Store switch on Windows',()=>{
  setLanguage('zh-Hans');
  const {container}=render(view('win'));
  expect(container.querySelector('[data-item="removeDsStore"]')).toBeNull();
});

it.each([['zh-Hans','释放磁盘空间。仍在原设备上的文件可以再次下载，其他文件会被删除'],['en','Frees disk space. Files still on the original device can be downloaded again; others are deleted'],['ja','ディスク容量を空けます。元のデバイスにあるファイルは再ダウンロードでき、それ以外は削除されます'],['ko','디스크 공간을 확보합니다. 원래 기기에 있는 파일은 다시 내려받을 수 있고, 나머지는 삭제됩니다']] as const)('describes received cleanup accurately in %s', (language,copy)=>{
 setLanguage(language);const {container}=render(view());
 expect(container.querySelector('[data-item="receivedCleanup"]')?.textContent).toContain(copy);
});

it.each(['mac','win'] as const)('places the enabled wheel-lines switch directly below reverse-wheel on %s', platform => {
  setLanguage('zh-Hans');
  const {container}=render(view(platform));
  const input=container.querySelector<HTMLElement>('[data-section="input"]')!;
  const ids=Array.from(input.querySelectorAll<HTMLElement>('[data-item]'),n=>n.dataset.item);
  expect(ids[ids.indexOf('scrollInvert')+1]).toBe('forwardWheelByLines');
  const row=input.querySelector<HTMLElement>('[data-item="forwardWheelByLines"]')!;
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe('开启时，被控机一次滚动的行数与本机一致；关闭时，受被控机自身滚动设置影响。如部分应用滚动出现异常，请关闭此开关。');
  const toggle=within(row).getByRole('switch',{name:'按行转发滚轮事件'}) as HTMLInputElement;
  expect(toggle.checked).toBe(true);
});

it.each([
  ['en','Forward mouse wheel events by lines'],
  ['ja','マウスホイールイベントを行単位で転送'],
  ['ko','마우스 휠 이벤트를 줄 단위로 전달'],
] as const)('translates the wheel-lines row in %s', (language,label) => {
  setLanguage(language);
  const {container}=render(view());
  const row=container.querySelector<HTMLElement>('[data-item="forwardWheelByLines"]')!;
  expect(within(row).getByRole('switch',{name:label})).toBeTruthy();
  expect(row.querySelector('.ok-row__desc')?.textContent).not.toContain('开启时');
});


it.each(['mac', 'win'] as const)('renders the window shortcut off and recovery shortcut read-only on %s', platform => {
  setLanguage('en');
  agent.adopt('input', { keyboard_release_keys: ['Ctrl', 'Alt', 'Shift', 'U'], hotkeys: [] } as unknown as import('../api/types').InputSettings);
  const update = vi.spyOn(prefs, 'set');
  const { container } = render(view(platform));
  const windowRow = container.querySelector<HTMLElement>('[data-item="sc-openWindow"]')!;
  expect(windowRow.textContent).toContain('Open the Oink window');
  expect(windowRow.textContent).toContain('Open or bring up the Oink window on this device');
  const toggle = within(windowRow).getByRole('switch');
  expect((toggle as HTMLInputElement).checked).toBe(false);
  expect(toggle.hasAttribute('disabled')).toBe(false);
  fireEvent.click(toggle);
  expect(update).toHaveBeenCalledWith('shortcuts', expect.objectContaining({openWindow: {on: true, keys: 'Control+Alt+A'}}));
  update.mockClear();
  const release = container.querySelector<HTMLElement>('[data-item="sc-keyboardRelease"]')!;
  expect(release.textContent).toContain("Re-enable this device's keyboard and mouse");
  expect(release.textContent).toContain('When the keyboard or mouse is disabled, hold for 1 second to re-enable it');
  expect([...release.querySelectorAll('kbd')].map(key => key.textContent)).toEqual(platform === 'mac' ? ['⌃', '⌥', '⇧', 'U'] : ['Ctrl', 'Alt', 'Shift', 'U']);
  const recoveryToggle = within(release).getByRole('switch');
  expect((recoveryToggle as HTMLInputElement).checked).toBe(true);
  expect(recoveryToggle.hasAttribute('disabled')).toBe(true);
  const recorder = within(release).getByRole('button');
  expect(recorder.getAttribute('aria-disabled')).toBe('true');
  fireEvent.click(recoveryToggle);
  fireEvent.click(recorder);
  fireEvent.keyDown(recorder, {key: 'Enter'});
  fireEvent.keyDown(recorder, {key: 'W', code: 'KeyW', ctrlKey: true});
  expect(recorder.getAttribute('aria-pressed')).toBe('false');
  expect(update).not.toHaveBeenCalled();
  agent.adopt('input', null);
});

it.each([
  ['en', 'window', 'sc-openWindow'], ['en', 're-enable', 'sc-keyboardRelease'],
  ['zh-Hans', '主界面', 'sc-openWindow'], ['zh-Hans', '解除', 'sc-keyboardRelease'],
  ['ja', 'ウィンドウ', 'sc-openWindow'], ['ja', '無効', 'sc-keyboardRelease'],
  ['ko', '창', 'sc-openWindow'], ['ko', '비활성화', 'sc-keyboardRelease'],
] as const)('finds %s %s in shortcuts', (language, query, id) => {
  setLanguage(language);
  const results = searchSections('mac', query).get('shortcuts');
  expect(results === 'all' || results?.has(id)).toBe(true);
});


it('uses the backend recovery chord directly', () => {
  setLanguage('en');
  agent.adopt('input', {keyboard_release_keys:['Ctrl','Shift','F8'],hotkeys:[]} as unknown as import('../api/types').InputSettings);
  const {container}=render(view());
  const row=container.querySelector('[data-item="sc-keyboardRelease"]')!;
  expect([...row.querySelectorAll('kbd')].map(key=>key.textContent)).toEqual(['⌃','⇧','F8']);
  agent.adopt('input',null);
});

it('shows the hidden-display policy only on Windows as a disabled child when arrangement sync is off', () => {
  setLanguage('zh-Hans');
  const self = 'a'.repeat(64);
  const fixture = createLayoutProfilesFixture();
  const state = fixture.state();
  state.devices.find(d => d.device === self)!.sync_system_arrangement = false;
  agent.adopt('overview', { this_device: { id: self } } as unknown as Overview);
  agent.adopt('layoutProfiles', state);
  const { container, unmount } = render(view('win'));
  const row = container.querySelector<HTMLElement>('[data-item="disableHiddenDisplays"]')!;
  expect(row).not.toBeNull();
  expect(row.dataset.parent).toBe('syncSystemArrangement');
  expect(row.querySelector('.ok-row__label')?.textContent).toBe('在系统中禁用隐藏的屏幕');
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe('隐藏屏幕会同时在系统设置中禁用它，每台设备最后一块屏幕不会被禁用');
  const toggle = within(row).getByRole('switch') as HTMLInputElement;
  expect(toggle.checked).toBe(false);
  expect(toggle.disabled).toBe(true);
  unmount();
  expect(render(view('mac')).container.querySelector('[data-item="disableHiddenDisplays"]')).toBeNull();
  agent.adopt('layoutProfiles', null);
});

it.each([
  ['en', 'Disable hidden displays in the system'],
  ['ja', '非表示のディスプレイをシステムで無効にする'],
  ['ko', '숨긴 디스플레이를 시스템에서 비활성화'],
] as const)('saves the Windows child policy through its owner in %s', async (language, label) => {
  setLanguage(language);
  const self = 'a'.repeat(64);
  const fixture = createLayoutProfilesFixture();
  agent.adopt('overview', { this_device: { id: self } } as unknown as Overview);
  agent.adopt('layoutProfiles', fixture.state());
  const save = vi.spyOn(backend, 'setDisableHiddenDisplays').mockImplementation(request => fixture.api.setDisableHiddenDisplays(request));
  const { container } = render(view('win'));
  const row = container.querySelector<HTMLElement>('[data-item="disableHiddenDisplays"]')!;
  const toggle = within(row).getByRole('switch', { name: label }) as HTMLInputElement;
  expect(toggle.checked).toBe(false);
  expect(toggle.disabled).toBe(false);
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.checked).toBe(true));
  expect(save).toHaveBeenCalledWith(expect.objectContaining({ device: self, enabled: true, expected_preference_token: `preference:${self}:1` }));
  agent.adopt('layoutProfiles', null);
});

it('loads local auto unlock state and keeps a categorized failure visible until password changes', async () => {
  setLanguage('zh-Hans');
  let status: AutoUnlockStatus={enabled:true,failure:'password_incorrect',windows_hello_only:false};
  vi.spyOn(backend,'autoUnlockStatus').mockImplementation(async()=>status);
  const save=vi.spyOn(backend,'saveAutoUnlock').mockImplementation(async()=>{status={enabled:true,failure:null,windows_hello_only:false};return null;});
  const disable=vi.spyOn(backend,'disableAutoUnlock').mockImplementation(async()=>{status={enabled:false,failure:null,windows_hello_only:false};return null;});
  const {container,getByRole}=render(view('win'));
  const row=container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  await waitFor(()=>expect(row.textContent).toContain('上次解锁失败：密码错误，请修改密码'));
  expect(row.querySelector('.setp__unlock-failed')).not.toBeNull();
  expect(row.querySelector('.setp__unlock-on')).toBeNull();
  fireEvent.click(within(row).getByRole('button',{name:'修改密码'}));
  const dialog=getByRole('dialog');
  const field=within(dialog).getByLabelText('登录密码（非 PIN）');
  fireEvent.change(field,{target:{value:'synthetic-only-secret'}});
  fireEvent.submit(dialog.querySelector('form') ?? dialog);
  await waitFor(()=>expect(save).toHaveBeenCalledExactlyOnceWith('synthetic-only-secret'));
  await waitFor(()=>expect(row.textContent).not.toContain('上次解锁失败'));
  fireEvent.click(within(row).getByRole('button',{name:'关闭'}));
  await waitFor(()=>expect(disable).toHaveBeenCalledOnce());
  await waitFor(()=>expect(within(row).getByRole('button',{name:'启用'})).toBeTruthy());
});

it.each([
  ['zh-Hans', 'password_incorrect', '上次解锁失败：密码错误，请修改密码'],
  ['en', 'windows_hello_only', 'Last unlock failed: Windows Hello-only sign-in is enabled; turn it off in Settings'],
  ['ja', 'login_ui_not_ready', '前回のロック解除に失敗しました：サインイン画面の準備ができていません。設定を確認してください'],
  ['ko', 'unknown', '마지막 잠금 해제 실패: 알 수 없는 원인입니다. 설정과 로그인 화면을 확인하세요'],
] as const)('maps %s auto-unlock failure categories to localized warning copy', async (language, failure, copy) => {
  setLanguage(language);
  vi.spyOn(backend, 'autoUnlockStatus').mockResolvedValue({enabled: true, failure, windows_hello_only:false});
  const {container} = render(view('win'));
  const row = container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  await waitFor(() => expect(row.querySelector('.ok-row__desc')?.textContent).toBe(copy));
  expect(row.querySelector('.setp__unlock-failed')).not.toBeNull();
  expect(row.querySelector('.setp__unlock-on')).toBeNull();
});

it('only polls a visible auto unlock row and stops when filtered out', async () => {
  const read = vi.spyOn(backend, 'autoUnlockStatus').mockResolvedValue({ enabled: false, failure: null, windows_hello_only: false });
  let visible!: (value: boolean) => void;
  vi.stubGlobal('IntersectionObserver', class {
    constructor(private callback: (entries: {isIntersecting:boolean}[]) => void) {}
    observe(el: HTMLElement) {
      if (el.dataset.item === 'autoUnlock') visible = value => this.callback([{ isIntersecting: value }]);
    }
    disconnect() {}
    unobserve() {}
  });
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  try {
    const { rerender } = render(view());
    expect(read).not.toHaveBeenCalled();
    await act(async () => visible(true));
    expect(read).toHaveBeenCalledOnce();
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(read).toHaveBeenCalledTimes(2);
    act(() => visible(false));
    await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
    expect(read).toHaveBeenCalledTimes(2);
    await act(async () => visible(true));
    rerender(view('mac', 'nosuchsetting'));
    await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
    expect(read).toHaveBeenCalledTimes(3);
  } finally { vi.useRealTimers(); vi.stubGlobal('IntersectionObserver', undefined); }
});

it('disables Windows auto-unlock enablement with a Hello-only tooltip and polls every second', async () => {
  setLanguage('zh-Hans');
  let helloOnly = true;
  vi.spyOn(backend, 'autoUnlockStatus').mockImplementation(async () => ({ enabled: false, failure: null, windows_hello_only: helloOnly }));
  const interval = vi.spyOn(window, 'setInterval');
  const clear = vi.spyOn(window, 'clearInterval');
  const { container, unmount } = render(view('win'));
  const row = container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  await within(row).findByRole('button', { name: '启用' });
  await waitFor(() => expect((within(row).getByRole('button', { name: '启用' }) as HTMLButtonElement).disabled).toBe(true));
  const enable = within(row).getByRole('button', { name: '启用' });
  expect(interval).toHaveBeenCalledWith(expect.any(Function), 1000);
  fireEvent.pointerEnter(enable.parentElement!);
  expect((await within(document.body).findByRole('tooltip')).textContent).toContain('请先在系统设置中关闭“仅允许 Windows Hello 登录”');

  helloOnly = false;
  const refresh = interval.mock.calls.at(-1)?.[0] as (() => void) | undefined;
  expect(refresh).toBeDefined();
  refresh!();
  await waitFor(() => expect((within(row).getByRole('button', { name: '启用' }) as HTMLButtonElement).disabled).toBe(false));
  unmount();
  expect(clear).toHaveBeenCalled();
});

it('shows the Hello-only warning while enabled and restores the saved failure after it is turned off', async () => {
  setLanguage('zh-Hans');
  let status: AutoUnlockStatus = { enabled: true, failure: 'password_incorrect', windows_hello_only: true };
  vi.spyOn(backend, 'autoUnlockStatus').mockImplementation(async () => status);
  const interval = vi.spyOn(window, 'setInterval');
  const { container } = render(view('win'));
  const row = container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  await waitFor(() => expect(row.querySelector('.ok-row__desc')?.textContent).toBe('自动解锁不可用：请在系统设置中关闭“仅允许 Windows Hello 登录”'));
  expect(row.querySelector('.setp__unlock-failed')).not.toBeNull();

  status = { ...status, windows_hello_only: false };
  const refresh = interval.mock.calls.at(-1)?.[0] as (() => void) | undefined;
  refresh!();
  await waitFor(() => expect(row.querySelector('.ok-row__desc')?.textContent).toBe('上次解锁失败：密码错误，请修改密码'));
});


it('shows a toast and retains enabled state when disabling auto unlock fails', async () => {
  setLanguage('zh-Hans');
  vi.spyOn(backend,'autoUnlockStatus').mockResolvedValue({enabled:true,failure:null,windows_hello_only:false});
  vi.spyOn(backend,'disableAutoUnlock').mockRejectedValue(new Error('synthetic-only-secret'));
  const {container} = render(view('win'));
  const row = container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  fireEvent.click(await within(row).findByRole('button',{name:'关闭'}));
  expect(await within(document.body).findByText('无法更改「自动解锁本机」')).toBeTruthy();
  expect(within(row).getByRole('button',{name:'关闭'})).toBeTruthy();
  expect(document.body.textContent).not.toContain('synthetic-only-secret');
});

it('shows an incorrect-password refusal and keeps auto unlock disabled', async () => {
  setLanguage('zh-Hans');
  vi.spyOn(backend, 'autoUnlockStatus').mockResolvedValue({enabled:false,failure:null,windows_hello_only:false});
  vi.spyOn(backend, 'saveAutoUnlock').mockRejectedValue(new ApiFailure({
    code: 'unavailable',
    message: '密码不正确',
    problem: {code:'local_service_unavailable',unknownCode:null,nativeCode:null,retryAfterMs:null},
  }));
  const {container,getByRole}=render(view('win'));
  const row=container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  fireEvent.click(await within(row).findByRole('button',{name:'启用'}));
  const dialog=getByRole('dialog');
  fireEvent.change(within(dialog).getByLabelText('登录密码（非 PIN）'),{target:{value:'synthetic-only-secret'}});
  fireEvent.submit(dialog.querySelector('form') ?? dialog);
  expect(await within(dialog).findByText('密码不正确')).toBeTruthy();
  expect(within(row).getByRole('button',{name:'启用'})).toBeTruthy();
});

it.each(['mac', 'win'] as const)('places the sync unlock switch right after automatic unlock, off by default, on %s', platform => {
  setLanguage('zh-Hans');
  const { container } = render(view(platform));
  const rows = [...container.querySelectorAll<HTMLElement>('[data-item]')].map(row => row.dataset.item);
  expect(rows.indexOf('syncUnlock')).toBe(rows.indexOf('autoUnlock') + 1);
  const row = container.querySelector<HTMLElement>('[data-item="syncUnlock"]')!;
  expect((within(row).getByRole('switch', { name: '同步解锁其它设备' }) as HTMLInputElement).checked).toBe(false);
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe('本机解锁后，同时解锁已开启“自动解锁本机”的其它设备。');
  const found = [...searchSections(platform, '一起解锁').values()];
  expect(found.some(hit => hit === 'all' || hit.has('syncUnlock'))).toBe(true);
});

it.each(['mac', 'win'] as const)('places the sync lock switch right after sync unlock, off by default, on %s', platform => {
  setLanguage('zh-Hans');
  const { container } = render(view(platform));
  const rows = [...container.querySelectorAll<HTMLElement>('[data-item]')].map(row => row.dataset.item);
  expect(rows.indexOf('syncLock')).toBe(rows.indexOf('syncUnlock') + 1);
  const row = container.querySelector<HTMLElement>('[data-item="syncLock"]')!;
  expect((within(row).getByRole('switch', { name: '同步锁定其它设备' }) as HTMLInputElement).checked).toBe(false);
  expect(row.querySelector('.ok-row__desc')?.textContent).toBe('手动锁定本机时，同步锁定其它已连接的设备');
  const found = [...searchSections(platform, '一起锁定').values()];
  expect(found.some(hit => hit === 'all' || hit.has('syncLock'))).toBe(true);
});

it.each([
  ['zh-Hans', 'lock_screen', '上次同步解锁未执行：锁屏画面未收起'],
  ['en', 'display_wake', 'Last sync unlock skipped: the display couldn’t be woken'],
  ['en', 'source_locked', 'Last sync unlock skipped: the requesting device was locked again'],
  ['ja', 'local_typing', '前回の一緒にロック解除はスキップされました：このデバイスで入力中でした'],
  ['ko', 'source_disconnected', '마지막 함께 잠금 해제를 건너뜀: 요청한 기기와 연결이 끊어졌습니다'],
  ['zh-Hans', 'password_field', '上次同步解锁未执行：锁屏密码框未就绪'],
] as const)('shows a skipped %s sync unlock (%s) as secondary text without the alert icon', async (language, kind, copy) => {
  setLanguage(language);
  vi.spyOn(backend, 'autoUnlockStatus').mockResolvedValue({ enabled: true, failure: null, windows_hello_only: false, sync_last: { kind, at_ms: 1 } });
  const { container } = render(view('mac'));
  const row = container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  await waitFor(() => expect(row.querySelector('.ok-row__desc')?.textContent).toBe(copy));
  expect(row.querySelector('.setp__unlock-failed')).toBeNull();
  expect(row.querySelector('.setp__unlock-on')).not.toBeNull();
});

it('keeps a real failure in red over a sync skip', async () => {
  setLanguage('zh-Hans');
  vi.spyOn(backend, 'autoUnlockStatus').mockResolvedValue({ enabled: true, failure: 'password_incorrect', windows_hello_only: false, sync_last: { kind: 'lock_screen', at_ms: 1 } });
  const { container } = render(view('win'));
  const row = container.querySelector<HTMLElement>('[data-item="autoUnlock"]')!;
  await waitFor(() => expect(row.querySelector('.ok-row__desc')?.textContent).toBe('上次解锁失败：密码错误，请修改密码'));
  expect(row.querySelector('.setp__unlock-failed')).not.toBeNull();
});

function dragGain() {
  vi.stubGlobal('PointerEvent', MouseEvent);
  const save = vi.spyOn(prefs, 'set');
  const page = render(view());
  const row = page.container.querySelector<HTMLElement>('[data-item="pointerGain"]')!;
  const slider = within(row).getByRole('slider');
  slider.getBoundingClientRect = () => new DOMRect(0, 0, 490, 20);
  fireEvent.pointerDown(slider, { button: 0, buttons: 1, clientX: 140 });
  fireEvent.pointerMove(slider, { buttons: 1, clientX: 190 });
  fireEvent.pointerMove(slider, { buttons: 1, clientX: 240 });
  return { slider, save, page, row };
}

it.each(['release','cancel','blur','unmount'] as const)('saves only the last device gain on %s', end => {
  setLanguage('en');
  const { slider, save, page, row } = dragGain();
  expect(save).not.toHaveBeenCalled();
  expect(slider.getAttribute('aria-valuenow')).toBe('2.5');
  expect((within(row).getByRole('textbox') as HTMLInputElement).value).toBe('2.50');
  if (end === 'release') fireEvent.pointerUp(slider);
  if (end === 'cancel') fireEvent.pointerCancel(slider);
  if (end === 'blur') fireEvent.blur(window);
  if (end === 'unmount') page.unmount();
  expect(save).toHaveBeenCalledExactlyOnceWith('pointerGain', 2.5);
});

it('saves at disconnect even without a pointerup, and keeps any subsequent movement', () => {
  const cards = (revision: string, section: string) => ({
    schema: 1, stream: 'gain', revision, group: null, cards: [{device: 'peer', section}],
  } as DeviceCardsView);
  agent.adopt('cards', cards('1', 'online'));
  const { slider, save, page } = dragGain();
  act(() => agent.adopt('cards', cards('2', 'online')));
  expect(save).not.toHaveBeenCalled();
  act(() => agent.adopt('cards', cards('3', 'offline')));
  expect(save).toHaveBeenCalledExactlyOnceWith('pointerGain', 2.5);
  fireEvent.pointerMove(slider, { buttons: 1, clientX: 290 });
  fireEvent.pointerUp(slider);
  expect(save).toHaveBeenLastCalledWith('pointerGain', 3);
  expect(save).toHaveBeenCalledTimes(2);
  page.unmount();
  agent.reset();
});

it.each([true, false])('waits for the final device gain before window destruction (still dragging %s)', async dragging => {
  const { slider, save } = dragGain();
  let complete!: () => void;
  save.mockReturnValue(new Promise<void>(resolve => { complete = resolve; }));
  if (!dragging) fireEvent.pointerUp(slider);
  const destroy = vi.fn();
  let closing!: Promise<void>;
  act(() => { closing = flushDragCommits().then(destroy); });
  expect(save).toHaveBeenCalledExactlyOnceWith('pointerGain', 2.5);
  await Promise.resolve();
  expect(destroy).not.toHaveBeenCalled();
  complete();
  await closing;
  expect(destroy).toHaveBeenCalledOnce();
  fireEvent.pointerUp(slider);
  expect(save).toHaveBeenCalledOnce();
});

it('saves a typed device gain on blur and keyboard steps immediately', () => {
  setLanguage('en');
  const save = vi.spyOn(prefs, 'set');
  const { container } = render(view());
  const row = within(container.querySelector<HTMLElement>('[data-item="pointerGain"]')!);
  fireEvent.keyDown(row.getByRole('slider'), { key: 'ArrowRight' });
  expect(save).toHaveBeenCalledExactlyOnceWith('pointerGain', 1.05);
  const field = row.getByRole('textbox');
  fireEvent.change(field, { target: { value: '1.23' } });
  expect(save).toHaveBeenCalledOnce();
  fireEvent.blur(field);
  expect(save).toHaveBeenLastCalledWith('pointerGain', 1.23);
  expect(save).toHaveBeenCalledTimes(2);
});
