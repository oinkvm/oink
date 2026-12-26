import { useState } from 'react';
import type { ReactNode } from 'react';
import { Icon, Input, toast } from 'oink-ui';
import { api } from '../api/client';
import { agent, useAgent } from '../api/store';
import { tr } from '../i18n';

/** Characters; the backend applies the same limit. */
export const DEVICE_NAME_LIMIT = 50;

/**
 * This device's name: saved on Enter or blur, restored by Escape. An empty field
 * shows the computer name and saves "follow the computer name". A name over the
 * limit stays in the field, unsaved, with the reason in the row's description.
 */
export function useDeviceName(label: string): { node: ReactNode; desc?: ReactNode } {
  const { overview } = useAgent();
  const [draft, setDraft] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const current = overview?.this_device.name ?? '';
  const name = draft?.trim() ?? current;
  const tooLong = name !== current && [...name].length > DEVICE_NAME_LIMIT;
  const save = async () => {
    if (draft === null || tooLong || saving) return;
    if (name === current) { setDraft(null); return; }
    setSaving(true);
    try {
      await api.setDeviceName(name || null);
      // The changed overview is also pushed; read it now so the old name does not flash.
      await agent.refresh('overview', api.overview).catch(() => {});
    } catch { toast.danger({ title: tr('无法更改「{0}」', label), description: tr('不可用') }); }
    finally { setSaving(false); setDraft(null); }
  };
  return {
    desc: tooLong ? <span className="setp__sc-err"><Icon name="alert"/>{tr('名称最多 {0} 个字符', DEVICE_NAME_LIMIT)}</span> : undefined,
    node: <Input size="sm" className="setp__device-name" aria-label={label} spellCheck={false} placeholder={overview?.computer_name}
      value={draft ?? current} invalid={tooLong} onChange={setDraft} onBlur={() => { void save(); }}
      onKeyDown={e => {
        // Enter that confirms an input-method candidate; WebKit reports only the key code.
        if (e.nativeEvent.isComposing || e.keyCode === 229) return;
        if (e.key === 'Enter') void save(); else if (e.key === 'Escape') setDraft(null);
      }}/>,
  };
}
