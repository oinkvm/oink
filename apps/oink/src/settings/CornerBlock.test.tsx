// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { OinkProvider, toast } from 'oink-ui';
import { useCornerBlock } from '../arrange/cornerBlock';
import { setLanguage, tr } from '../i18n';
import { CornerBlock } from './CornerBlock';
import { flushDragCommits } from './dragCommit';
import { searchSections, SECTIONS } from './schema';
const mocks = vi.hoisted(() => ({
  state: {} as Record<string, unknown>, save: vi.fn(), preview: vi.fn(), query: vi.fn(), layout: vi.fn(),
}));
vi.mock('../api/store', () => ({ useAgent: () => mocks.state, agent: { query: mocks.query } }));
vi.mock('../api/client', () => ({ api: { setCornerBlock: mocks.save, previewCornerBlock: mocks.preview, layout: mocks.layout } }));
beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
  vi.stubGlobal('PointerEvent', MouseEvent);
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} });
});
const layout = (percent?: number) => ({ geometry: { screens: [
  { key: { device: 'peer', display: 'other' }, corner_block: 70 },
  { key: { device: 'self', display: 'one' }, corner_block: percent },
  { key: { device: 'self', display: 'two' }, corner_block: percent },
] } });
beforeEach(() => {
  vi.resetAllMocks();
  setLanguage('en');
  mocks.state = { overview: { this_device: { id: 'self' } }, layout: layout(), cards: null };
  mocks.save.mockResolvedValue(null);
  mocks.preview.mockResolvedValue(null);
  mocks.query.mockResolvedValue(null);
});
afterEach(() => { cleanup(); vi.useRealTimers(); });
const view = () => <OinkProvider defaultMotion="reduced"><CornerBlock label="Corner block"/></OinkProvider>;
function setup() {
  const result = render(view());
  const slider = result.getByRole('slider');
  vi.spyOn(slider, 'getBoundingClientRect').mockReturnValue({ left: 0, width: 100, top: 0, height: 20 } as DOMRect);
  slider.setPointerCapture = () => {};
  slider.hasPointerCapture = () => true;
  slider.releasePointerCapture = () => {};
  return { result, slider, input: result.getByRole('textbox') as HTMLInputElement };
}
const shown = () => mocks.preview.mock.calls.map(([percent]) => percent);

it('shows this device\'s value, 0 % by default, without writing or drawing on load', () => {
  const { slider, input, result } = setup();
  expect([slider.getAttribute('aria-valuemin'), slider.getAttribute('aria-valuemax'), slider.getAttribute('aria-valuenow')]).toEqual(['0', '100', '0']);
  expect(input.value).toBe('0');
  expect(input.closest('.ok-input')?.textContent).toContain('%');
  mocks.state = { ...mocks.state, layout: layout(35) };
  result.rerender(view());
  expect(input.value).toBe('35');
  expect(mocks.save).not.toHaveBeenCalled();
  expect(mocks.preview).not.toHaveBeenCalled();
});

it('previews while dragging and saves only the released value', async () => {
  const { slider, input } = setup();
  const tile = renderHook(() => [useCornerBlock('self', 0), useCornerBlock('peer', 70)]);
  fireEvent.pointerDown(slider, { button: 0, buttons: 1, clientX: 10 });
  fireEvent.pointerMove(slider, { buttons: 1, clientX: 60 });
  const value = Number(slider.getAttribute('aria-valuenow'));
  expect(value).toBeGreaterThan(10);
  expect(input.value).toBe(String(value));
  expect(tile.result.current).toEqual([value, 70]);
  await waitFor(() => expect(shown().at(-1)).toBe(value));
  expect(mocks.save).not.toHaveBeenCalled();
  fireEvent.pointerUp(slider);
  await waitFor(() => expect(mocks.save).toHaveBeenCalledExactlyOnceWith(value));
  await waitFor(() => expect(mocks.query).toHaveBeenCalledWith('layout', mocks.layout));
  await waitFor(() => expect(tile.result.current).toEqual([0, 70]));
});

it('keeps the edges on screen while held, then hides them shortly after release', async () => {
  vi.useFakeTimers();
  const { slider } = setup();
  fireEvent.pointerDown(slider, { button: 0, buttons: 1, clientX: 20 });
  fireEvent.pointerMove(slider, { buttons: 1, clientX: 50 });
  await act(() => vi.advanceTimersByTimeAsync(3000));
  expect(shown().length).toBeGreaterThan(5);
  expect(shown()).not.toContain(null);
  fireEvent.pointerUp(slider);
  await act(() => vi.advanceTimersByTimeAsync(1300));
  expect(shown().at(-1)).toBeNull();
  const calls = shown().length;
  await act(() => vi.advanceTimersByTimeAsync(5000));
  expect(shown()).toHaveLength(calls);
});

it('rounds and clamps typed values and commits on Enter or blur', async () => {
  const { input } = setup();
  fireEvent.change(input, { target: { value: '20.4' } });
  expect(mocks.save).not.toHaveBeenCalled();
  fireEvent.keyDown(input, { key: 'Enter' });
  await waitFor(() => expect(mocks.save).toHaveBeenLastCalledWith(20));
  fireEvent.change(input, { target: { value: '250' } });
  fireEvent.blur(input);
  await waitFor(() => expect(mocks.save).toHaveBeenLastCalledWith(100));
});

it('writes one value at a time and skips superseded ones', async () => {
  let release!: () => void;
  mocks.save.mockImplementationOnce(() => new Promise<void>(resolve => { release = resolve; }));
  const { slider, input } = setup();
  for (let i = 0; i < 3; i++) fireEvent.keyDown(slider, { key: 'ArrowRight' });
  expect(mocks.save.mock.calls).toEqual([[1]]);
  expect(input.value).toBe('3');
  const closed = vi.fn();
  const closing = flushDragCommits().then(closed);
  await Promise.resolve();
  expect(closed).not.toHaveBeenCalled();
  release();
  await act(() => closing);
  expect(mocks.save.mock.calls).toEqual([[1], [3]]);
});

it('returns to the saved value after a refused write', async () => {
  const failed = vi.spyOn(toast, 'danger').mockReturnValue('');
  mocks.save.mockRejectedValueOnce(new Error('unavailable'));
  const { slider } = setup();
  fireEvent.keyDown(slider, { key: 'ArrowRight' });
  await waitFor(() => expect(failed).toHaveBeenCalledExactlyOnceWith({ title: 'Could not change “Corner block”', description: 'Unavailable' }));
  expect(slider.getAttribute('aria-valuenow')).toBe('0');
});

it.each(['mac', 'win'] as const)('sits directly above the crossing resistance in Layout on %s', platform => {
  setLanguage('zh-Hans');
  const items = SECTIONS.find(section => section.id === 'layout')!.items.map(item => item.id);
  expect(items[items.indexOf('crossingResistance') - 1]).toBe('cornerBlock');
  expect(tr('角落屏蔽')).toBe('角落屏蔽');
  expect(tr('指针不会从屏幕角落离开当前设备')).toBe('指针不会从屏幕角落离开当前设备');
  expect(searchSections(platform, '防误触').get('layout')).toEqual(new Set(['cornerBlock']));
});
