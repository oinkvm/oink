import { blockedOutline, useCornerBlock, type OutlineTile } from './cornerBlock';
import type { PixelGrid } from './renderGeometry';

/** Red line where the pointer cannot leave a computer, around all its screens. */
export function BlockedOutline({ device, percent, tiles, grid, n, zIndex }: {
  device: string | undefined;
  percent: number;
  tiles: readonly OutlineTile[];
  grid: PixelGrid;
  n: number;
  zIndex: number;
}) {
  const d = blockedOutline(tiles, useCornerBlock(device, percent), n, grid);
  return d ? <svg className="scr__blocked" aria-hidden style={{ zIndex }}><path d={d}/></svg> : null;
}
