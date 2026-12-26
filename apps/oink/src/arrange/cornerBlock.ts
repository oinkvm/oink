import { useSyncExternalStore } from 'react';
import type { DeviceKey } from '../api/types';
import type { Corner } from './geometry';
import type { Edges, PixelGrid } from './renderGeometry';

/** Width of the blocked edge drawn on the canvas, at every zoom. */
export const BLOCKED_STROKE = 2;

// The value being adjusted in Settings. Only the outline of this device
// reads it, so a drag repaints that line and nothing else.
let draft: { device: DeviceKey; percent: number } | null = null;
const listeners = new Set<() => void>();
export function setCornerBlockDraft(next: typeof draft) {
  if (next?.device === draft?.device && next?.percent === draft?.percent) return;
  draft = next;
  listeners.forEach(listener => listener());
}
/** The saved corner block of a device, or the one being adjusted right now. */
export function useCornerBlock(device: DeviceKey | undefined, saved: number): number {
  return useSyncExternalStore(
    listener => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    () => draft && draft.device === device ? draft.percent : saved,
  );
}

/** A screen's aligned edges in the arrangement, and its corner radii in canvas pixels. */
export interface OutlineTile { edges: Edges; radii: Record<Corner, number> }

type Point = [number, number];
/** A straight side of the outline, walked clockwise: 0 right along the top, 1 down
 * the right side, 2 left along the bottom, 3 up the left side. */
interface Side { dir: number; at: number; from: number; to: number }
const TURN: Corner[] = ['ne', 'se', 'sw', 'nw'];
const horizontal = (dir: number) => dir % 2 === 0;
const forward = (dir: number) => dir < 2 ? 1 : -1;

/** Closed outlines of the union of the tiles, inner edges removed. Tiles that only
 * meet at a corner keep separate outlines. */
function unionOutlines(edges: readonly Edges[]): Side[][] {
  const unique = (values: number[]) => [...new Set(values)].sort((a, b) => a - b);
  const xs = unique(edges.flatMap(e => [e[0], e[2]])), ys = unique(edges.flatMap(e => [e[1], e[3]]));
  const filled = (i: number, j: number) => i >= 0 && j >= 0 && i + 1 < xs.length && j + 1 < ys.length
    && edges.some(e => e[0] <= xs[i] && xs[i + 1] <= e[2] && e[1] <= ys[j] && ys[j + 1] <= e[3]);
  // Unit steps along the grid that have a tile on their right and none on their left.
  const steps = new Map<string, { dir: number; i: number; j: number }>();
  const key = (i: number, j: number, dir: number) => `${i},${j},${dir}`;
  const add = (i: number, j: number, dir: number) => steps.set(key(i, j, dir), { dir, i, j });
  for (let i = 0; i + 1 < xs.length; i++) for (let j = 0; j + 1 < ys.length; j++) {
    if (!filled(i, j)) continue;
    if (!filled(i, j - 1)) add(i, j, 0);
    if (!filled(i + 1, j)) add(i + 1, j, 1);
    if (!filled(i, j + 1)) add(i + 1, j + 1, 2);
    if (!filled(i - 1, j)) add(i, j + 1, 3);
  }
  const outlines: Side[][] = [];
  while (steps.size) {
    let { i, j, dir } = steps.values().next().value!;
    const sides: Side[] = [];
    for (let step = steps.get(key(i, j, dir)); step;) {
      steps.delete(key(i, j, dir));
      const from = horizontal(dir) ? xs[i] : ys[j];
      if (horizontal(dir)) i += forward(dir); else j += forward(dir);
      const to = horizontal(dir) ? xs[i] : ys[j], last = sides.at(-1);
      if (last?.dir === dir) last.to = to;
      else sides.push({ dir, at: horizontal(dir) ? ys[j] : xs[i], from, to });
      // Turning right first keeps two tiles that share only this corner apart.
      const turn = [1, 0, 3].map(t => (dir + t) % 4).find(d => steps.has(key(i, j, d)));
      step = turn === undefined ? undefined : steps.get(key(i, j, turn));
      if (turn !== undefined) dir = turn;
    }
    // The walk may have started in the middle of a side.
    if (sides.length > 1 && sides[0].dir === sides.at(-1)!.dir) sides[0].from = sides.pop()!.from;
    outlines.push(sides);
  }
  return outlines;
}

