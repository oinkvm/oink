// @vitest-environment jsdom
import { act, cleanup, render } from '@testing-library/react';
import { OinkProvider } from 'oink-ui';
import { afterEach, beforeAll, expect, it } from 'vitest';
import { BlockedOutline } from './BlockedOutline';
import { BLOCKED_STROKE, blockedOutline as paintOutline, setCornerBlockDraft, type OutlineTile } from './cornerBlock';
import type { Rect } from './geometry';
import { alignEdges, pixelGrid } from './renderGeometry';

beforeAll(() => {
  Object.defineProperty(window, 'matchMedia', { value: () => ({ matches: true, addEventListener() {}, removeEventListener() {} }) });
});
afterEach(() => { setCornerBlockDraft(null); cleanup(); });
type Point = [number, number];
const radii = (r: number) => ({ nw: r, ne: r, sw: r, se: r });
const tile = (x: number, y: number, w: number, h: number, r = 0): OutlineTile => ({ edges: [x, y, x + w, y + h], radii: radii(r) });
// One pixel per unit, without rounding.
const plain = { x: (v: number) => v, y: (v: number) => v, zoom: 1 };
const blockedOutline = (tiles: readonly OutlineTile[], percent: number, n: number) => paintOutline(tiles, percent, n, plain);
const runs = (d: string) => d.split('M').slice(1).map(run => ({ closed: run.endsWith('Z'),
  points: run.replace('Z', '').split('L').map(p => p.split(' ').map(Number) as Point) }));
const ends = (d: string) => runs(d).map(({ points }) => [points[0], points.at(-1)]);

it('covers the configured share of each half edge from every corner', () => {
  // Left edge up to 20 of 50, top edge up to 40 of 100, clockwise, one pixel inside.
  expect(ends(blockedOutline([tile(0, 0, 200, 100, 12)], 40, 2))).toEqual([
    [[1, 20], [40, 1]],
    [[160, 1], [199, 20]],
    [[199, 80], [160, 99]],
    [[40, 99], [1, 80]],
  ]);
});
it('draws nothing at 0 % and one closed outline at 100 %', () => {
  expect(blockedOutline([tile(0, 0, 200, 100, 12)], 0, 2)).toBe('');
  expect(blockedOutline([], 50, 2)).toBe('');
  const full = runs(blockedOutline([tile(0, 0, 200, 100, 12)], 100, 4));
  expect(full.map(run => run.closed)).toEqual([true]);
});
it('turns through a joint of partly touching screens and skips the inner edge', () => {
  // The right screen is shorter and starts lower: a step at the top and at the bottom.
  const tiles = [tile(0, 0, 100, 100), tile(100, 20.5, 60, 50)];
  expect(runs(blockedOutline(tiles, 100, 2))).toEqual([{ closed: true, points: expect.anything() }]);
  const corners: Point[] = [[1, 1], [99, 1], [99, 21.5], [159, 21.5], [159, 69.5], [99, 69.5], [99, 99], [1, 99]];
  const [outline] = runs(blockedOutline(tiles, 100, 2));
  for (const corner of corners) expect(outline.points).toContainEqual(corner);
  // Nothing on the shared edge.
  expect(outline.points.filter(([x, y]) => x > 98 && x < 102 && y > 22 && y < 69)).toEqual([]);
});
it('joins the ends of two screens into one straight or angled line below 100 %', () => {
  // Same top edge: the two inner ends form one stretch across the joint.
  const level = ends(blockedOutline([tile(0, 0, 100, 100), tile(100, 0, 100, 60)], 20, 2));
  expect(level).toContainEqual([[90, 1], [110, 1]]);
  // At a step the ends on both sides of the inner corner form one angled stretch.
  const step = runs(blockedOutline([tile(0, 0, 100, 100), tile(100, 0, 100, 95)], 20, 2));
  expect(step.map(run => run.points)).toContainEqual([[110, 94], [99, 94], [99, 99], [90, 99]]);
});
it('stops at an inner corner when the other side is open there', () => {
  // The left screen's top edge is blocked up to the joint; the right one's edge above it is not.
  const lines = ends(blockedOutline([tile(0, 100, 100, 60), tile(100, 0, 100, 300)], 20, 2));
  expect(lines).toContainEqual([[90, 101], [100, 101]]);
  expect(lines).toContainEqual([[100, 159], [90, 159]]);
});
it('keeps screens that only share a corner, or are apart, in separate outlines', () => {
  for (const other of [tile(100, 100, 50, 50), tile(130, 0, 50, 50)])
    expect(runs(blockedOutline([tile(0, 0, 100, 100), other], 100, 2)).map(run => run.closed)).toEqual([true, true]);
});
it('outlines overlapping screens once, as while one of them is dragged', () => {
  const lines = runs(blockedOutline([tile(0, 0, 100, 100), tile(70.25, 40.75, 100, 100)], 100, 2));
  expect(lines.map(run => run.closed)).toEqual([true]);
  expect(lines[0].points).toContainEqual([99, 41.75]);
});
it('closes around a hole between screens', () => {
  const ring = [tile(0, 0, 90, 30), tile(60, 30, 30, 60), tile(0, 60, 60, 30), tile(0, 30, 30, 30)];
  expect(runs(blockedOutline(ring, 100, 2)).map(run => run.closed)).toEqual([true, true]);
});

