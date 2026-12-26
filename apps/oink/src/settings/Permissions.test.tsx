// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, waitFor, within } from '@testing-library/react';
import { OinkProvider } from 'oink-ui';
import { agent } from '../api/store';
import type { InputSettings } from '../api/types';
import { api as backend, shell } from '../api/client';
import { setLanguage } from '../i18n';
import { SettingsPage, type PermState } from './SettingsPage';
import type { Platform } from '../window/DesktopWindow';
import { DEFAULT_PREFS, type PermissionId, type PrefsApi } from './prefs';
import { searchSections, sectionsFor } from './schema';
beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  HTMLElement.prototype.scrollTo = () => {};
  HTMLElement.prototype.scrollIntoView = () => {};
  vi.spyOn(backend, 'cacheUsage').mockResolvedValue([]);
});
afterEach(cleanup);
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('shows low-latency networking above the pointer limit only on Mac in %s', language => {
  setLanguage(language);
  const set=vi.fn();
  const {container,unmount}=render(view(initial,'',vi.fn(),undefined,'mac',{...prefs,set}));
  const row=container.querySelector<HTMLElement>('[data-item="lowLatencyNetwork"]')!;
  expect(row.nextElementSibling?.getAttribute('data-item')).toBe('pollLimit');
  const control=within(row).getByRole('switch') as HTMLInputElement;
  expect(control.checked).toBe(true);
  const title='使用低延迟网络';
  const desc='在 Oink 转发键鼠或音频时，请求使用低延迟网络，网络带宽可能下降';
  expect(row.textContent?.includes(title)).toBe(language==='zh-Hans');
  expect(row.textContent?.includes(desc)).toBe(language==='zh-Hans');
  fireEvent.click(control);
  expect(set).toHaveBeenCalledExactlyOnceWith('lowLatencyNetwork',false);
  unmount();
  const win=render(view(initial,'',vi.fn(),undefined,'win'));
  expect(win.container.querySelector('[data-item="lowLatencyNetwork"]')).toBeNull();
});
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('shows default-on external forwarding only on Windows and searches it in %s', language => {
  setLanguage(language);
  const set=vi.fn();
  const {container,unmount}=render(view(initial,'',vi.fn(),undefined,'win',{...prefs,set}));
  const row=container.querySelector<HTMLElement>('[data-item="forwardInjectedInput"]')!;
  expect(row).not.toBeNull();
  expect(row.classList.contains('ok-row--stack')).toBe(false);
  const control=within(row).getByRole('switch') as HTMLInputElement;
  expect(control.checked).toBe(true);
  fireEvent.click(control);
  expect(set).toHaveBeenCalledWith('forwardInjectedInput',false);
  const item=sectionsFor('win').flatMap(section=>section.items).find(item=>item.id==='forwardInjectedInput')!;
  if(language==='en') {
    expect(item.label).toBe('Forward injected input');
    expect(item.desc).toBe('When off, input that other apps on this computer inject stays here while you control another device');
  } else if(language==='zh-Hans') {
    expect(item.label).toBe('转发程序注入的输入');
    expect(item.desc).toBe('关闭时，用本机控制其它设备时，本机其它程序注入的输入不转发至被控设备');
  } else expect(item.label).not.toBe('转发程序注入的输入');
  const found=searchSections('win','SendInput').get('input');
  expect(found==='all'||found?.has('forwardInjectedInput')).toBe(true);
  unmount();
  const mac=render(view());
  expect(mac.container.querySelector('[data-item="forwardInjectedInput"]')).toBeNull();
  expect(sectionsFor('mac').flatMap(section=>section.items).some(item=>item.id==='forwardInjectedInput')).toBe(false);
});
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('shows default-off foreground capture only on Windows in %s', language => {
  setLanguage(language);
  const set=vi.fn();
  const {container,unmount}=render(view(initial,'',vi.fn(),undefined,'win',{...prefs,set}));
  const row=container.querySelector<HTMLElement>('[data-item="takeForegroundOnLeave"]')!;
  expect(row).not.toBeNull();
  expect(row.classList.contains('ok-row--stack')).toBe(false);
  expect(row.nextElementSibling?.getAttribute('data-item')).toBe('forwardInjectedInput');
  const control=within(row).getByRole('switch') as HTMLInputElement;
  expect(control.checked).toBe(false);
  fireEvent.click(control);
  expect(set).toHaveBeenCalledExactlyOnceWith('takeForegroundOnLeave',true);
  const item=sectionsFor('win').flatMap(section=>section.items).find(item=>item.id==='takeForegroundOnLeave')!;
  if(language==='zh-Hans') {
    expect(item.label).toBe('指针离开时接管前台');
    expect(item.desc).toBe('指针离开本机时，接管前台应用，避免本机运行读取物理按键的应用时，按键同时在两边生效。若部分应用在指针离开后行为异常，可关闭此开关。');
  } else {
    expect(item.label).not.toBe('指针离开时接管前台');
    expect(item.desc).not.toContain('指针离开本机时');
  }
  expect(sectionsFor('win').find(section=>section.id==='input')?.items.some(item=>item.id==='takeForegroundOnLeave')).toBe(true);
  const found=searchSections('win',String(item.label)).get('input');
  expect(found==='all'||found?.has('takeForegroundOnLeave')).toBe(true);
  unmount();
  const mac=render(view());
  expect(mac.container.querySelector('[data-item="takeForegroundOnLeave"]')).toBeNull();
  expect(sectionsFor('mac').flatMap(section=>section.items).some(item=>item.id==='takeForegroundOnLeave')).toBe(false);
});
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('shows default-off Quicker compatibility only on Windows in %s', language => {
  setLanguage(language);
  const set=vi.fn();
  const {container,unmount}=render(view(initial,'',vi.fn(),undefined,'win',{...prefs,set}));
  const row=container.querySelector<HTMLElement>('[data-item="quickerCompat"]')!;
  expect(row).not.toBeNull();
  expect(row.previousElementSibling?.getAttribute('data-item')).toBe('forwardInjectedInput');
  const control=within(row).getByRole('switch') as HTMLInputElement;
  expect(control.checked).toBe(false);
  fireEvent.click(control);
  expect(set).toHaveBeenCalledExactlyOnceWith('quickerCompat',true);
  const item=sectionsFor('win').flatMap(section=>section.items).find(item=>item.id==='quickerCompat')!;
  if(language==='en') {
    expect(item.label).toBe('Quicker compatibility mode');
    expect(item.desc).toBe('Lets Quicker work while this computer is being controlled');
  } else if(language==='zh-Hans') {
    expect(item.label).toBe('Quicker 兼容模式');
    expect(item.desc).toBe('使本机被控制时 Quicker 能正常使用');
  } else expect(item.desc).not.toBe('使本机被控制时 Quicker 能正常使用');
  const found=searchSections('win','Quicker').get('input');
  expect(found==='all'||found?.has('quickerCompat')).toBe(true);
  unmount();
  const mac=render(view());
  expect(mac.container.querySelector('[data-item="quickerCompat"]')).toBeNull();
  expect(sectionsFor('mac').flatMap(section=>section.items).some(item=>item.id==='quickerCompat')).toBe(false);
});
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('offers crossing resistance below the corner block and names the current escape key in %s', language => {
  setLanguage(language);
  const shown=(platform: Platform, lockEscape: {on:boolean;keys:string}) => {
    const page=render(view(initial,'',vi.fn(),undefined,platform,{...prefs,prefs:{...DEFAULT_PREFS,shortcuts:{...DEFAULT_PREFS.shortcuts,lockEscape}}}));
    const row=page.container.querySelector<HTMLElement>('[data-item="crossingResistance"]')!;
    expect(row.previousElementSibling?.getAttribute('data-item')).toBe('cornerBlock');
    return {row,text:row.querySelector('.ok-row__desc')!.textContent!,unmount:page.unmount};
  };
  const mac=shown('mac',{on:true,keys:'Alt'});
  if(language==='zh-Hans') expect(mac.text).toBe('指针需要在边界多推一段距离、按住逃脱键（Option）或连续撞击边界才会跨越屏幕');
  expect(mac.text).toContain('Option');
  const levels=within(mac.row).getAllByRole('radio') as HTMLInputElement[];
  expect(levels).toHaveLength(3);
  if(language==='zh-Hans') for(const level of ['无','中','高']) expect(within(mac.row).getByText(level)).not.toBeNull();
  mac.unmount();
  for(const [platform,keys,name] of [['win','Alt','Alt'],['mac','Meta','Command'],['win','F8','F8']] as const) {
    const page=shown(platform,{on:true,keys});
    expect(page.text).toContain(name);
    page.unmount();
  }
  for(const lockEscape of [{on:false,keys:'Alt'},{on:true,keys:''}]) {
    const page=shown('mac',lockEscape);
    expect(page.text).not.toMatch(/Option|[()（）]/);
    page.unmount();
  }
});
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('offers three mouse trail choices, circling by default, on both platforms in %s', language => {
  setLanguage(language);
  const labels={'en':['Never','When circling quickly','Always'],'zh-Hans':['从不','快速画圈时','总是']}[language];
  for(const platform of ['mac','win'] as const) {
    const set=vi.fn();
    const {container,unmount}=render(view(initial,'',vi.fn(),undefined,platform,{...prefs,set}));
    const row=container.querySelector<HTMLElement>('[data-item="pointerTrail"]')!;
    expect(row.nextElementSibling).toBeNull();
    const select=within(row).getByRole('combobox');
    if(labels) expect(select.textContent).toContain(labels[1]);
    fireEvent.click(select);
    const options=within(document.body).getAllByRole('option');
    expect(options).toHaveLength(3);
    if(labels) expect(options.map(option=>option.textContent)).toEqual(labels);
    fireEvent.click(options[2]);
    expect(set).toHaveBeenCalledExactlyOnceWith('pointerTrail','always');
    unmount();
  }
  const item=sectionsFor('mac').flatMap(section=>section.items).find(item=>item.id==='pointerTrail')!;
  if(language==='zh-Hans') expect(item.label).toBe('显示鼠标尾迹');
  else expect(item.label).not.toBe('显示鼠标尾迹');
});
const prefs = { prefs: DEFAULT_PREFS, set() {}, canEdit: () => true } as unknown as PrefsApi;
const initial: Record<PermissionId, PermState> = { accessibility: 'not_granted', input: 'not_granted', network: 'not_required', files: 'unknown', audio: 'not_determined' };
function view(perms = initial, query = '', onGrant = vi.fn(), onOpenPermissionSettings?: (id: PermissionId) => void, platform: Platform = 'mac', settings = prefs) {
  return <OinkProvider defaultMotion="reduced"><SettingsPage open platform={platform} api={settings} capsIme={false} query={query} jump={null} onActive={() => {}} version="test" upgrade={{available:false,next:''}} perms={perms} onGrant={onGrant} onOpenPermissionSettings={onOpenPermissionSettings} onLog={() => {}} onAbout={() => {}} onBlocklist={() => {}}/></OinkProvider>;
}
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('keeps touchpad preferences visible and disables unavailable injection in %s', language => {
  setLanguage(language);
  for (const available of [undefined,false,true]) {
    agent.adopt('input', {contacts_injection_available:available} as unknown as InputSettings);
    const {container,unmount}=render(view(initial,'',vi.fn(),undefined,'win'));
    for (const id of ['touchpadInject','nativeMultifinger','macScrollFeel']) {
      const row=container.querySelector<HTMLElement>(`[data-item="${id}"]`)!;
      expect(row).not.toBeNull();
      const control=within(row).getByRole('switch') as HTMLInputElement;
      expect(control.checked).toBe(true);
      expect(control.disabled).toBe(available!==true);
      if (id==='touchpadInject' && available!==true) {
        expect(row.textContent).toContain(language==='en' ? 'Native touchpad injection is currently unavailable' : language==='zh-Hans' ? '原生触摸板注入暂不可用' : '');
      }
    }
    unmount();
  }
  agent.adopt('input', null);
});
it('keeps disabled touchpad switches visible before input settings load',()=>{
  setLanguage('en');
  agent.adopt('input',null);
  const {container}=render(view(initial,'',vi.fn(),undefined,'win',{...prefs,canEdit:()=>false}));
  for(const id of ['touchpadInject','nativeMultifinger','macScrollFeel']) {
    const row=container.querySelector<HTMLElement>(`[data-item="${id}"]`)!;
    expect((within(row).getByRole('switch') as HTMLInputElement).disabled).toBe(true);
  }
});
it('updates disabled touchpad rows in place when injector availability changes', async()=>{
  setLanguage('en');
  agent.adopt('input', {contacts_injection_available:true} as InputSettings);
  const {container}=render(view(initial,'',vi.fn(),undefined,'win'));
  const row=container.querySelector<HTMLElement>('[data-item="touchpadInject"]')!;
  for (const available of [false,true]) {
    await act(async()=>agent.adopt('input',{contacts_injection_available:available} as InputSettings));
    expect(container.querySelector('[data-item="touchpadInject"]')).toBe(row);
    for(const id of ['touchpadInject','nativeMultifinger','macScrollFeel']) {
      const control=within(container.querySelector<HTMLElement>(`[data-item="${id}"]`)!).getByRole('switch') as HTMLInputElement;
      expect(control.disabled).toBe(!available);
      expect(control.checked).toBe(true);
    }
  }
  agent.adopt('input',null);
});
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('places the default-on Mac scroll switch below contacts and disables it with its parent in %s', language => {
  setLanguage(language);
  agent.adopt('input', {contacts_injection_available:true} as InputSettings);
  for (const parent of [true,false]) {
    const settings = {...prefs,prefs:{...DEFAULT_PREFS,touchpadInject:parent}};
    const {container,unmount}=render(view(initial,'',vi.fn(),undefined,'win',settings));
    const row=container.querySelector<HTMLElement>('[data-item="macScrollFeel"]');
    expect(row).not.toBeNull();
    expect(container.querySelector('[data-item="touchpadInject"]')?.nextElementSibling?.nextElementSibling).toBe(row);
    const control=within(row!).getByRole('switch') as HTMLInputElement;
    expect(control.checked).toBe(true);
    expect(control.disabled).toBe(!parent);
    unmount();
  }
  const {container}=render(view());
  expect(container.querySelector('[data-item="macScrollFeel"]')).toBeNull();
  agent.adopt('input',null);
});
it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('nests both default-on touchpad children and disables them with their parent in %s', language => {
  setLanguage(language);
  agent.adopt('input', {contacts_injection_available:true} as InputSettings);
  for (const parent of [true,false]) {
    const set=vi.fn();
    const settings = {...prefs,set,prefs:{...DEFAULT_PREFS,touchpadInject:parent}};
    const {container,unmount}=render(view(initial,'',vi.fn(),undefined,'win',settings));
    for (const id of ['nativeMultifinger','macScrollFeel']) {
      const row=container.querySelector<HTMLElement>(`[data-item="${id}"]`);
      expect(row).not.toBeNull();
      expect(row!.dataset.parent).toBe('touchpadInject');
      const control=within(row!).getByRole('switch') as HTMLInputElement;
      expect(control.checked).toBe(true);
      expect(control.disabled).toBe(!parent);
      control.click();
      if(parent) expect(set).toHaveBeenLastCalledWith(id,false);
      else expect(set).not.toHaveBeenCalled();
    }
    unmount();
  }
  agent.adopt('input', null);
});
describe('applicable independent permission rows', () => {
  it.each(['en', 'zh-Hans'] as const)('shows effective listening access through Accessibility without another grant in %s', language => {
    setLanguage(language);
    const grant=vi.fn();
    const {container}=render(view({...initial,accessibility:'granted',input:'granted'},'',grant));
    const row=container.querySelector<HTMLElement>('[data-item="perm-input"]')!;
    expect(row.textContent).toContain(language === 'en' ? 'Accessibility already allows Input Monitoring. No additional permission is needed.' : '辅助功能已包含输入监控，无需重复授权');
    expect(within(row).getByText(language === 'en' ? 'Granted' : '已授权')).toBeTruthy();
    expect(row.querySelector('button')).toBeNull();
    expect(grant).not.toHaveBeenCalled();
  });
  it.each(['en', 'zh-Hans'] as const)('shows the file recovery fault with a restart instruction in %s', language => {
    setLanguage(language);
    const { container } = render(view({ ...initial, files: 'restart_required' }));
    const row = container.querySelector('[data-item="perm-files"]')!;
    expect(row.textContent).toContain(language === 'en' ? 'File service is unavailable. Reopen Oink.' : '文件服务不可用，请重新打开 Oink');
    expect(row.querySelector('button')).toBeNull();
  });
  it.each(['mac', 'win'] as const)('opens About from the General View button on %s', platform => {
    setLanguage('en');
    const onAbout = vi.fn();
    const { container } = render(<OinkProvider defaultMotion="reduced"><SettingsPage open platform={platform} api={prefs} capsIme={false} query="" jump={null} onActive={() => {}} version="test" upgrade={{available:false,next:''}} perms={initial} onGrant={() => {}} onLog={() => {}} onAbout={onAbout} onBlocklist={() => {}} /></OinkProvider>);
    const row = container.querySelector<HTMLElement>('[data-item="about"]')!;
    fireEvent.click(within(row).getByRole('button', { name: 'View' }));
    expect(onAbout).toHaveBeenCalledOnce();
  });

  it.each(['en', 'zh-Hans'] as const)('opens the crash report privacy notice without changing consent in %s', async language => {
    setLanguage(language);
    const open = vi.spyOn(shell, 'openUrl').mockResolvedValue();
    const set = vi.spyOn(prefs, 'set');
    const { container, rerender } = render(view());
    for (const editable of [true, false]) {
      const canEdit = vi.spyOn(prefs, 'canEdit').mockReturnValue(editable);
      rerender(view());
      const row = container.querySelector('[data-item="crashReports"]')!;
      const link = within(row as HTMLElement).getByRole('link', { name: language === 'en' ? 'Privacy policy' : '隐私政策' });
      expect(link.getAttribute('href')).toBe('https://github.com/oinkvm/oink/blob/main/PRIVACY.md');
      fireEvent.click(link);
      await waitFor(() => expect(open).toHaveBeenCalledWith('https://github.com/oinkvm/oink/blob/main/PRIVACY.md'));
      expect(set).not.toHaveBeenCalled();
      canEdit.mockRestore();
    }
    open.mockRestore();
    set.mockRestore();
  });
  it.each([['mac','en'],['mac','zh-Hans'],['win','en'],['win','zh-Hans']] as const)('has no projection preference or search row on %s in %s', (platform,language) => {
    setLanguage(language);
    const {container,rerender}=render(view(initial,'',vi.fn(),undefined,platform));
    expect(container.querySelector('[data-item="layoutProjection"]')).toBeNull();
    expect(sectionsFor(platform).flatMap(section=>section.items).some(item=>item.id==='layoutProjection')).toBe(false);
    expect(DEFAULT_PREFS).not.toHaveProperty('layoutProjection');
    for(const query of ['Layout projection','屏幕排列投影','layout projection screens edges']) {
      expect(searchSections(platform,query).size).toBe(0);
      rerender(view(initial,query,vi.fn(),undefined,platform));
      expect(container.querySelector('[data-item="layoutProjection"]')).toBeNull();
    }
  });
  it.each(['en', 'zh-Hans'] as const)('does not show installer-managed Windows permission rows in %s', language => {
    setLanguage(language);
    const { container } = render(view(initial, '', vi.fn(), undefined, 'win'));
    expect(container.querySelector('[data-section="permissions"]')).toBeNull();
    expect(container.querySelector('[data-item^="perm-"]')).toBeNull();
  });
  it.each(['en', 'zh-Hans'] as const)('shares onboarding row and button layout in %s', language => {
    setLanguage(language);
    const { container } = render(view({ ...initial, network: 'not_determined', files: 'not_granted' }));
    const rows = container.querySelectorAll('[data-item^="perm-"]');
    expect(rows.length).toBe(5);
    for (const row of rows) {
      expect(row.classList.contains('permission-row')).toBe(true);
      const button = row.querySelector('button');
      expect(button?.classList.contains('permission-button')).toBe(true);
    }
  });
  it.each(['en', 'zh-Hans'] as const)('omits macOS 14 Local Network from Settings and search in %s', language => {
    setLanguage(language);
    const {container, rerender} = render(view());
    expect(container.querySelector('[data-item="perm-network"]')).toBeNull();
    expect(container.querySelector('[data-item="perm-input"]')).not.toBeNull();
    rerender(view(initial, language === 'en' ? 'Local Network' : '本地网络'));
    expect(container.querySelector('[data-section="permissions"]')).toBeNull();
    rerender(view({...initial, network:'not_determined'}));
    expect(container.querySelector('[data-item="perm-network"]')).not.toBeNull();
  });
  it('updates IM while AX stays ungranted, then independently updates network and audio', () => {
    setLanguage('en');
    const {container, rerender} = render(view({...initial, network:'not_determined'}));
    rerender(view({...initial, input:'granted', network:'not_determined'}));
    expect(container.querySelector('[data-item="perm-input"]')?.textContent).toContain('Granted');
    expect(container.querySelector('[data-item="perm-accessibility"]')?.textContent).toContain('Grant permission');
    rerender(view({...initial, input:'granted', network:'granted', audio:'granted'}));
    expect(container.querySelector('[data-item="perm-network"]')?.textContent).toContain('Granted');
    expect(container.querySelector('[data-item="perm-audio"]')?.textContent).toContain('Granted');
  });
  it('requests one permission first, then offers a separate explicit Settings fallback', async () => {
    setLanguage('en');
    const request = vi.fn(); const settings = vi.fn();
    const { container } = render(view(initial, '', request, settings));
    const button = container.querySelector('[data-item="perm-audio"] button')!;
    fireEvent.click(button);
    expect(request.mock.calls).toEqual([['audio']]);
    expect(settings).not.toHaveBeenCalled();
    await waitFor(() => expect(button.textContent).toContain('Open Settings'));
    fireEvent.click(button);
    expect(settings.mock.calls).toEqual([['audio']]);
    expect(request).toHaveBeenCalledTimes(1);
  });

});