/** Blocked stretches of one outline side, merged where they touch. */
function blockedStretches(side: Side, tiles: readonly OutlineTile[], percent: number, zoom: number, eps: number): [number, number][] {
  const [a, b] = side.from < side.to ? [side.from, side.to] : [side.to, side.from];
  const [start, end]: [Corner, Corner] = ([['nw', 'ne'], ['ne', 'se'], ['sw', 'se'], ['nw', 'sw']] as const)[side.dir].slice() as [Corner, Corner];
  const parts = tiles.flatMap(({ edges: e, radii }): [number, number][] => {
    if ([e[1], e[2], e[3], e[0]][side.dir] !== side.at) return [];
    const [lo, hi] = horizontal(side.dir) ? [e[0], e[2]] : [e[1], e[3]];
    if (percent >= 100) return [[lo, hi]];
    // The rounding cuts off the edge's end: keep a short piece visible at tiny values.
    const reach = (c: Corner) => Math.min((hi - lo) / 2, Math.max((hi - lo) / 2 * percent / 100, (radii[c] * .3 + 3) / zoom));
    return [[lo, lo + reach(start)], [hi - reach(end), hi]];
  }).map(([lo, hi]): [number, number] => [Math.max(lo, a), Math.min(hi, b)]).filter(([lo, hi]) => hi - lo > eps).sort((p, q) => p[0] - q[0]);
  const merged: [number, number][] = [];
  for (const [lo, hi] of parts) {
    const last = merged.at(-1);
    if (last && lo <= last[1] + eps) last[1] = Math.max(last[1], hi);
    else merged.push([lo, hi]);
  }
  // At the outline's own corners the line turns inside the tile: include all of it.
  return merged.map(([lo, hi]) => [lo <= a + eps ? -Infinity : lo, hi >= b - eps ? Infinity : hi]);
}

/**
 * The line around the blocked stretches of one computer's screens: `percent` of
 * half of each screen edge, measured from both ends, except where the pointer can
 * cross to a sibling screen. Screens that touch share one outline, so the line
 * runs through their joints and turns at every corner without a gap. It is the
 * centre line of a stroke that lies just inside the screens. Joints and ends are
 * found in the arrangement and painted through `grid` like the screens themselves,
 * so rounding never moves one side of a joint away from the other.
 */
