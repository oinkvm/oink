// @vitest-environment jsdom
import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { shell } from '../api/client';
import { titleTouchLayout, useTrafficLightAlignment } from './useTrafficLightAlignment';

vi.mock('../api/transport', () => ({ inTauri: true }));
vi.mock('../api/client', () => ({ shell: { titlebarCenter: vi.fn() } }));
let frames: Map<number, FrameRequestCallback>, next: number;
let bounds: { top: number; height: number };
beforeEach(() => {
  vi.clearAllMocks(); frames = new Map(); next = 0; bounds = {top:24,height:44};
  vi.stubGlobal('ResizeObserver', class { observe() {} disconnect() {} });
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => { frames.set(++next,callback); return next; });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => { frames.delete(id); });
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });
const flush = () => act(async () => {
  const pending = [...frames.values()]; frames.clear();
  pending.forEach(callback => callback(0));
});
function mount() {
  const element = document.createElement('div');
  vi.spyOn(element,'getBoundingClientRect').mockImplementation(() => bounds as DOMRect);
  const bar = {current:element};
  return renderHook(() => useTrafficLightAlignment(bar));
}
describe('native traffic-light alignment', () => {
  it.each([{system:'macOS 14',center:50,offset:4},{system:'macOS 26',center:46,offset:0}])('uses the measured $system frame with its gutter',async ({center,offset}) => {
    vi.mocked(shell.titlebarCenter).mockResolvedValue(center);
    const {result} = mount(); await flush();
    expect(result.current).toBe(offset);
    expect(shell.titlebarCenter).toHaveBeenLastCalledWith(null);
  });
  it('remeasures after resize/focus and resets when controls move to fullscreen chrome',async () => {
    vi.mocked(shell.titlebarCenter).mockResolvedValue(50);
    const {result} = mount(); await flush(); expect(result.current).toBe(4);
    bounds = {top:0,height:44};
    vi.mocked(shell.titlebarCenter).mockResolvedValue(null);
    act(() => window.dispatchEvent(new Event('resize'))); await flush();
    expect(result.current).toBe(0);
    bounds = {top:24,height:44};
    vi.mocked(shell.titlebarCenter).mockResolvedValue(50);
    act(() => window.dispatchEvent(new Event('focus'))); await flush();
    expect(result.current).toBe(4);
  });
  it('ignores a stale native response after a newer layout measurement',async () => {
    let finish!: (center:number) => void;
    vi.mocked(shell.titlebarCenter).mockReturnValueOnce(new Promise(resolve => {finish=resolve;})).mockResolvedValue(50);
    const {result,unmount} = mount(); await flush();
    act(() => window.dispatchEvent(new Event('resize'))); await flush();
    expect(result.current).toBe(4);
    await act(async () => finish(46)); expect(result.current).toBe(4);
    unmount();
    act(() => window.dispatchEvent(new Event('focus'))); await flush();
    expect(shell.titlebarCenter).toHaveBeenCalledTimes(2);
  });
});

describe('direct touch titlebar layout', () => {
  it('reserves controls and native lights, including nested controls and the visible status', () => {
    const bar = document.createElement('div');
    bar.innerHTML = `<div class="mac-lights" style="visibility:hidden"></div><button></button>
      <div class="win__title-center"><button role="switch"></button></div>
      <div class="win__title-end"><input></div>`;
    vi.spyOn(bar,'getBoundingClientRect').mockReturnValue({top:24,bottom:68} as DOMRect);
    Array.from(bar.children).forEach((child,i) => {
      vi.spyOn(child,'getBoundingClientRect').mockReturnValue({left:40+i*100,right:98+i*100} as DOMRect);
    });
    expect(titleTouchLayout(bar)).toEqual({width:window.innerWidth,top:24,bottom:68,blocked:[[40,98],[140,198],[340,398]]});
    bar.children[2].setAttribute('data-shown','');
    expect(titleTouchLayout(bar)?.blocked).toContainEqual([240,298]);
    bar.setAttribute('data-maximized','');
    expect(titleTouchLayout(bar)).toBeNull();
  });
  it('withdraws and restores the region when a modal covers the unchanged bar', async () => {
    vi.mocked(shell.titlebarCenter).mockResolvedValue(46);
    vi.stubGlobal('__OINK_TITLE_TOUCH__',true);
    mount(); await flush();
    const dialog = document.createElement('div');
    dialog.setAttribute('aria-modal','true');
    document.body.append(dialog);
    try {
      await Promise.resolve(); await flush();
      expect(shell.titlebarCenter).toHaveBeenLastCalledWith(null);
    } finally { dialog.remove(); }
    await Promise.resolve(); await flush();
    expect(shell.titlebarCenter).toHaveBeenLastCalledWith(expect.objectContaining({top:24}));
  });
});