describe('settings actions', () => {
  it.each(['en','zh-Hans'] as const)('opens Releases in %s', async language => {
    setLanguage(language);
    const open = vi.spyOn(shell, 'openUrl').mockResolvedValue();
    const { container } = render(view());
    fireEvent.click(container.querySelector('[data-item="version"] button')!);
    await waitFor(() => expect(open).toHaveBeenCalledWith('https://github.com/oinkvm/oink/releases'));
    const input = container.querySelector('[data-item="logMaxMb"] input')!;
    expect(input.closest('.ok-input')?.textContent).toContain('MB');
    open.mockRestore();
  });
  it.each(['en','zh-Hans'] as const)('opens the diagnostics folder and saves each offered range in %s', async language => {
    setLanguage(language);
    const open = vi.spyOn(shell, 'openDiagnosticsFolder').mockResolvedValue();
    const save = vi.spyOn(backend, 'exportDiagnostics').mockResolvedValue({ path:'bundle.zip',bytes:1,cutoff_complete:true,included_device_count:3,missing_device_count:0 });
    const { container } = render(view());
    expect(container.querySelector('[data-item="bundleDir"]')).toBeNull();
    const row = container.querySelector('[data-item="bundle"]') as HTMLElement;
    fireEvent.click(within(row).getByRole('button',{name:language==='en'?'Open':'打开'}));
    expect(open).toHaveBeenCalledOnce();
    const labels = language==='en'?['Last 30 minutes','Last 2 hours','All']:['最近 30 分钟','最近 2 小时','全部'];
    for (const [i,range] of [30,120,null].entries()) {
      const trigger = within(row).getByRole('button',{name:language==='en'?'Save':'保存'});
      await waitFor(()=>expect((trigger as HTMLButtonElement).disabled).toBe(false));
      fireEvent.click(trigger);
      fireEvent.click(await within(document.body).findByRole('menuitem',{name:labels[i]}));
      await waitFor(()=>expect(save).toHaveBeenLastCalledWith(range));
      await waitFor(()=>expect((trigger as HTMLButtonElement).disabled).toBe(false));
    }
    open.mockRestore();save.mockRestore();
  });
});

