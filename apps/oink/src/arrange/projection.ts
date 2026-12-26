import type { ArrangementSnapshot } from '../api/layoutProfiles';
import type { Placement, ScreenKey } from '../api/types';
import { HeldPreview } from './heldPreview';

type Send = (gesture: number, placements: Placement[], affected: ScreenKey[], ended: boolean, arrangement?: ArrangementSnapshot) => Promise<unknown>;

/** The neighbours drawn on real screen edges while the canvas is edited. */
export class LayoutProjectionPreview {
  private held: HeldPreview<{ placements: Placement[]; arrangement?: ArrangementSnapshot }>;
  constructor(send: Send) {
    // Empty affected means the complete group layout on every real screen.
    this.held = new HeldPreview((gesture, frame) => frame?.arrangement
      ? send(gesture, frame.placements, [], false, frame.arrangement)
      : send(gesture, frame?.placements ?? [], [], !frame));
  }
  get lingering() { return this.held.lingering; }
  update(placements: Placement[], arrangement?: ArrangementSnapshot) { this.held.update({ placements, arrangement }); }
  linger() { this.held.linger(); }
  end() { this.held.end(); }
  close() { this.held.close(); }
}
