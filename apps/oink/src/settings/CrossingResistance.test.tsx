// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, waitFor } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { OinkProvider, toast } from 'oink-ui';
import { api } from '../api/client';
import { agent } from '../api/store';
import type { CrossingResistance as Level, Layout } from '../api/types';
import { setLanguage } from '../i18n';
import { CrossingResistance } from './CrossingResistance';

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
});
let revision = 1;
const layout = (level?: Level) => ({ revision: revision++, source: 'manual', geometry: { screens: [], bounds: { x: 0, y: 0, w: 1, h: 1 } }, crossing_resistance: level }) as Layout;
beforeEach(() => { setLanguage('en'); agent.adopt('layout', layout()); });
afterEach(() => { cleanup(); vi.restoreAllMocks(); });
const setup = () => {
  const page = render(<OinkProvider defaultMotion="reduced"><CrossingResistance label="Resistance" onLog={() => {}}/></OinkProvider>);
  const radios = () => page.getAllByRole('radio');
  return { radios, checked: () => radios().findIndex(r => r.getAttribute('aria-checked') === 'true') };
};

it('is off by default and follows a change made on another device', () => {
  const save = vi.spyOn(api, 'setCrossingResistance');
  const { checked } = setup();
  expect(checked()).toBe(0);
  act(() => agent.adopt('layout', layout('high')));
  expect(checked()).toBe(2);
  act(() => agent.adopt('layout', layout('medium')));
  expect(checked()).toBe(1);
  expect(save).not.toHaveBeenCalled();
});

it('saves the choice in the shared layout, one write at a time', async () => {
  let release!: () => void;
  const save = vi.spyOn(api, 'setCrossingResistance').mockResolvedValue(null)
    .mockImplementationOnce(() => new Promise(resolve => { release = () => resolve(null); }));
  vi.spyOn(api, 'layout').mockImplementation(async () => layout(save.mock.lastCall![0]));
  const { radios, checked } = setup();
  for (const i of [1, 0, 2]) fireEvent.click(radios()[i]);
  expect(save.mock.calls).toEqual([['medium']]);
  expect(checked()).toBe(2);
  await act(async () => release());
  await waitFor(() => expect(save.mock.calls).toEqual([['medium'], ['high']]));
  await waitFor(() => expect(agent.get().layout?.crossing_resistance).toBe('high'));
  expect(checked()).toBe(2);
});

it('returns to the saved level after a refused write', async () => {
  const failed = vi.spyOn(toast, 'danger').mockReturnValue('');
  vi.spyOn(api, 'setCrossingResistance').mockRejectedValue(new Error('unavailable'));
  const { radios, checked } = setup();
  fireEvent.click(radios()[2]);
  await waitFor(() => expect(failed).toHaveBeenCalledOnce());
  expect(checked()).toBe(0);
});
