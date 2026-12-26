import { SliderField } from './SliderField';

/** A pointer gain: 0.05 steps on the slider, 0.01 in the field. */
export function GainControl(props: {
  label: string;
  value: number;
  disabled?: boolean;
  onChange: (v: number) => void;
  onCommit: (v: number) => void;
}) {
  return <SliderField {...props} min={0.1} max={5} step={0.05} digits={2} unit="x"/>;
}
