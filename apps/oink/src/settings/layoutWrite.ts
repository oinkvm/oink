import { useRef, useState } from 'react';
import { toast } from 'oink-ui';
import { api } from '../api/client';
import { agent } from '../api/store';
import { tr } from '../i18n';

/** Saves a setting stored with the layout. One layout write at a time; of the values set
 * meanwhile only the last counts. Returns the value being saved and the save function. */
export function useLayoutWrite<T extends {}>(label: string, save: (value: T) => Promise<unknown>, onSettled?: () => void): [T | null, (value: T) => Promise<void>] {
  const [saving, setSaving] = useState<T | null>(null);
  const next = useRef<T | null>(null);
  const running = useRef<Promise<void> | null>(null);
  const write = async () => {
    try {
      while (next.current !== null) {
        const value = next.current;
        next.current = null;
        await save(value);
      }
      await agent.query('layout', api.layout);
    } catch {
      next.current = null;
      toast.danger({ title: tr('无法更改「{0}」', label), description: tr('不可用') });
    } finally {
      running.current = null;
      setSaving(null);
      onSettled?.();
    }
  };
  return [saving, value => {
    next.current = value;
    setSaving(value);
    return running.current ??= write();
  }];
}
