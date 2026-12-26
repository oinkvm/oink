import type { DeviceCardsView } from '../api/cards';
import { GainControl } from './GainControl';
import { useDragCommit } from './dragCommit';

export function DeviceGain({ label, value, cards, save, onCommit }: {
  label: string;
  value: number;
  cards: DeviceCardsView | null;
  save: (gain: number) => void | Promise<void>;
  onCommit: (gain: number) => void;
}) {
  const drag = useDragCommit(cards, gain => {
    const write = save(gain);
    onCommit(gain);
    return write;
  });
  return <GainControl label={label} value={drag.draft ?? value} onChange={drag.change} onCommit={drag.finish}/>;
}
