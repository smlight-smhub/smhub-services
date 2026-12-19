// Live values: a gentle number tween and a sparkline in inline SVG (no chart library).
import { useEffect, useRef, useState } from 'preact/hooks';
import { cx, reducedMotion } from './cx';
import s from './Live.module.css';

/** Moves smoothly to a new value over ~450 ms; instant with reduced motion or a hidden tab. */
export function useTween(target: number, ms = 450): number {
  const [v, setV] = useState(target);
  const current = useRef(target);
  useEffect(() => {
    if (!Number.isFinite(target)) {
      current.current = target;
      setV(target);
      return;
    }
    const from = current.current;
    if (!Number.isFinite(from) || from === target || reducedMotion() || document.hidden) {
      current.current = target;
      setV(target);
      return;
    }
    const start = performance.now();
    let raf = 0;
    const step = (now: number) => {
      const p = Math.min(1, (now - start) / ms);
      const eased = 1 - Math.pow(1 - p, 3);
      const x = from + (target - from) * eased;
      current.current = x;
      setV(x);
      if (p < 1) raf = requestAnimationFrame(step);
    };
    raf = requestAnimationFrame(step);
    return () => cancelAnimationFrame(raf);
  }, [target, ms]);
  return v;
}

/** A number that tweens to each new value; `format` turns it into text. */
export function Tween({ value, format, class: c }: { value: number; format: (v: number) => string; class?: string }) {
  const v = useTween(value);
  return <span class={c ? `num ${c}` : 'num'}>{format(v)}</span>;
}

/** A dashed line across a chart for a limit, and its value as text. */
export interface SparkLimit {
  value: number;
  label: string;
  tone: 'ok' | 'warn' | 'danger';
}

/**
 * A small line chart of recent values (0–max). Decorative: the current value
 * is always shown as text next to it.
 */
export function Sparkline({ values, max = 100, tone = 1, label }: { values: number[]; max?: number; tone?: 1 | 2; label?: string }) {
  return <Chart values={values} y={(v) => Math.max(0, Math.min(max, v)) / max} tone={tone} label={label} />;
}

/** The part of a {@link LimitChart}'s height that lies below its lowest limit. */
const BELOW_LIMITS = 0.38;

/**
 * A sparkline with limits (lowest first): a dashed line for each, and their values in a row under
 * it, each behind a piece of its line. Limits lie close together and far above the usual values,
 * so the scale has two parts: from `min` to the lowest limit, and wider from there to the highest.
 */
export function LimitChart({ values, min, limits, limitsLabel }: { values: number[]; min: number; limits: SparkLimit[]; limitsLabel: string }) {
  const low = limits[0]!.value;
  const high = limits.at(-1)!.value;
  const y = (v: number) => {
    if (high === low) return Math.max(0, Math.min(1, (v - min) / (low - min)));
    if (v <= low) return (Math.max(0, v - min) / (low - min)) * BELOW_LIMITS;
    return BELOW_LIMITS + (Math.min(1, (v - low) / (high - low)) * (1 - BELOW_LIMITS));
  };
  return (
    <>
      <Chart values={values} y={y} limits={limits} />
      <p class={s.limits}>
        <span>{limitsLabel}</span>
        {limits.map((l) => (
          <span key={l.value} class={cx('num', s.limitValue, s[l.tone])}>
            {l.label}
          </span>
        ))}
      </p>
    </>
  );
}

/** The drawing of both: `y` gives a value's height from 0 (bottom) to 1 (top). */
function Chart({ values, y, tone = 1, label, limits = [] }: { values: number[]; y: (v: number) => number; tone?: 1 | 2; label?: string; limits?: SparkLimit[] }) {
  const W = 120;
  const H = 36;
  if (!values.length) return <div class={s.spark} aria-hidden="true" />;
  const at = (v: number) => H - 2 - y(v) * (H - 4);
  // Until there is enough history the line starts flat at the first value,
  // so the chart spans its width from the first sample.
  const SPAN = 30;
  if (values.length < SPAN) values = [...Array<number>(SPAN - values.length).fill(values[0]!), ...values];
  const n = values.length;
  const step = W / (n - 1);
  const pts = values.map((v, i) => [i * step, at(v)] as const);
  const line = pts.map(([px, py], i) => `${i ? 'L' : 'M'}${px.toFixed(1)} ${py.toFixed(1)}`).join('');
  const area = `${line}L${W} ${H}L0 ${H}Z`;
  const last = pts[n - 1]!;
  return (
    <svg class={cx(s.spark, tone === 2 && s.tone2)} viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" aria-hidden={label ? undefined : 'true'} role={label ? 'img' : undefined} aria-label={label}>
      {limits.map((l) => (
        <line key={l.value} class={cx(s.limit, s[l.tone])} x1="0" x2={W} y1={at(l.value)} y2={at(l.value)} vector-effect="non-scaling-stroke" />
      ))}
      <path class={s.area} d={area} />
      <path class={s.line} d={line} vector-effect="non-scaling-stroke" />
      {/* a line without length and with round ends: a circle that the stretched picture does not flatten */}
      <path class={s.dot} d={`M${last[0]} ${last[1].toFixed(1)}h0`} vector-effect="non-scaling-stroke" />
    </svg>
  );
}

/** A ring showing a share (0–100), for compact cards. */
export function Ring({ value, size = 56, tone = 'accent' }: { value: number; size?: number; tone?: 'accent' | 'warn' | 'danger' }) {
  const v = useTween(value);
  const r = 15.5;
  const c = 2 * Math.PI * r;
  return (
    <svg class={`${s.ring} ${s[tone]}`} width={size} height={size} viewBox="0 0 36 36" aria-hidden="true">
      <circle class={s.track} cx="18" cy="18" r={r} />
      <circle class={s.value} cx="18" cy="18" r={r} stroke-dasharray={`${(Math.max(0, Math.min(100, v)) / 100) * c} ${c}`} />
    </svg>
  );
}