describe('renamed setting search aliases',()=>{
  it.each([
    ['zh-Hans','本机保持屏幕点亮','保持屏幕常亮','音频录制','系统音频录制','诊断包保存位置'],
    ['en','Keep this screen awake','Keep this screen awake','Audio recording','System Audio Recording','Diagnostics folder'],
    ['ja','このデバイスの画面をオンのままにする','画面をオンのままにする','システムオーディオ録音','システムオーディオの録音','診断パッケージの保存場所'],
    ['ko','이 기기의 화면 켜 두기','화면 켜 두기','오디오 녹음','시스템 오디오 녹음','진단 패키지 저장 위치'],
  ])('finds both old and new names in %s',(language,oldAwake,newAwake,oldAudio,newAudio,folder)=>{
    setLanguage(language);
    for(const [id,section,queries] of [['keepAwake','general',[oldAwake,newAwake]],['perm-audio','permissions',[oldAudio,newAudio]],['bundle','diagnostics',[folder]]] as const){
      for(const query of queries){const found=searchSections('mac',query).get(section);expect(found==='all'||found?.has(id)).toBe(true);}
    }
  });
});

it.each([
  ['zh-Hans','长按 Esc 5 秒暂停全组共享','暂停全组共享','卸载 Oink…'],
  ['en','Hold Esc for 5 seconds to pause group sharing','Pause group sharing','Uninstall Oink…'],
  ['ja','Esc を 5 秒間長押ししてグループ全体の共有を一時停止','グループ全体の共有を一時停止','Oink をアンインストール…'],
  ['ko','Esc 키를 5초간 길게 눌러 그룹 전체 공유 일시 정지','그룹 전체 공유 일시 정지','Oink 제거…'],
])('retains complete former names in %s',(lang,esc,pause,uninstall)=>{
  setLanguage(lang);
  for(const [query,id,section] of [[esc,'escStop','general'],[pause,'sc-pauseAll','shortcuts'],[uninstall,'uninstall','general']] as const){
    const found=searchSections('mac',query).get(section);expect(found==='all'||found?.has(id)).toBe(true);
  }
});

