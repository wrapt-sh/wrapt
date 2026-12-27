import { max, min } from 'd3-array';
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
} from 'react';
import { ChartFrame, type ChartView } from './ChartFrame';
import { srOnly as SR_ONLY } from './internal';
import { formatCompact, formatDay, formatDayFull, formatNumber } from './format';
import { niceTicks } from './scale';

/** One stacked series: positive values stack up from zero, negative values down. */
export interface BarSeries {
  id: string;
  /** Untrusted text: a React text node only. */
  label: string;
  /** A CSS colour, normally a token (`var(--mv-new)`, `var(--s1)`). */
  color: string;
  /** One value per x. */
  values: readonly number[];
}

/** The net of a bar, drawn as a dark line across it (MRR movements) and listed last. */
export interface BarNet {
  label: string;
  values: readonly number[];
}

const L = 52;
const R = 14;
const TOP = 10;
const BOTTOM = 24;
const GAP = 1;

function useThrottled(value: string, ms: number): string {
  const [shown, setShown] = useState(value);
  const last = useRef(0);
  useEffect(() => {
    const wait = last.current + ms - Date.now();
    if (wait <= 0) {
      last.current = Date.now();
      setShown(value);
      return undefined;
    }
    const timer = setTimeout(() => {
      last.current = Date.now();
      setShown(value);
    }, wait);
    return () => {
      clearTimeout(timer);
    };
  }, [value, ms]);
  return shown;
}

/** The mockup's `barSeg`: a rectangle with the outer corners rounded to at most 4 px. */
function segmentPath(x: number, y: number, w: number, h: number, round: 'top' | 'bottom' | null) {
  const r = Math.min(4, h, w / 2);
  if (round === 'top')
    return `M${String(x)} ${String(y + h)}V${String(y + r)}Q${String(x)} ${String(y)} ${String(x + r)} ${String(y)}H${String(x + w - r)}Q${String(x + w)} ${String(y)} ${String(x + w)} ${String(y + r)}V${String(y + h)}Z`;
  if (round === 'bottom')
    return `M${String(x)} ${String(y)}V${String(y + h - r)}Q${String(x)} ${String(y + h)} ${String(x + r)} ${String(y + h)}H${String(x + w - r)}Q${String(x + w)} ${String(y + h)} ${String(x + w)} ${String(y + h - r)}V${String(y)}Z`;
  return `M${String(x)} ${String(y)}H${String(x + w)}V${String(y + h)}H${String(x)}Z`;
}

const signedAxis = (n: number): string => (n < 0 ? '−' : '') + formatCompact(Math.abs(n));

/**
 * Stacked bars over time with an optional net line (ADR-0023; the mockup's `movementChart` and
 * `cashChart`). Positives stack up and negatives down from the zero line; with `net` a dark tick
 * marks each bar's net. The tooltip, the keyboard reading (←/→, Home/End, Esc), the live region,
 * the figure summary and the Chart / Table views follow `TimeSeriesChart`. Every colour is a CSS
 * variable and every label a React text node.
 */
