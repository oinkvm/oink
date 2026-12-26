import { useState } from 'react';
import { Input, Slider } from 'oink-ui';
import { formatFixed } from '../i18n';

/**
 * A slider and a number field showing the same value. The slider reports while
 * dragging and commits on release; the field commits on blur or Enter and
 * accepts either decimal separator. Typed values keep `digits` decimals and are
 * clamped to the slider's range.
 */
export function SliderField({ label, value, min, max, step, digits, unit, disabled, onChange, onCommit }: {
  label: string;
  value: number;
  min: number;
  max: number;
  step: number;
  digits: number;
  unit: string;
  disabled?: boolean;
  onChange: (v: number) => void;
  onCommit: (v: number) => void;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  const precision = 10 ** digits;
  const commit = () => {
    if (draft === null) return;
    setDraft(null);
    const n = parseFloat(draft.replace(',', '.'));
    if (!Number.isFinite(n)) return;
    const v = Math.min(max, Math.max(min, Math.round(n * precision) / precision));
    if (v === value) return;
    onChange(v);
    onCommit(v);
  };
  return <span className="setp__gain">
    <Slider aria-label={label} min={min} max={max} step={step} digits={digits} value={value} disabled={disabled}
      format={v => `${formatFixed(v, digits)}${unit}`} onChange={onChange} onChangeEnd={onCommit}/>
    <Input size="sm" className="setp__gain-input" aria-label={label} inputMode={digits ? 'decimal' : 'numeric'} suffix={unit} disabled={disabled}
      value={draft ?? formatFixed(value, digits)} onChange={v => setDraft(v.replace(/[^\d.,]/g, ''))} onBlur={commit}
      onKeyDown={e => { if (e.key === 'Enter') commit(); else if (e.key === 'Escape') setDraft(null); }}/>
  </span>;
}
