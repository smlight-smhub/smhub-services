// A labelled range slider (the browser's own) that saves when it is let go. It stays where the
// user put it until the hub's answer shows the same value: following the old value meanwhile
// would make it jump back for a moment, and would swallow quick presses of the arrow keys.
import { useEffect, useId, useRef, useState } from 'preact/hooks';
import s from './Slider.module.css';

/** After the hub has answered, its value may still follow (ESPHome reports a change later). */
const REPORT_MS = 1500;

export function Slider({
  label,
  value,
  min = 0,
  max = 100,
  step = 1,
  format,
  onValue,
  disabled,
}: {
  label: string;
  value: number;
  min?: number;
  max?: number;
  step?: number;
  /** The value as people read it, e.g. "40 %". */
  format: (v: number) => string;
  /** Saves a value the slider was let go at. Answers undefined when the hub refused it. */
  onValue: (v: number) => Promise<unknown>;
  disabled?: boolean;
}) {
  const id = useId();
  /** Where the user put it, while the hub does not show the same yet. */
  const [held, setHeld] = useState<number | null>(null);
  const moving = useRef(false);
  const saving = useRef(false);
  /** Moved again while a save was on its way: saved next, so the last value is the last one sent. */
  const next = useRef<number | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const follow = () => {
    clearTimeout(timer.current);
    setHeld(null);
  };
  useEffect(() => () => clearTimeout(timer.current), []);
  useEffect(() => {
    if (held !== null && held === value && !moving.current && !saving.current) follow();
  }, [held, value]);

  const save = async (v: number) => {
    clearTimeout(timer.current);
    next.current = v;
    if (saving.current) return;
    saving.current = true;
    let answer: unknown;
    while (next.current !== null) {
      const want = next.current;
      next.current = null;
      answer = await onValue(want);
    }
    saving.current = false;
    if (moving.current) return;
    if (answer === undefined) follow();
    else timer.current = setTimeout(follow, REPORT_MS);
  };
  /** Let go without a change (back where it was): there is nothing to save. */
  const letGo = () =>
    setTimeout(() => {
      if (!moving.current) return;
      moving.current = false;
      if (!saving.current) follow();
    });

  const shown = held ?? value;
  const text = format(shown);
  return (
    <div class={s.slider}>
      <div class={s.head}>
        <label for={id} class={s.label}>
          {label}
        </label>
        <output for={id} class={`${s.value} num`}>
          {text}
        </output>
      </div>
      <input
        id={id}
        type="range"
        class={s.range}
        min={min}
        max={max}
        step={step}
        value={shown}
        disabled={disabled}
        aria-valuetext={text}
        onInput={(e) => {
          moving.current = true;
          setHeld(Number((e.currentTarget as HTMLInputElement).value));
        }}
        onChange={(e) => {
          moving.current = false;
          void save(Number((e.currentTarget as HTMLInputElement).value));
        }}
        onPointerUp={letGo}
        onPointerCancel={letGo}
        onBlur={letGo}
      />
    </div>
  );
}