export function StackedBarChart({
  title,
  hideTitle,
  x,
  xFormat = formatDay,
  xFormatFull = formatDayFull,
  xHeader = 'Day',
  series,
  net,
  valueFormat = formatNumber,
  axisFormat = signedAxis,
  height = 240,
  view,
  onViewChange,
}: {
  title: string;
  hideTitle?: boolean;
  /** One entry per bar (an ISO day or the first day of the bucket), oldest first. */
  x: readonly string[];
  xFormat?: (x: string) => string;
  xFormatFull?: (x: string) => string;
  /** The first column of the table view. */
  xHeader?: string;
  series: readonly BarSeries[];
  net?: BarNet | undefined;
  /** Tooltip, table and summary values. */
  valueFormat?: (n: number) => string;
  axisFormat?: (n: number) => string;
  height?: number;
  view?: ChartView;
  onViewChange?: (view: ChartView) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const tip = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(600);
  const [active, setActive] = useState<{ i: number; y: number } | null>(null);

  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return undefined;
    const measure = (): void => {
      setWidth(Math.max(60, el.clientWidth || 600));
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return undefined;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => {
      observer.disconnect();
    };
  }, [view]);

  const n = x.length;
  const w = width;
  const iw = w - L - R;
  const ih = height - TOP - BOTTOM;
  const stackUp = (i: number): number =>
    series.reduce((s, a) => s + Math.max(0, a.values[i] ?? 0), 0);
  const stackDown = (i: number): number =>
    series.reduce((s, a) => s + Math.min(0, a.values[i] ?? 0), 0);
  const idx = Array.from({ length: n }, (_, i) => i);
  const peakUp = max(idx, stackUp) ?? 0;
  const peakDown = min(idx, stackDown) ?? 0;
  const ticks = niceTicks(peakDown < 0 ? peakDown * 1.1 : 0, Math.max(1, peakUp) * 1.05, 5);
  const lo = ticks[0] ?? 0;
  const hi = ticks[ticks.length - 1] ?? 1;
  const yOf = (v: number): number => TOP + ((hi - v) / (hi - lo || 1)) * ih;
  const band = iw / Math.max(1, n);
  const bw = Math.max(3, Math.min(24, band * 0.56));
  const xc = (i: number): number => L + band * (i + 0.5);
  const every = Math.max(1, Math.ceil(n / Math.max(2, Math.floor(iw / 44))));
  const labels: number[] = [];
  for (let i = n - 1; i >= 0; i -= every) labels.push(i);

  const rowText = (i: number): string => {
    const parts = series.map((s) => `${s.label} ${valueFormat(s.values[i] ?? 0)}`);
    if (net) parts.push(`${net.label} ${valueFormat(net.values[i] ?? 0)}`);
    return `${xFormatFull(x[i] ?? '')}: ${parts.join(', ')}`;
  };
  const live = useThrottled(active === null ? '' : rowText(active.i), 300);

  useLayoutEffect(() => {
    if (active === null || !tip.current) return;
    const px = xc(active.i);
    const tw = tip.current.offsetWidth;
    tip.current.style.left = `${String(px + 14 + tw > w ? px - tw - 14 : px + 14)}px`;
    tip.current.style.top = `${String(Math.max(0, active.y - 30))}px`;
  });

  function onMove(event: MouseEvent<HTMLDivElement>): void {
    const svg = box.current?.querySelector('svg');
    if (!svg || n === 0) return;
    const r = svg.getBoundingClientRect();
    const px = event.clientX - r.left;
    const py = event.clientY - r.top;
    if (px < L - 6 || px > L + iw + 6 || py < TOP - 2 || py > height - 20) {
      setActive(null);
      return;
    }
    setActive({ i: Math.max(0, Math.min(n - 1, Math.floor((px - L) / band))), y: py });
  }

  function onKey(event: KeyboardEvent<HTMLDivElement>): void {
    if (n === 0) return;
    const at = active?.i ?? n - 1;
    let next: number | null = null;
    if (event.key === 'ArrowRight') next = Math.min(n - 1, active === null ? n - 1 : at + 1);
    else if (event.key === 'ArrowLeft') next = Math.max(0, at - 1);
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = n - 1;
    else if (event.key === 'Escape') {
      setActive(null);
      return;
    }
    if (next === null) return;
    event.preventDefault();
    setActive({ i: next, y: yOf(net?.values[next] ?? stackUp(next)) });
  }

  // The summary reads the net (or, without one, the total of each bar).
  const summaryLabel = net?.label ?? 'Total';
  const summaryValues = idx.map((i) => net?.values[i] ?? stackUp(i) + stackDown(i));
  const lowest = min(summaryValues);
  const highest = max(summaryValues);
  const peakAt = highest === undefined ? -1 : summaryValues.indexOf(highest);
  const summary =
    n === 0 || lowest === undefined || highest === undefined
      ? `${title}: no data.`
      : `${summaryLabel}, ${xFormat(x[0] ?? '')} – ${xFormat(x[n - 1] ?? '')}: min ${valueFormat(lowest)}, max ${valueFormat(highest)} (${xFormat(x[peakAt] ?? '')}), last ${valueFormat(summaryValues[n - 1] ?? 0)}.`;
  const table = {
    columns: [xHeader, ...series.map((s) => s.label), ...(net ? [net.label] : [])],
    rows: idx.map((i) => [
      xFormatFull(x[i] ?? ''),
      ...series.map((s) => valueFormat(s.values[i] ?? 0)),
      ...(net ? [valueFormat(net.values[i] ?? 0)] : []),
    ]),
  };

  return (
    <ChartFrame
      title={title}
      {...(hideTitle === undefined ? {} : { hideTitle })}
      summary={summary}
      table={table}
      height={height}
      {...(view === undefined ? {} : { view })}
      {...(onViewChange === undefined ? {} : { onViewChange })}
    >
      {/* The plot is a focusable group read with the arrow keys (ADR-0023 "Keyboard and screen readers"). */}
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions */}
      <div
        ref={box}
        role="group"
        aria-label={`${title} chart. Use the left and right arrow keys to read each bar.`}
        // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
        tabIndex={0}
        style={{ position: 'relative', width: '100%', minHeight: 40, height }}
        onMouseMove={onMove}
        onMouseLeave={() => {
          setActive(null);
        }}
        onKeyDown={onKey}
        onFocus={(event) => {
          if (event.target === event.currentTarget && active === null && n > 0) {
            setActive({ i: n - 1, y: yOf(net?.values[n - 1] ?? stackUp(n - 1)) });
          }
        }}
        onBlur={() => {
          setActive(null);
        }}
      >
        <svg
          width={w}
          height={height}
          viewBox={`0 0 ${String(w)} ${String(height)}`}
          aria-hidden="true"
          style={{ display: 'block', overflow: 'visible', outline: 'none' }}
        >
          {ticks.map((t) => (
            <g key={t}>
              <line
                x1={L}
                x2={w - R}
                y1={yOf(t)}
                y2={yOf(t)}
                style={{ stroke: t === 0 ? 'var(--axis)' : 'var(--grid)' }}
              />
              <text
                x={L - 8}
                y={yOf(t) + 4}
                textAnchor="end"
                style={{ fill: 'var(--fg-3)', fontSize: 11 }}
              >
                {axisFormat(t)}
              </text>
            </g>
          ))}
          {labels.map((i) => (
            <text
              key={i}
              x={xc(i)}
              y={height - 6}
              textAnchor="middle"
              style={{ fill: 'var(--fg-3)', fontSize: 11 }}
            >
              {xFormat(x[i] ?? '')}
            </text>
          ))}
          {idx.map((i) => {
            const bx = xc(i) - bw / 2;
            const up = series.filter((s) => (s.values[i] ?? 0) > 0);
            const down = series.filter((s) => (s.values[i] ?? 0) < 0);
            let base = 0;
            const bars = up.map((s, j) => {
              const v = s.values[i] ?? 0;
              const last = j === up.length - 1;
              const top = yOf(base + v);
              const bottom = yOf(base);
              base += v;
              return (
                <path
                  key={s.id}
                  data-series={s.id}
                  d={segmentPath(
                    bx,
                    top + (last ? 0 : GAP),
                    bw,
                    Math.max(0.5, bottom - top - (last ? GAP : 2 * GAP)),
                    last ? 'top' : null,
                  )}
                  style={{ fill: s.color }}
                />
              );
            });
            base = 0;
            const below = down.map((s, j) => {
              const v = s.values[i] ?? 0;
              const last = j === down.length - 1;
              const top = yOf(base);
              const bottom = yOf(base + v);
              base += v;
              return (
                <path
                  key={s.id}
                  data-series={s.id}
                  d={segmentPath(
                    bx,
                    top + GAP,
                    bw,
                    Math.max(0.5, bottom - top - (last ? GAP : 2 * GAP)),
                    last ? 'bottom' : null,
                  )}
                  style={{ fill: s.color }}
                />
              );
            });
            const netValue = net?.values[i];
            return (
              <g key={x[i]}>
                {bars}
                {below}
                {netValue === undefined ? null : (
                  <line
                    data-net=""
                    x1={bx - 4}
                    x2={bx + bw + 4}
                    y1={yOf(netValue)}
                    y2={yOf(netValue)}
                    style={{ stroke: 'var(--fg)', strokeWidth: 2, strokeLinecap: 'round' }}
                  />
                )}
              </g>
            );
          })}
          {active !== null ? (
            <line
              x1={xc(active.i)}
              x2={xc(active.i)}
              y1={TOP}
              y2={height - BOTTOM}
              style={{ stroke: 'var(--fg-3)', strokeWidth: 1 }}
            />
          ) : null}
        </svg>
        {active !== null && x[active.i] !== undefined ? (
          <div
            ref={tip}
            role="tooltip"
            style={{
              position: 'absolute',
              pointerEvents: 'none',
              zIndex: 5,
              minWidth: 120,
              padding: '7px 9px',
              border: '1px solid var(--line-2)',
              borderRadius: 6,
              background: 'var(--surface)',
              boxShadow: 'var(--shadow)',
              fontSize: 12,
              lineHeight: 1.45,
              whiteSpace: 'nowrap',
            }}
          >
            <b style={{ fontWeight: 600 }}>{xFormatFull(x[active.i] ?? '')}</b>
            {[
              ...series.map((s) => ({
                id: s.id,
                label: s.label,
                color: s.color,
                value: s.values[active.i] ?? 0,
              })),
              ...(net
                ? [
                    {
                      id: 'net',
                      label: net.label,
                      color: 'var(--fg)',
                      value: net.values[active.i] ?? 0,
                    },
                  ]
                : []),
            ].map((row) => (
              <div key={row.id}>
                <span
                  style={{
                    display: 'inline-block',
                    width: 8,
                    height: 2,
                    marginRight: 6,
                    borderRadius: 1,
                    verticalAlign: 'middle',
                    background: row.color,
                  }}
                />
                {row.label}: <b style={{ fontWeight: 600 }}>{valueFormat(row.value)}</b>
              </div>
            ))}
          </div>
        ) : null}
        <div role="status" aria-live="polite" style={SR_ONLY}>
          {live}
        </div>
      </div>
    </ChartFrame>
  );
}
