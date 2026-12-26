import type { Camera, Rect } from './geometry';

/** Round shared edges, not independent widths, so touching screens stay flush.
 * Paint touching screens from `alignEdges`: an edge right between two physical
 * pixels must not round differently for each of them. */
export function projectScreenRect(rect: Rect, camera: Camera, pixelRatio: number, origin = { x: 0, y: 0 }): Rect {
    return paintEdges([rect.x, rect.y, rect.x + rect.w, rect.y + rect.h], pixelGrid(camera, pixelRatio, origin));
}

/** `[left, top, right, bottom]` */
export type Edges = readonly [number, number, number, number];

/** How far apart two edges of these screens may lie and still count as one. */
export const edgeTolerance = (rects: readonly Rect[]) => Math.max(0, ...rects.map(r => Math.max(r.w, r.h))) * 1e-6;

function snapTogether(values: readonly number[], eps: number): number[] {
    const order = values.map((_, i) => i).sort((a, b) => values[a] - values[b]);
    const result = [...values];
    order.forEach((index, i) => {
        if (i && values[index] - values[order[i - 1]] <= eps) result[index] = result[order[i - 1]];
    });
    return result;
}
/** Screen edges in which coinciding ones are the same number, free of arithmetic noise. */
export function alignEdges(rects: readonly Rect[]): Edges[] {
    const eps = edgeTolerance(rects);
    const x = snapTogether(rects.flatMap(r => [r.x, r.x + r.w]), eps);
    const y = snapTogether(rects.flatMap(r => [r.y, r.y + r.h]), eps);
    return rects.map((_, i) => [x[2 * i], y[2 * i], x[2 * i + 1], y[2 * i + 1]]);
}

/** Maps arrangement coordinates to canvas pixels on whole physical pixels. The
 * canvas can itself sit on a fractional pixel during sidebar motion. */
export interface PixelGrid { x: (value: number) => number; y: (value: number) => number; zoom: number }
export function pixelGrid(camera: Camera, pixelRatio: number, origin = { x: 0, y: 0 }): PixelGrid {
    const snap = (value: number, offset: number) => Math.round((value + offset) * pixelRatio) / pixelRatio - offset;
    return { x: v => snap(camera.ox + v * camera.zoom, origin.x), y: v => snap(camera.oy + v * camera.zoom, origin.y), zoom: camera.zoom };
}
export function paintEdges([left, top, right, bottom]: Edges, grid: PixelGrid): Rect {
    const [x, y] = [grid.x(left), grid.y(top)];
    return { x, y, w: Math.max(0, grid.x(right) - x), h: Math.max(0, grid.y(bottom) - y) };
}
