import { useEffect, useRef, useState } from 'react';
import type { DeviceCardsView } from '../api/cards';

// Native close can destroy the main WebView without a DOM blur or React
// cleanup, including while the last save is still queued.
const drags = new Set<() => void>();
const writes = new Set<Promise<void>>();

/** Save every value still being dragged and wait until all writes finished. */
export async function flushDragCommits() {
  do {
    for (const finish of [...drags]) finish();
    await Promise.all(writes);
  } while (drags.size || writes.size);
}

/** Local draft of a value adjusted by dragging; only the last one is saved. */
export function useDragCommit(cards: DeviceCardsView | null, save: (value: number) => void | Promise<void>) {
  const [draft, setDraft] = useState<number | null>(null);
  const latest = useRef<number | null>(null);
  const registered = useRef<(() => void) | null>(null);
  const finish = () => {
    const value = latest.current;
    if (value === null) return;
    latest.current = null;
    if (registered.current) drags.delete(registered.current);
    registered.current = null;
    setDraft(null);
    const write = save(value);
    if (write) {
      const pending: Promise<void> = write.finally(() => { writes.delete(pending); });
      writes.add(pending);
    }
  };

  // A remote pointer may disappear without a local pointerup. Save what was
  // shown at disconnect; a later release without further movement is a no-op.
  const previous = useRef(cards);
  useEffect(() => {
    const before = previous.current;
    previous.current = cards;
    if (latest.current !== null && before?.cards.some(old =>
      old.section === 'online' && !cards?.cards.some(now => now.device === old.device && now.section === 'online')
    )) finish();
  }, [cards]);

  return {
    draft,
    change: (value: number) => {
      latest.current = value;
      if (registered.current) drags.delete(registered.current);
      registered.current = finish;
      drags.add(finish);
      setDraft(value);
    },
    finish,
  };
}
