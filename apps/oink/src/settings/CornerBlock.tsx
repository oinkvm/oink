import { useEffect, useRef, useState } from 'react';
import { api } from '../api/client';
import { useAgent } from '../api/store';
import { setCornerBlockDraft } from '../arrange/cornerBlock';
import { HeldPreview } from '../arrange/heldPreview';
import { useDragCommit } from './dragCommit';
import { useLayoutWrite } from './layoutWrite';
import { SliderField } from './SliderField';

/** This device's corner block, saved with the current layout. While it is being
 * adjusted, the canvas follows and the device's real screens show the blocked edges. */
export function CornerBlock({ label }: { label: string }) {
  const { layout, overview, cards } = useAgent();
  const device = overview?.this_device.id;
  const own = layout?.geometry.screens.find(screen => screen.key.device === device);
  const [preview] = useState(() => new HeldPreview<number>((_, percent) => api.previewCornerBlock(percent)));
  useEffect(() => () => { preview.close(); setCornerBlockDraft(null); }, [preview]);

  const adjusting = useRef(false);
  const [saving, save] = useLayoutWrite(label, api.setCornerBlock, () => {
    if (!adjusting.current) setCornerBlockDraft(null);
  });
  const drag = useDragCommit(cards, percent => {
    adjusting.current = false;
    preview.linger();
    return save(percent);
  });
  return <SliderField label={label} min={0} max={100} step={1} digits={0} unit="%" disabled={!own}
    value={drag.draft ?? saving ?? own?.corner_block ?? 0}
    onChange={percent => {
      adjusting.current = true;
      preview.update(percent);
      if (device) setCornerBlockDraft({ device, percent });
      drag.change(percent);
    }} onCommit={drag.finish}/>;
}
