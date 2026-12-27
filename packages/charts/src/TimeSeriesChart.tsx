import { localPoint } from '@visx/event';
import { Area, LinePath } from '@visx/shape';
import {
  useMemo,
  useRef,
  useState,
  type FocusEvent,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
} from 'react';
import { ChartFrame, type ChartFrameProps, type ChartTable, type LegendItem } from './ChartFrame';
import {
  formatDay,
  formatDayFull,
  resolveFormat,
  toTime,
  type DateOptions,
  type Grain,
  type ValueFormat,
  type XValue,
} from './format';
import { useElementWidth, useThrottledText } from './hooks';
import { runsOf, slotColor, srOnly, type Slot } from './internal';
import { lttb, maxPointsFor } from './lttb';
import { linearScale, nearestIndex, thinLabels, timeScale, yDomain } from './scale';
import { summarizeSeriesSet } from './summary';

export interface TimeSeriesPoint {
  /** An ISO day, `2026-10-08`, an ISO date-time or a `Date`. */
  x: XValue;
  /** `null` breaks the line; it is never interpolated. */
  y: number | null;
}

export interface TimeSeries {
  id: string;
  /** Untrusted text: rendered as a React text node only. */
  label: string;
  /** 1..6 are `--s1..--s6`, assigned by entity, never by rank; `other` is the grey fold-in. */
  slot: Slot;
  data: readonly TimeSeriesPoint[];
}

/** A measure shown in the tooltip, the live region and the table, but not drawn (one y-axis). */
export interface TooltipMeasure {
  label: string;
  /** One value per x, in the order of the x positions. */
  values: readonly (number | null)[];
}

export interface ChartAnnotation {
  at: XValue;
  /** The entity key the marker opens, for example `T-197`; none for a marker that opens nothing. */
  ref?: string | undefined;
  label: string;
  /**
   * Text for the marker instead of its number, for example `v2` for a definition change. Such a
   * marker is drawn dashed and is not counted in the numbering of the others.
   */
  mark?: string | undefined;
  /** Not clickable (for example a change the caller may not open); still drawn. */
  inert?: boolean | undefined;
}

export interface TimeSeriesChartProps extends Pick<
  ChartFrameProps,
  | 'title'
  | 'subtitle'
  | 'hideTitle'
  | 'summary'
  | 'status'
  | 'emptyMessage'
  | 'errorMessage'
  | 'onRetry'
  | 'refetching'
  | 'variant'
  | 'view'
  | 'onViewChange'
> {
  series: readonly TimeSeries[];
  /** Shown in the tooltip, the live region and the table, not drawn. */
  extras?: readonly TooltipMeasure[];
  grain?: Grain;
  height?: number;
  /** A fixed width in px; by default the chart fills its container. */
  width?: number;
  /** A 10% fill under the line; single series only. On by default. */
  area?: boolean;
  /** Summary, tooltip and table values; the default is `number`. */
  yFormat?: ValueFormat;
  /** The y-axis tick labels; the default is `compact`. */
  yAxisFormat?: ValueFormat;
  y?: { min?: number; max?: number; ticks?: number };
  /**
   * `tz` is the zone for instants (calendar dates are always UTC). `year` adds the year to a day's
   * tooltip and table label. `label` replaces the axis, tooltip and table text of an x position,
   * for categorical axes such as retention periods (`W0`..`W7`) drawn on consecutive dates; it
   * gets the position's index.
   */
  x?: { tz?: string; year?: boolean; label?: (x: XValue, index: number) => string };
  /** The y-axis tick labels as a function; wins over `yAxisFormat` (DT7c revenue charts). */
  axisFormat?: (n: number) => string;
  /** The x-axis labels as a function; wins over the default date label, `x.label` wins over it. */
  xFormat?: (x: string) => string;
  /** The x in the tooltip, the live region and the table; wins over the default full label. */
  xFormatFull?: (x: string) => string;
  /** The previous period, drawn dashed in `--fg-3`; point i lines up with point i of the first series. */
  compare?: { label: string; data: readonly TimeSeriesPoint[] };
  annotations?: readonly ChartAnnotation[];
  onAnnotationClick?: (annotation: ChartAnnotation, index: number) => void;
  /** Rendered in the marker's popup, so the module can show an `EntityChip`. */
  renderAnnotationTooltip?: (annotation: ChartAnnotation, index: number) => ReactNode;
  /** Labels at the line ends; ignored with more than four series. */
  endLabels?: boolean;
}

