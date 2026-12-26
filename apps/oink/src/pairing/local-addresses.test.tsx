// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { App } from '../App';
import { api } from '../api/client';
import { agent } from '../api/store';
import type { NetworkInfo } from '../api/types';
import { setLanguage } from '../i18n';

vi.mock('oink-ui', async original => ({ ...await original<typeof import('oink-ui')>(), speed: () => 0 }));
vi.mock('../api/store', async original => ({ ...await original<typeof import('../api/store')>(), start: vi.fn() }));
vi.mock('../api/transport', async original => ({
  ...await original<typeof import('../api/transport')>(),
  transport: {
    call: async ({ method }: { method: string }) => {
      if (method === 'pairings') return { revision: '1', requests: [], sessions: [] };
      if (method === 'report_status') return agent.get().report;
      return [];
    },
    shell: async () => null,
    onEvent: async () => () => {},
  },
}));

const network = (ip: string): NetworkInfo => ({ addresses: [{ ip, interface: '', kind: 'wifi' }], port: 47470 });
beforeAll(() => {
  Element.prototype.scrollTo = vi.fn();
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
});
beforeEach(() => {
  setLanguage('en');
  agent.adopt('boot', { platform: 'windows', version: '0.1.0', build: null, backend: 'agent' });
  agent.adopt('network', network('192.0.2.1'));
});
afterEach(() => { cleanup(); agent.reset(); localStorage.clear(); vi.restoreAllMocks(); });
const toggleAdd = async () => act(async () => { fireEvent.click(document.querySelector('[data-action="add"]')!); });

it('reads the local address each time Add Device opens in the same window', async () => {
  const read = vi.spyOn(api, 'networkInfo').mockResolvedValue(network('192.0.2.1'));
  const { container } = render(<App/>);
  await toggleAdd();
  const info = container.querySelector('.self-info')!;
  expect(info.textContent).toContain('192.0.2.1');
  await toggleAdd();
  expect(info.isConnected).toBe(true);
  read.mockResolvedValue(network('192.0.2.2'));
  await toggleAdd();
  expect(info.textContent).toContain('192.0.2.2');
  expect(info.textContent).not.toContain('192.0.2.1');
  expect(read).toHaveBeenCalledTimes(2);
});

it('ignores a local address reply from an earlier visit while the new one is pending', async () => {
  let first!: (value: NetworkInfo) => void, second!: (value: NetworkInfo) => void;
  const read = vi.spyOn(api, 'networkInfo')
    .mockImplementationOnce(() => new Promise(resolve => { first = resolve; }))
    .mockImplementationOnce(() => new Promise(resolve => { second = resolve; }));
  render(<App/>);
  await toggleAdd();
  await toggleAdd();
  await toggleAdd();
  expect(read).toHaveBeenCalledTimes(2);
  await act(async () => { first(network('192.0.2.1')); });
  expect(screen.queryByText('192.0.2.1')).toBeNull();
  await act(async () => { second(network('192.0.2.2')); });
  expect(screen.getByText('192.0.2.2')).toBeTruthy();
});

it('reads the local address when onboarding reaches Connect', async () => {
  agent.adopt('overview', {
    this_device: { id: 'local', fingerprint: 'local', name: 'Local', os: 'windows', os_version: '', model: null, app_version: '0.1.0' }, computer_name: 'Local',
    group: null, service: 'running', sharing_enabled: true, focus_lock: null, focus: null, onboarding_done: false, alerts: [],
    pause: { paused: false, scope: 'local', revision: 0, author: null, author_name: null, emergency: false, reason: 'none', capture_detached: false, settling: false },
  });
  agent.adopt('report', { configured: true, delivery_disabled: false, consent: { choice: 'unasked', policy_version: 1, generation: 1 } });
  const read = vi.spyOn(api, 'networkInfo').mockResolvedValue(network('192.0.2.2'));
  render(<App/>);
  fireEvent.click(screen.getByRole('button', { name: 'Next' }));
  await screen.findByText('Help us improve Oink');
  expect(read).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'Next' }));
  await screen.findByText('Connect your other devices');
  expect(document.querySelector('.ob-self')!.textContent).toContain('192.0.2.2');
  expect(read).toHaveBeenCalledOnce();
});