it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('finds the localized Mac scroll setting through its keywords in %s',language=>{
  setLanguage(language);
  const item=sectionsFor('win').flatMap(section=>section.items).find(item=>item.id==='macScrollFeel')!;
  expect(typeof item.label).toBe('string');
  expect(item.desc).toBeTruthy();
  if(language==='en') {
    expect(item.label).toBe('Emulate Mac trackpad scrolling');
    expect(item.desc).toBe('When a Mac trackpad controls this PC, keep its two-finger scrolling feel.');
  }
  if(language!=='zh-Hans') {
    expect(item.label).not.toBe('模拟 Mac 触摸板滚动');
    expect(item.desc).not.toBe('被 Mac 的触摸板操控时，还原其双指滚动手感');
  }
  const found=searchSections('win','macOS').get('input');
  expect(found==='all'||found?.has('macScrollFeel')).toBe(true);
});

it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('removes format toggles and retains other clipboard settings in %s', language => {
  setLanguage(language);
  for (const platform of ['mac', 'win'] as const) {
    for (const clipSend of [false, true]) {
      const settings = {...prefs,prefs:{...DEFAULT_PREFS,clipSend}};
      const {container,unmount}=render(view(initial,'',vi.fn(),undefined,platform,settings));
      const section = sectionsFor(platform).find(section=>section.id==='clipboard')!;
      expect(section.items.map(item=>item.id)).toEqual([
        'clipReceive','clipSend','clipDedupe','receivedFiles','receivedCleanup','cache',
        ...(platform==='mac'?['removeDsStore']:[]),
      ]);
      for (const key of ['clipText','clipRich','clipImage','clipFiles','clipPrivate']) {
        expect(container.querySelector(`[data-item="${key}"]`)).toBeNull();
      }
      for (const key of ['clipReceive','clipSend','clipDedupe',...(platform==='mac'?['removeDsStore']:[])]) {
        const row=container.querySelector<HTMLElement>(`[data-item="${key}"]`)!;
        expect((within(row).getByRole('switch') as HTMLInputElement).disabled).toBe(false);
      }
      unmount();
    }
  }
});

