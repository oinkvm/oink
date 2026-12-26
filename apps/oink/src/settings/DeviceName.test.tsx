// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, waitFor, within } from '@testing-library/react';
import { OinkProvider, Toaster, toast } from 'oink-ui';
import { agent } from '../api/store';
import { api as backend } from '../api/client';
import type { Overview } from '../api/types';
import { setLanguage } from '../i18n';
import { SettingsPage, type PermState } from './SettingsPage';
import { DEFAULT_PREFS, type PermissionId, type PrefsApi } from './prefs';
import { searchSections } from './schema';

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  HTMLElement.prototype.scrollTo = () => {};
});
afterEach(() => { toast.dismiss(); cleanup(); vi.restoreAllMocks(); agent.reset(); });

const prefs = { prefs: DEFAULT_PREFS, set() {}, canEdit: () => true } as unknown as PrefsApi;
const perms: Record<PermissionId, PermState> = { accessibility: 'granted', input: 'granted', network: 'not_required', files: 'granted', audio: 'granted' };
const overview = (name: string, computer = 'Computer') => ({ this_device: { id: 'self', name }, computer_name: computer }) as unknown as Overview;

/** The backend's contract: a name of the user's own, or the computer name. */
function setup(name = 'Computer') {
  setLanguage('zh-Hans');
  let current = overview(name);
  agent.adopt('overview', current);
  const save = vi.spyOn(backend, 'setDeviceName').mockImplementation(async value => { current = overview(value ?? 'Computer'); return null; });
  vi.spyOn(backend, 'overview').mockImplementation(async () => current);
  const { container } = render(<OinkProvider defaultMotion="reduced"><SettingsPage open platform="mac" api={prefs} capsIme={false} query="" jump={null} onActive={() => {}} version="test" upgrade={{ available: false, next: '' }} perms={perms} onGrant={() => {}} onLog={() => {}} onAbout={() => {}} onBlocklist={() => {}}/><Toaster/></OinkProvider>);
  const row = container.querySelector<HTMLElement>('[data-item="deviceName"]')!;
  const input = within(row).getByRole<HTMLInputElement>('textbox', { name: '设备名称' });
  const type = (value: string) => fireEvent.change(input, { target: { value } });
  return { container, row, input, save, type, desc: () => row.querySelector('.ok-row__desc')?.textContent };
}

it('is the first general setting and shows the current name', () => {
  const { container, input, desc } = setup('Studio');
  expect(container.querySelector('[data-section="general"] [data-item]')?.getAttribute('data-item')).toBe('deviceName');
  expect(input.value).toBe('Studio');
  expect(desc()).toBe('本机在设备列表中显示的名称');
  const found = searchSections('win', '电脑名').get('general');
  expect(found === 'all' || found?.has('deviceName')).toBe(true);
});

it.each(['Enter', 'blur'])('saves the trimmed name once on %s', async how => {
  const { input, save, type } = setup();
  type('  Studio ');
  expect(save).not.toHaveBeenCalled();
  if (how === 'Enter') fireEvent.keyDown(input, { key: 'Enter' });
  fireEvent.blur(input);
  await waitFor(() => expect(input.value).toBe('Studio'));
  expect(save.mock.calls).toEqual([['Studio']]);
  fireEvent.blur(input);
  expect(save).toHaveBeenCalledOnce();
});

it.each(['', '   '])('follows the computer name again after %j', async blank => {
  const { input, save, type } = setup('Studio');
  type(blank);
  expect(input.placeholder).toBe('Computer');
  fireEvent.blur(input);
  await waitFor(() => expect(input.value).toBe('Computer'));
  expect(save.mock.calls).toEqual([[null]]);
});

it('keeps a name over 50 characters in the field without saving it', async () => {
  const { input, save, type, desc } = setup();
  type('😀'.repeat(50));
  expect(desc()).toBe('本机在设备列表中显示的名称');
  type('字'.repeat(51));
  expect(desc()).toBe('名称最多 50 个字符');
  expect(input.getAttribute('aria-invalid')).toBe('true');
  fireEvent.keyDown(input, { key: 'Enter' });
  fireEvent.blur(input);
  expect(save).not.toHaveBeenCalled();
  expect(input.value).toBe('字'.repeat(51));
  fireEvent.keyDown(input, { key: 'Escape' });
  expect(input.value).toBe('Computer');
  expect(desc()).toBe('本机在设备列表中显示的名称');
});

it('does not save an unchanged name or an unfinished input-method composition', () => {
  const { input, save, type } = setup('Studio');
  type('Studio ');
  fireEvent.blur(input);
  expect(input.value).toBe('Studio');
  type('shu fang');
  fireEvent.keyDown(input, { key: 'Enter', isComposing: true });
  fireEvent.keyDown(input, { key: 'Enter', keyCode: 229 });
  expect(save).not.toHaveBeenCalled();
});

it('restores the saved name and reports a failed save', async () => {
  const { input, save, type } = setup('Studio');
  save.mockRejectedValue(new Error('failed'));
  type('Desk');
  fireEvent.blur(input);
  await within(document.body).findByText('无法更改「设备名称」');
  expect(input.value).toBe('Studio');
});

it('shows a changed computer name at once, but never replaces what is being typed', () => {
  const { input, type } = setup();
  act(() => agent.adopt('overview', overview('Renamed', 'Renamed')));
  expect(input.value).toBe('Renamed');
  type('Des');
  act(() => agent.adopt('overview', overview('Again', 'Again')));
  expect(input.value).toBe('Des');
});

it('keeps the row height when the description turns into an error', () => {
  const { row, type } = setup();
  type('a'.repeat(51));
  expect(row.querySelector('.ok-row__desc > .setp__sc-err > .ok-icon')).not.toBeNull();
  // jsdom has no layout. In a browser a baseline-aligned icon adds 3px; the
  // icon must also stay below the 17.5px line of the description.
  const css = readFileSync('src/settings/settings.css', 'utf8');
  const rule = (selector: string) => css.slice(css.indexOf(`\n${selector} {`)).split('}')[0];
  expect(rule('.setp__sc-err')).toMatch(/vertical-align:\s*top;/);
  expect(Number(/height:\s*([\d.]+)px/.exec(rule('.setp__sc-err .ok-icon'))?.[1])).toBeLessThanOrEqual(17.5);
});