// Small deterministic generator: arrangements with full, partial and corner-only contacts.
function arrangements(count: number): Rect[][] {
  let seed = 7;
  const random = () => (seed = seed * 48271 % 2147483647) / 2147483647;
  return Array.from({ length: count }, () => {
    const at = (n: number) => Math.round(random() * n) * 12.4 + random() * 1e-6;
    const rects: Rect[] = [];
    for (let i = 0; i < 4; i++) {
      const base = rects[Math.floor(random() * rects.length)];
      const [w, h] = [24.8 + at(6), 24.8 + at(6)];
      rects.push(base && random() < .8
        ? random() < .5 ? { x: base.x + base.w, y: base.y + at(4) - 24.8, w, h } : { x: base.x + at(4) - 24.8, y: base.y + base.h, w, h }
        : { x: at(20), y: at(20), w, h });
    }
    return rects;
  });
}
const distance = ([x, y]: Point, lines: ReturnType<typeof runs>) => Math.min(...lines.flatMap(({ points, closed }) =>
  (closed ? [...points, points[0]] : points).slice(1).map((b, i) => {
    const a = points[i], [dx, dy] = [b[0] - a[0], b[1] - a[1]], length = dx * dx + dy * dy;
    const t = length ? Math.max(0, Math.min(1, ((x - a[0]) * dx + (y - a[1]) * dy) / length)) : 0;
    return Math.hypot(x - a[0] - dx * t, y - a[1] - dy * t);
  })));
it.each([15, 60, 100])('marks exactly the blocked outer edges of any arrangement at %s %%', percent => {
  for (const rects of arrangements(60)) {
    const lines = runs(blockedOutline(alignEdges(rects).map(edges => ({ edges, radii: radii(0) })), percent, 2));
    if (percent === 100) expect(lines.every(run => run.closed)).toBe(true);
    const inside = (x: number, y: number, except: Rect) => rects.some(r => r !== except && x > r.x - .01 && x < r.x + r.w + .01 && y > r.y - .01 && y < r.y + r.h + .01);
    for (const r of rects) for (let side = 0; side < 4; side++) for (let step = 1; step < 40; step++) {
      const along = step / 40, share = Math.min(along, 1 - along) * 2;
      const length = side < 2 ? r.h : r.w, reach = Math.max(percent / 100, 3 / (length / 2));
      const outer: Point = side < 2 ? [side ? r.x + r.w : r.x, r.y + r.h * along] : [r.x + r.w * along, side === 3 ? r.y + r.h : r.y];
      const inner: Point = side < 2 ? [outer[0] + (side ? -1 : 1), outer[1]] : [outer[0], outer[1] + (side === 3 ? -1 : 1)];
      // Only clear cases: away from the ends of a stretch and from other screens' corners.
      const near = rects.some(o => o !== r && [o.x, o.x + o.w].some(x => Math.abs(x - outer[0]) < 3) && side > 1
        || o !== r && [o.y, o.y + o.h].some(y => Math.abs(y - outer[1]) < 3) && side < 2);
      if (Math.abs(share - reach) * length / 2 < 3 || share * length / 2 < 3 || near) continue;
      if (inside(outer[0], outer[1], r)) continue;
      const drawn = distance(inner, lines) < .01;
      if (drawn !== share < reach) throw new Error(`${JSON.stringify({ rects, r, side, along, percent, drawn })}`);
    }
  }
});
it.each([1, 1.25, 1.5, 2, 3])('keeps an end that reaches a joint attached after rounding (%s×)', dpr => {
  // The left end of the tall screen's lower stretch lies exactly at its sibling's lower corner.
  const edges = alignEdges([{ x: 0, y: 0, w: 1600, h: 1000 }, { x: -1000, y: 200, w: 1000, h: 700 }]);
  for (let zoom = .05; zoom < .3; zoom += .0137) {
    const d = paintOutline(edges.map(e => ({ edges: e, radii: radii(0) })), 20, 2, pixelGrid({ zoom, ox: 137.3, oy: 21.9 }, dpr));
    const joined = runs(d).filter(({ points }) => points.some(([x], i) => i > 0 && i < points.length - 2 && x > 137.3 && x < 140));
    expect(joined.length, `zoom ${zoom}`).toBeGreaterThan(0);
    expect(runs(d)).toHaveLength(7);
  }
});
it('follows the value being adjusted on that device only', () => {
  const tiles = [tile(0, 0, 200, 100, 12)];
  const { container } = render(<OinkProvider>
    <BlockedOutline device="self" percent={0} tiles={tiles} grid={plain} n={2} zIndex={1}/><BlockedOutline device="peer" percent={20} tiles={tiles} grid={plain} n={2} zIndex={1}/>
  </OinkProvider>);
  const paths = () => [...container.querySelectorAll('.scr__blocked path')].map(p => p.getAttribute('d'));
  expect(paths()).toEqual([blockedOutline(tiles, 20, 2)]);
  act(() => setCornerBlockDraft({ device: 'self', percent: 60 }));
  expect(paths()).toEqual([blockedOutline(tiles, 60, 2), blockedOutline(tiles, 20, 2)]);
  act(() => setCornerBlockDraft(null));
  expect(paths()).toHaveLength(1);
});
it.each([1, 3, 10, 50, 99, 100])('stays inside a rounded screen at %s %%', percent => {
  for (const [w, h] of [[320, 180], [40, 24], [18, 60]]) for (const n of [2, 4]) for (const r of [0, 12]) {
    const all = runs(blockedOutline([tile(0, 0, w, h, r)], percent, n)).flatMap(run => run.points);
    expect(all.length).toBeGreaterThan(0);
    for (const [x, y] of all) {
      expect(Math.min(x, w - x, y, h - y)).toBeGreaterThanOrEqual(BLOCKED_STROKE / 2 - .01);
    }
  }
});