it.each(['en','ja','ko','zh-Hans','zh-Hant','pt-BR'])('finds the localized native gesture child and keeps it Windows-only in %s', language=>{
  setLanguage(language);
  const item=sectionsFor('win').flatMap(s=>s.items).find(i=>i.id==='nativeMultifinger')!;
  expect(item.parent).toBe('touchpadInject');
  if(language!=='zh-Hans') {
    expect(item.label).not.toBe('注入原生多指手势');
    expect(item.desc).not.toBe('关闭后，缩放和多指手势改用快捷键映射；不影响双指滚动');
  }
  const found=searchSections('win','precision touchpad').get('input');
  expect(found==='all'||found?.has('nativeMultifinger')).toBe(true);
  expect(found==='all'||found?.has('touchpadInject')).toBe(true);
  expect(sectionsFor('mac').flatMap(s=>s.items).some(i=>i.id==='nativeMultifinger')).toBe(false);
});

it('lists a digit shortcut for self alongside recall, and refreshes live device labels',()=>{
  setLanguage('en');
  const input={hotkeys:[{action:'move_pointer_to',device:'self',keys:['Ctrl','Alt','1'],enabled:true}]} as InputSettings;
  agent.adopt('input',input);
  const cards=vi.spyOn(agent,'get').mockReturnValue({...agent.get(),input,cards:{cards:[{device:'self',name:'Test computer'}]} as never});
  const settings={...prefs,prefs:{...DEFAULT_PREFS,shortcuts:{...DEFAULT_PREFS.shortcuts,'move:self':{on:true,keys:'Control+Alt+1'}}}};
  const {container,rerender}=render(view(initial,'',vi.fn(),undefined,'mac',settings));
  expect(container.querySelector('[data-item="sc-move:self"]')?.textContent).toContain('Move pointer to Test computer');
  expect(container.querySelector('[data-item="sc-recall"]')).not.toBeNull();
  cards.mockReturnValue({...agent.get(),input,cards:{cards:[{device:'self',name:'Renamed computer'}]} as never});
  rerender(view(initial,'',vi.fn(),undefined,'mac',settings));
  expect(container.querySelector('[data-item="sc-move:self"]')?.textContent).toContain('Move pointer to Renamed computer');
  cards.mockRestore();
  agent.adopt('input',null);
});
