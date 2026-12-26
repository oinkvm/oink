import { Segmented } from 'oink-ui';
import { api } from '../api/client';
import { useAgent } from '../api/store';
import type { CrossingResistance as Level } from '../api/types';
import { tr } from '../i18n';
import { useLayoutWrite } from './layoutWrite';

/** One level for the whole group, saved with the current layout. */
export function CrossingResistance({ label, onLog }: { label: string; onLog: (message: string) => void }) {
  const { layout } = useAgent();
  const [saving, save] = useLayoutWrite<Level>(label, api.setCrossingResistance);
  const options: { value: Level; label: string }[] = [
    { value: 'off', label: tr('resistance|无') },
    { value: 'medium', label: tr('resistance|中') },
    { value: 'high', label: tr('resistance|高') },
  ];
  return <Segmented<Level> size="sm" aria-label={label} disabled={!layout} options={options}
    value={saving ?? layout?.crossing_resistance ?? 'off'}
    onChange={level => {
      void save(level);
      onLog(tr('跨屏阻力 → {0}', options.find(o => o.value === level)?.label));
    }}/>;
}
