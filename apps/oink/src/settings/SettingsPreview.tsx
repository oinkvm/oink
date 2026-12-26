import { useState } from 'react';
import { OinkProvider, Toaster } from 'oink-ui';
import { setLanguage } from '../i18n';
import { SettingsPage, type PermState } from './SettingsPage';
import { DEFAULT_PREFS, type PermissionId, type Prefs, type PrefsApi } from './prefs';
import type { AutoUnlockFailure } from '../api/client';
import { agent } from '../api/store';
import type { Layout, Overview } from '../api/types';

// Dev-only preview of the settings page without a backend (?fixture=settings&platform=win&section=tools&corner=20&resistance=high).
export function SettingsPreview() {
  const q = new URLSearchParams(location.search);
  setLanguage(q.get('lang') ?? 'zh-Hans');
  const platform = q.get('platform') === 'win' ? 'win' : 'mac';
  const theme = q.get('theme') === 'dark' ? 'dark' : 'light';
  const failureParam = q.get('failure');
  const failure = (failureParam === 'password_incorrect' || failureParam === 'windows_hello_only' || failureParam === 'login_ui_not_ready' || failureParam === 'unknown')
    ? failureParam as AutoUnlockFailure : null;
  const autoUnlockFixture = { enabled: failure !== null || q.get('enabled') === '1', failure, windows_hello_only: q.get('hello') === '1' };
  const [prefs, setPrefs] = useState<Prefs>(DEFAULT_PREFS);
  useState(() => agent.adopt('overview', { this_device: { id: 'self', name: q.get('name') ?? 'Office Mac' }, computer_name: 'Office Mac' } as Overview));
  useState(() => agent.adopt('layout', { revision: 1, source: 'manual', geometry: { bounds: { x: 0, y: 0, w: 1, h: 1 }, screens: [
    { key: { device: 'self', display: 'main' }, device_name: 'Office Mac', display: { key: 'main', name: 'Main' }, corner_block: Number(q.get('corner') ?? 0) },
  ] }, crossing_resistance: q.get('resistance') ?? 'off' } as unknown as Layout));
  const api = { prefs, set: (k: keyof Prefs, v: never) => setPrefs(p => ({ ...p, [k]: v })), canEdit: () => true } as unknown as PrefsApi;
  const perms: Record<PermissionId, PermState> = { accessibility: 'granted', input: 'granted', network: 'not_required', files: 'granted', audio: 'granted' };
  const section = q.get('section');
  return <OinkProvider defaultTheme={theme} defaultMotion="reduced">
    <div style={{ height: '100vh', position: 'relative' }}>
      <SettingsPage open platform={platform} api={api} capsIme={false} query="" jump={section ? { section: section as never, item: (q.get('item') ?? undefined) as never, n: 1 } : null}
        onActive={() => {}} version="preview" upgrade={{ available: false, next: '' }} perms={perms} onGrant={() => {}} onLog={() => {}} onAbout={() => {}} onBlocklist={() => {}} autoUnlockFixture={autoUnlockFixture}/>
    </div>
    <Toaster/>
  </OinkProvider>;
}