export function blockedOutline(tiles: readonly OutlineTile[], percent: number, n: number, grid: PixelGrid): string {
  const shown = tiles.filter(({ edges: e }) => e[2] > e[0] && e[3] > e[1]);
  if (percent <= 0 || !shown.length || !(grid.zoom > 0)) return '';
  const inset = BLOCKED_STROKE / 2;
  const eps = Math.max(...shown.map(({ edges: e }) => Math.max(e[2] - e[0], e[3] - e[1]))) * 1e-6;
  return unionOutlines(shown.map(tile => tile.edges)).map(sides => {
    const count = sides.length;
    const line = sides.map(s => (horizontal(s.dir) ? grid.y : grid.x)(s.at) + (s.dir === 0 || s.dir === 3 ? inset : -inset));
    /** Where the lines of side `k` and the next one cross, exactly. */
    const joint = (k: number): Point => {
      const next = (k + 1) % count;
      return horizontal(sides[k].dir) ? [line[next], line[k]] : [line[k], line[next]];
    };
    const convex = (k: number) => sides[(k + 1) % count].dir === (sides[k].dir + 1) % 4;
    const length = (k: number) => {
      const p = joint((k + count - 1) % count), q = joint(k);
      return Math.abs(q[0] - p[0]) + Math.abs(q[1] - p[1]);
    };
    /** The corner after side `k`: one point, or its arc from that side to the next. */
    const corners = sides.map((side, k): Point[] => {
      const p = joint(k), next = (k + 1) % count;
      if (!convex(k)) return [p];
      const c = TURN[side.dir], [ex, ey] = [c[1] === 'e' ? 2 : 0, c[0] === 's' ? 3 : 1];
      const vertex: Point = horizontal(side.dir) ? [side.to, side.at] : [side.at, side.to];
      const radius = Math.max(0, ...shown.map(({ edges: e, radii }) => e[ex] === vertex[0] && e[ey] === vertex[1] ? radii[c] : 0));
      const room = Math.min(length(k) / (convex((k + count - 1) % count) ? 2 : 1), length(next) / (convex(next) ? 2 : 1));
      const r = Math.min(radius - inset, room);
      if (r <= 0) return [p];
      const [ux, uy] = horizontal(side.dir) ? [forward(side.dir), 0] : [0, forward(side.dir)];
      const [vx, vy] = horizontal(side.dir) ? [0, forward(sides[next].dir)] : [forward(sides[next].dir), 0];
      const steps = 24;
      return Array.from({ length: steps + 1 }, (_, i): Point => {
        // Exact ends keep the arc on the lines of both sides.
        const along = i === steps ? 1 : Math.sin(i / steps * Math.PI / 2) ** (2 / n), across = i === 0 ? 1 : i === steps ? 0 : Math.cos(i / steps * Math.PI / 2) ** (2 / n);
        const back = r * (1 - along), side = r * (1 - across);
        return [p[0] - ux * back + vx * side, p[1] - uy * back + vy * side];
      });
    });

    const stretches = sides.map(side => blockedStretches(side, shown, percent, grid.zoom, eps));
    const reaches = (k: number, end: 'start' | 'end') =>
      stretches[k].some(([lo, hi]) => (forward(sides[k].dir) > 0) === (end === 'start') ? lo === -Infinity : hi === Infinity);
    // Around an inner corner the line runs on past the end of the side, onto the
    // next one. Where that side is open, it ends at the corner itself.
    const paintedStretches = (k: number) => {
      const side = sides[k], paint = horizontal(side.dir) ? grid.x : grid.y, previous = (k + count - 1) % count;
      const stopStart = !convex(previous) && !reaches(previous, 'end'), stopEnd = !convex(k) && !reaches((k + 1) % count, 'start');
      const [stopLow, stopHigh] = forward(side.dir) > 0 ? [stopStart, stopEnd] : [stopEnd, stopStart];
      return stretches[k].map(([lo, hi]) => [
        Number.isFinite(lo) ? paint(lo) : stopLow ? paint(Math.min(side.from, side.to)) : lo,
        Number.isFinite(hi) ? paint(hi) : stopHigh ? paint(Math.max(side.from, side.to)) : hi,
      ]);
    };

    // Walk the outline once, keeping the covered parts of every piece.
    const runs: Point[][] = [];
    let open = false, whole = true;
    sides.forEach((side, k) => {
      const before = corners[(k + count - 1) % count], after = corners[k];
      const points = [...before.slice((before.length - 1) / 2), ...after.slice(0, (after.length + 1) / 2)];
      const axis = horizontal(side.dir) ? 0 : 1;
      const covered = paintedStretches(k);
      if (side.dir > 1) covered.reverse();
      for (let i = 1; i < points.length; i++) {
        const p = points[i - 1], q = points[i], span = q[axis] - p[axis];
        const at = (v: number): Point => v === p[axis] ? p : v === q[axis] ? q
          : axis ? [p[0] + (q[0] - p[0]) * (v - p[1]) / span, v] : [v, p[1] + (q[1] - p[1]) * (v - p[0]) / span];
        let reached = false;
        for (const [lo, hi] of covered) {
          const from = Math.max(lo, Math.min(p[axis], q[axis])), to = Math.min(hi, Math.max(p[axis], q[axis]));
          if (from > to || from === to && span !== 0) continue;
          const [first, last] = span < 0 ? [at(to), at(from)] : [at(from), at(to)];
          if (first !== p) { open = false; whole = false; }
          if (open) runs.at(-1)!.push(last); else runs.push([first, last]);
          open = reached = last === q;
          if (!open) whole = false;
        }
        if (!reached) { open = false; whole = false; }
      }
    });
    if (!whole && open && runs.length > 1 && runs[0][0] === runs.at(-1)!.at(-1)) runs[0].unshift(...runs.pop()!.slice(0, -1));
    return runs.map(run => {
      const points = run.filter((p, i) => !i || p[0] !== run[i - 1][0] || p[1] !== run[i - 1][1]);
      return points.map(([x, y], i) => `${i ? 'L' : 'M'}${+x.toFixed(3)} ${+y.toFixed(3)}`).join('') + (whole ? 'Z' : '');
    }).join('');
  }).join('');
}