const PAD_L = 44;
const PAD_B = 24;

interface Row {
  t: number;
  raw: XValue;
}

/**
 * A line (and, for one series, area) chart over time (ADR-0023). SVG painted with CSS variables, a
 * snapping crosshair with a React tooltip, keyboard reading (the plot is focusable; ←/→, Home/End
 * move the crosshair, Esc hides it; a polite live region announces the value), numbered annotation
 * markers, the figure summary and the Chart / Table views through `ChartFrame`.
 */
export function TimeSeriesChart(props: TimeSeriesChartProps) {
  const {
    series,
    extras = [],
    grain = 'day',
    height = 240,
    x: xOpts,
    y: yOpts,
    area = true,
    yFormat = 'number',
    yAxisFormat = 'compact',
    compare,
    annotations = [],
    axisFormat,
    xFormat,
    xFormatFull,
    onAnnotationClick,
    renderAnnotationTooltip,
    endLabels,
    ...frame
  } = props;
  const tz = xOpts?.tz;
  const xLabelOpt = xOpts?.label;
  const fullLabel = (raw: XValue, index: number): string =>
    xLabelOpt
      ? xLabelOpt(raw, index)
      : xFormatFull
        ? xFormatFull(String(raw))
        : formatDayFull(raw, dateOpts);
  const axisLabel = (raw: XValue, index: number): string =>
    xLabelOpt ? xLabelOpt(raw, index) : xFormat ? xFormat(String(raw)) : formatDay(raw, dateOpts);
  const dateOpts: DateOptions = { grain, tz, year: xOpts?.year };
  const yfmt = axisFormat ?? resolveFormat(yAxisFormat);
  const tipfmt = resolveFormat(yFormat);
  const extrafmt = resolveFormat('number');

  const model = useMemo(() => {
    const byTime = new Map<number, XValue>();
    for (const s of series) for (const p of s.data) byTime.set(toTime(p.x), p.x);
    const rows: Row[] = [...byTime.entries()]
      .sort((a, b) => a[0] - b[0])
      .map(([t, raw]) => ({ t, raw }));
    const lookup = series.map((s) => new Map(s.data.map((p) => [toTime(p.x), p.y] as const)));
    const cmp = compare ? compare.data.map((p) => p.y) : [];
    const values = [...series.flatMap((s) => s.data.map((p) => p.y)), ...cmp].filter(
      (v): v is number => v != null,
    );
    return { rows, lookup, cmp, values };
  }, [series, compare]);

  const hasData = model.values.length > 0;
  const status = frame.status ?? (hasData ? 'ready' : 'empty');

  const { ref: widthRef, width } = useElementWidth(props.width);
  const svgRef = useRef<SVGSVGElement>(null);
  const [active, setActive] = useState<number | null>(null);
  const [tipTop, setTipTop] = useState<number | null>(null);
  const [hoverAnn, setHoverAnn] = useState<number | null>(null);

  // Numbers count only the markers without their own text.
  const numbers = (() => {
    let n = 0;
    return annotations.map((a) => (a.mark === undefined ? ++n : 0));
  })();

  const showEnd = (endLabels ?? false) && series.length <= 4;
  const padR = showEnd ? 92 : 14;
  const padT = annotations.length ? 28 : 10;
  const iw = Math.max(10, width - PAD_L - padR);
  const ih = Math.max(10, height - padT - PAD_B);

  const yd = useMemo(
    () => yDomain(model.values, { min: yOpts?.min, max: yOpts?.max, count: yOpts?.ticks }),
    [model.values, yOpts?.min, yOpts?.max, yOpts?.ticks],
  );
  const rows = model.rows;
  const first = rows[0]?.t ?? 0;
  const last = rows[rows.length - 1]?.t ?? 1;
  const xScale = useMemo(() => timeScale([first, last], [PAD_L, PAD_L + iw]), [first, last, iw]);
  const yScale = useMemo(
    () => linearScale([yd.lo, yd.hi], [padT + ih, padT]),
    [yd.lo, yd.hi, padT, ih],
  );
  const X = (t: number) => xScale(new Date(t));
  const Y = (v: number) => yScale(v);
  const baseY = Y(yd.lo);

  const tipIndex = active != null && rows.length ? Math.min(active, rows.length - 1) : null;

  const entries = useMemo(() => {
    if (tipIndex == null) return [];
    const row = rows[tipIndex] as Row;
    const list = series.map((s, i) => ({
      key: s.id,
      color: slotColor(s.slot),
      label: s.label,
      value: model.lookup[i]?.get(row.t) ?? null,
      dashed: false,
    }));
    if (compare) {
      list.push({
        key: '__compare',
        color: 'var(--fg-3)',
        label: compare.label,
        value: model.cmp[tipIndex] ?? null,
        dashed: true,
      });
    }
    return list.map((e) => ({ ...e, text: e.value == null ? '–' : tipfmt(e.value) }));
  }, [tipIndex, rows, series, compare, model, tipfmt]);
  const extraEntries =
    tipIndex == null
      ? []
      : extras.map((m) => {
          const v = m.values[tipIndex];
          return { label: m.label, text: v == null ? '–' : extrafmt(v) };
        });

  const header = tipIndex != null ? fullLabel((rows[tipIndex] as Row).raw, tipIndex) : '';
  const liveSource =
    tipIndex != null
      ? `${header}: ${[...entries, ...extraEntries].map((e) => `${e.label} ${e.text}`).join(', ')}`
      : '';
  const liveText = useThrottledText(liveSource, 300);

  const summary =
    frame.summary ??
    summarizeSeriesSet({
      // One series is named by itself ("Visitors, ..."), several by the chart's title.
      title: series.length === 1 ? (series[0]?.label ?? frame.title) : frame.title,
      series: series.map((s) => ({ label: s.label, points: s.data })),
      format: yFormat,
      grain,
      tz,
      formatX: xFormat,
    });

  const legend: LegendItem[] = [
    ...series.map((s) => ({ id: s.id, label: s.label, color: slotColor(s.slot) })),
    ...(compare
      ? [{ id: '__compare', label: compare.label, color: 'var(--fg-3)', dashed: true }]
      : []),
  ];

  const table: ChartTable = {
    columns: [
      xLabelOpt || grain !== 'day' ? 'Date' : 'Day',
      ...series.map((s) => s.label),
      ...(compare ? [compare.label] : []),
      ...extras.map((m) => m.label),
    ],
    rows: rows.map((r, ri) => [
      fullLabel(r.raw, ri),
      ...series.map((_, si) => {
        const v = model.lookup[si]?.get(r.t);
        return v == null ? '–' : tipfmt(v);
      }),
      ...(compare ? [model.cmp[ri] == null ? '–' : tipfmt(model.cmp[ri])] : []),
      ...extras.map((m) => {
        const v = m.values[ri];
        return v == null ? '–' : extrafmt(v);
      }),
    ]),
  };

  const moveTo = (i: number) => {
    setActive(i);
    const raw = series[0] ? model.lookup[0]?.get((rows[i] as Row).t) : undefined;
    setTipTop(raw == null ? padT + 8 : Math.max(0, Y(raw) - 30));
  };

  const move = (delta: number | 'home' | 'end') => {
    const n = rows.length;
    if (!n) return;
    const cur = active == null ? null : Math.min(active, n - 1);
    if (delta === 'home') moveTo(0);
    else if (delta === 'end') moveTo(n - 1);
    else moveTo(cur == null ? n - 1 : Math.max(0, Math.min(n - 1, cur + delta)));
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'ArrowLeft') move(-1);
    else if (e.key === 'ArrowRight') move(1);
    else if (e.key === 'Home') move('home');
    else if (e.key === 'End') move('end');
    else if (e.key === 'Escape') setActive(null);
    else return;
    e.preventDefault();
  };

  const onPointer = (e: PointerEvent) => {
    const svg = svgRef.current;
    if (!svg || !rows.length) return;
    const p = localPoint(svg, e);
    if (!p) return;
    if (p.x < PAD_L - 6 || p.x > PAD_L + iw + 6 || p.y < padT - 2 || p.y > height - 20) {
      setActive(null);
      return;
    }
    setActive(
      nearestIndex(
        rows.map((r) => r.t),
        xScale.invert(p.x).getTime(),
      ),
    );
    setTipTop(Math.max(0, p.y - 30));
  };

  const labels = thinLabels(rows.length, iw);
  const maxPts = maxPointsFor(iw);
  const px = tipIndex != null ? X((rows[tipIndex] as Row).t) : 0;
  const flip = px > PAD_L + iw * 0.6;

  // ADR-0023: the plot is a focusable group and arrow keys move the crosshair. The props are
  // spread so the lint rule for non-interactive roles does not flag this deliberate exception.
  const plotProps = {
    role: 'group',
    tabIndex: 0,
    'aria-label': `${frame.title} chart. Use the left and right arrow keys to read each value.`,
    onKeyDown,
    onFocus: (e: FocusEvent<HTMLDivElement>) => {
      if (e.target === e.currentTarget && active === null && rows.length) moveTo(rows.length - 1);
    },
    onBlur: () => {
      setActive(null);
    },
    onPointerMove: onPointer,
    onPointerDown: onPointer,
  };

  const gridLines = yd.ticks.map((t) => (
    <g key={t}>
      <line
        x1={PAD_L}
        x2={width - padR}
        y1={Y(t)}
        y2={Y(t)}
        style={{ stroke: t === yd.lo || t === 0 ? 'var(--axis)' : 'var(--grid)' }}
      />
      <text x={PAD_L - 8} y={Y(t) + 4} textAnchor="end" style={textStyle}>
        {yfmt(t)}
      </text>
    </g>
  ));

  return (
    <ChartFrame
      title={frame.title}
      subtitle={frame.subtitle}
      hideTitle={frame.hideTitle}
      variant={frame.variant}
      view={frame.view}
      onViewChange={frame.onViewChange}
      summary={summary}
      legend={legend}
      table={table}
      status={status}
      emptyMessage={frame.emptyMessage}
      errorMessage={frame.errorMessage}
      onRetry={frame.onRetry}
      refetching={frame.refetching}
      height={height}
    >
      <div
        ref={widthRef}
        style={{ position: 'relative', width: '100%', height, minHeight: 40 }}
        onPointerLeave={() => {
          setActive(null);
        }}
      >
        <div
          {...plotProps}
          style={{ position: 'relative', height, touchAction: 'pan-y', outlineOffset: 2 }}
        >
          <svg
            ref={svgRef}
            width={width}
            height={height}
            viewBox={`0 0 ${String(width)} ${String(height)}`}
            aria-hidden="true"
            style={{ display: 'block', overflow: 'visible' }}
          >
            {gridLines}
            {labels.map((i) => (
              <text
                key={i}
                x={X((rows[i] as Row).t)}
                y={height - 6}
                textAnchor={i === 0 ? 'start' : i === rows.length - 1 ? 'end' : 'middle'}
                style={textStyle}
              >
                {axisLabel((rows[i] as Row).raw, i)}
              </text>
            ))}
            {annotations.map((a, k) => {
              const x = clampX(X(toTime(a.at)), PAD_L, PAD_L + iw);
              return (
                <line
                  key={k}
                  x1={x}
                  x2={x}
                  y1={padT - 6}
                  y2={baseY}
                  strokeDasharray="2 3"
                  style={{ stroke: 'var(--fg-3)', strokeWidth: 1 }}
                />
              );
            })}
            {compare ? (
              <SeriesPaths
                points={compare.data
                  .map((p, i) => ({ t: rows[i]?.t ?? NaN, y: p.y }))
                  .filter((p) => Number.isFinite(p.t))}
                color="var(--fg-3)"
                dashed
                X={X}
                Y={Y}
                baseY={baseY}
                maxPts={maxPts}
                id="__compare"
              />
            ) : null}
            {series.map((s) => (
              <SeriesPaths
                key={s.id}
                points={s.data.map((p) => ({ t: toTime(p.x), y: p.y }))}
                color={slotColor(s.slot)}
                area={area && series.length === 1}
                X={X}
                Y={Y}
                baseY={baseY}
                maxPts={maxPts}
                id={s.id}
              />
            ))}
            {series.map((s) => {
              const pts = s.data.filter((p) => p.y != null);
              const end = pts[pts.length - 1];
              if (!end || end.y == null) return null;
              const ex = X(toTime(end.x));
              const ey = Y(end.y);
              return (
                <g key={s.id}>
                  <circle
                    cx={ex}
                    cy={ey}
                    r={4}
                    data-end-dot={s.id}
                    style={{ fill: slotColor(s.slot), stroke: 'var(--surface)', strokeWidth: 2 }}
                  />
                  {showEnd ? (
                    <text x={ex + 9} y={ey + 4} style={{ ...textStyle, fill: 'var(--fg-2)' }}>
                      {s.label} {yfmt(end.y)}
                    </text>
                  ) : null}
                </g>
              );
            })}
            {tipIndex != null ? (
              <line
                data-crosshair
                x1={px}
                x2={px}
                y1={padT}
                y2={baseY}
                style={{ stroke: 'var(--fg-3)', strokeWidth: 1 }}
              />
            ) : null}
          </svg>
          {tipIndex != null ? (
            <div
              data-tooltip
              role="tooltip"
              style={{
                position: 'absolute',
                zIndex: 5,
                pointerEvents: 'none',
                minWidth: 120,
                left: flip ? px - 14 : px + 14,
                top: tipTop ?? padT,
                transform: flip ? 'translateX(-100%)' : undefined,
                background: 'var(--surface)',
                border: '1px solid var(--line-2)',
                borderRadius: 6,
                boxShadow: 'var(--shadow)',
                padding: '7px 9px',
                fontSize: 12,
                lineHeight: 1.45,
                whiteSpace: 'nowrap',
                color: 'var(--fg)',
              }}
            >
              <b style={{ fontWeight: 600 }}>{header}</b>
              {entries.map((e) => (
                <div key={e.key}>
                  <span
                    style={{
                      display: 'inline-block',
                      width: 8,
                      height: 0,
                      borderTop: `2px ${e.dashed ? 'dashed' : 'solid'} ${e.color}`,
                      borderRadius: 1,
                      verticalAlign: 'middle',
                      marginRight: 6,
                    }}
                  />
                  {e.label}: <b style={{ fontWeight: 600 }}>{e.text}</b>
                </div>
              ))}
              {extraEntries.map((e) => (
                <div key={e.label} style={{ color: 'var(--fg-3)' }}>
                  {e.label}: {e.text}
                </div>
              ))}
            </div>
          ) : null}
        </div>
        {annotations.map((a, k) => {
          const x = clampX(X(toTime(a.at)), PAD_L, PAD_L + iw);
          const isMark = a.mark !== undefined;
          const clickable = !a.inert && !(isMark && a.ref === undefined);
          return (
            <span key={k}>
              <button
                type="button"
                data-annotation={isMark ? undefined : numbers[k]}
                data-annotation-mark={a.mark}
                aria-disabled={a.inert ? true : undefined}
                aria-label={
                  isMark
                    ? `${a.mark ?? ''}: ${a.label}`
                    : `Annotation ${String(numbers[k])}: ${a.label}${a.ref ? ` (${a.ref})` : ''}`
                }
                onClick={() => {
                  if (clickable) onAnnotationClick?.(a, k);
                }}
                onMouseEnter={() => {
                  setHoverAnn(k);
                }}
                onMouseLeave={() => {
                  setHoverAnn((h) => (h === k ? null : h));
                }}
                onFocus={() => {
                  setHoverAnn(k);
                }}
                onBlur={() => {
                  setHoverAnn((h) => (h === k ? null : h));
                }}
                style={{
                  position: 'absolute',
                  left: isMark ? x : x - 9,
                  transform: isMark ? 'translateX(-50%)' : undefined,
                  top: padT - 23,
                  minWidth: 18,
                  height: 18,
                  padding: isMark ? '0 4px' : 0,
                  borderRadius: isMark ? 9 : '50%',
                  border: `1.2px ${isMark ? 'dashed' : 'solid'} var(--fg-2)`,
                  background: 'var(--surface)',
                  color: 'var(--fg)',
                  font: 'inherit',
                  fontSize: 10,
                  fontWeight: 600,
                  lineHeight: '15px',
                  cursor: clickable ? 'pointer' : 'default',
                }}
              >
                {isMark ? a.mark : numbers[k]}
              </button>
              {hoverAnn === k ? (
                <div
                  data-annotation-tooltip
                  style={{
                    position: 'absolute',
                    zIndex: 6,
                    left: x > PAD_L + iw * 0.6 ? x + 9 : x - 9,
                    top: padT - 23 + 22,
                    transform: x > PAD_L + iw * 0.6 ? 'translateX(-100%)' : undefined,
                    pointerEvents: 'none',
                    background: 'var(--surface)',
                    border: '1px solid var(--line-2)',
                    borderRadius: 6,
                    boxShadow: 'var(--shadow)',
                    padding: '6px 9px',
                    fontSize: 12,
                    whiteSpace: 'nowrap',
                    color: 'var(--fg)',
                  }}
                >
                  {renderAnnotationTooltip ? (
                    renderAnnotationTooltip(a, k)
                  ) : (
                    <>
                      <span>{a.label}</span>{' '}
                      {a.ref ? <span style={{ color: 'var(--fg-3)' }}>{a.ref}</span> : null}
                    </>
                  )}
                </div>
              ) : null}
            </span>
          );
        })}
        <div role="status" aria-live="polite" aria-atomic="true" data-live-region style={srOnly}>
          {liveText}
        </div>
      </div>
    </ChartFrame>
  );
}

