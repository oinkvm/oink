// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { Arrangement } from './Arrangement';
import type { Rect, Screen } from './geometry';

afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

type Point = [number, number];
type Line = { points: Point[]; closed: boolean };

/** Every blocked line in canvas pixels, whichever element it is drawn in. */
function outlines(container: HTMLElement): Line[] {
  return [...container.querySelectorAll<SVGPathElement>('.scr__blocked path')].flatMap(path => {
    const tile = path.closest<HTMLElement>('.scr')?.style;
    const [left, top] = tile ? [parseFloat(tile.left), parseFloat(tile.top)] : [0, 0];
    return path.getAttribute('d')!.split('M').slice(1).map(run => ({
      closed: run.endsWith('Z'),
      points: run.replace('Z', '').split('L').map(p => p.split(' ').map(Number)).map(([x, y]): Point => [x + left, y + top]),
    }));
  });
}
const same = (a: Point, b: Point) => Math.hypot(a[0] - b[0], a[1] - b[1]) < .002;
const loops = (lines: Line[]) => lines.filter(l => l.closed || same(l.points[0], l.points.at(-1)!));

function draw(rects: Record<string, Rect[]>, percent: number, { dpr = 2, size = [1100, 560], origin = [0, 0], preview = {} as Record<string, Rect> } = {}) {
  vi.stubGlobal('devicePixelRatio', dpr);
  vi.stubGlobal('ResizeObserver', class {
    constructor(private notify: (entries: unknown[]) => void) {}
    observe() { this.notify([{ contentRect: { width: size[0], height: size[1] } }]); }
    unobserve() {} disconnect() {}
  });
  vi.stubGlobal('requestAnimationFrame', () => 0);
  vi.stubGlobal('cancelAnimationFrame', () => {});
  vi.stubGlobal('matchMedia', () => ({ matches: true, addEventListener() {}, removeEventListener() {} }));
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(() => ({ x: origin[0], y: origin[1], left: origin[0], top: origin[1],
    width: size[0], height: size[1], right: origin[0] + size[0], bottom: origin[1] + size[1], toJSON() {} }));
  const screens: Screen[] = Object.entries(rects).flatMap(([device, own]) => own.map((r, i) =>
    ({ ...r, id: `${device}:${i}`, device, name: device, wallpaper: 0, groupSize: own.length, cornerBlock: percent })));
  const view = () => <Arrangement platform="mac" screens={screens} selectedId={null} onSelect={() => {}} onScreensChange={() => {}} screenPreview={preview}
    settings={{ showHotZones: false, snapping: true, compact: false, padding: 48, step: 10 }}/>;
  const result = render(view());
  result.rerender(view());
  return result.container;
}

const NOTEBOOK = [{ x: 0, y: 0, w: 1600, h: 1000 }, { x: -1000, y: 200, w: 1000, h: 700 }];
const DESKTOP = [{ x: 2000, y: 0, w: 1400, h: 900 }, { x: 3400, y: -300, w: 700, h: 1200 }, { x: 2000, y: -800, w: 1200, h: 800 }];

it.each([1, 1.25, 1.5, 2, 3].flatMap(dpr => [[1100, 560], [560, 300], [913.4, 477.7]].map(size => ({ dpr, size }))))(
  'draws one unbroken outline around each computer at 100 % ($dpr×, $size)', ({ dpr, size }) => {
  const lines = outlines(draw({ notebook: NOTEBOOK, desktop: DESKTOP }, 100, { dpr, size, origin: [.3, .7] }));
  expect(lines).toHaveLength(2);
  expect(loops(lines)).toHaveLength(2);
  // Straight stretches stay exactly on one line: no half-pixel steps at a joint.
  for (const { points } of lines) for (let i = 1; i < points.length; i++) {
    const [dx, dy] = [Math.abs(points[i][0] - points[i - 1][0]), Math.abs(points[i][1] - points[i - 1][1])];
    if (Math.max(dx, dy) > 8) expect(Math.min(dx, dy)).toBe(0);
  }
});

it.each([1, 1.25, 1.5, 2, 3])('aligns the stretches that meet across a joint at 20 % (%s×)', dpr => {
  const lines = outlines(draw({ notebook: NOTEBOOK, desktop: DESKTOP }, 20, { dpr }));
  // Two stretches never end within a stroke of each other: they are one line there.
  const ends = lines.flatMap(l => [l.points[0], l.points.at(-1)!]);
  ends.forEach((a, i) => ends.slice(i + 1).forEach(b => expect(Math.hypot(a[0] - b[0], a[1] - b[1])).toBeGreaterThan(2)));
  // The desktop's level bottom edge crosses its joint without a step.
  const bottom = lines.filter(l => l.points.every((p, _, all) => p[1] === all[0][1]) && l.points[0][0] !== l.points.at(-1)![0]);
  expect(bottom.length).toBeGreaterThan(0);
});

it('keeps one outline while a screen is dragged off and over its sibling', () => {
  const at = (x: number, y: number) => loops(outlines(draw({ notebook: NOTEBOOK }, 100, { preview: { 'notebook:1': { x, y, w: 1000, h: 700 } } }))).length;
  expect(at(-1000, 333.37)).toBe(1); // partly touching
  expect(at(-700, 150.2)).toBe(1); // overlapping
  expect(at(-1300, 200)).toBe(2); // apart
  expect(at(-1000, 1000)).toBe(2); // corner only
});