const textStyle = { fontFamily: 'var(--font)', fontSize: 11, fill: 'var(--fg-3)' } as const;

function clampX(x: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, x));
}

interface SeriesPathsProps {
  id: string;
  points: { t: number; y: number | null }[];
  color: string;
  dashed?: boolean;
  area?: boolean | undefined;
  X: (t: number) => number;
  Y: (v: number) => number;
  baseY: number;
  maxPts: number;
}

/**
 * One line path per series: a null breaks it into runs (never interpolated), each run is
 * downsampled on its own, and an isolated point is drawn as a dot.
 */
function SeriesPaths({ id, points, color, dashed, area, X, Y, baseY, maxPts }: SeriesPathsProps) {
  const runs = runsOf(points.map((p) => ({ x: p.t, y: p.y })));
  const lines: { x: number; y: number | null }[] = [];
  for (const run of runs) {
    if (run.length < 2) continue;
    if (lines.length) lines.push({ x: (run[0] as { x: number }).x, y: null });
    lines.push(...lttb(run, maxPts));
  }
  const defined = (d: { y: number | null }) => d.y !== null;
  return (
    <>
      {lines.length ? (
        <>
          {area ? (
            <Area
              data={lines}
              x={(d) => X(d.x)}
              y0={baseY}
              y1={(d) => Y(d.y ?? 0)}
              defined={defined}
              style={{ fill: color, fillOpacity: 0.1, stroke: 'none' }}
            />
          ) : null}
          <LinePath
            data={lines}
            x={(d) => X(d.x)}
            y={(d) => Y(d.y ?? 0)}
            defined={defined}
            data-series={id}
            strokeDasharray={dashed ? '4 4' : undefined}
            style={{
              fill: 'none',
              stroke: color,
              strokeWidth: 2,
              strokeLinejoin: 'round',
              strokeLinecap: 'round',
            }}
          />
        </>
      ) : null}
      {runs.map((run, i) =>
        run.length === 1 ? (
          <circle
            key={i}
            data-run={`${id}:${String(i)}`}
            cx={X((run[0] as { x: number }).x)}
            cy={Y((run[0] as { y: number }).y)}
            r={2.5}
            style={{ fill: color }}
          />
        ) : null,
      )}
    </>
  );
}
