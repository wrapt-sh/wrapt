import type { CSSProperties, ReactNode } from 'react';
import { ChartFrame, type ChartFrameProps } from './ChartFrame';

export interface HeatmapRow {
  id: string;
  label: string;
  /** The size column, for example a cohort's workspace count. */
  size?: string | number;
  /** One value per column; `null` leaves the cell empty. */
  values: readonly (number | null)[];
}

export interface HeatmapProps extends Pick<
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
> {
  rows: readonly HeatmapRow[];
  cols: readonly string[];
  sizeLabel?: string;
  /** The width of the row header column in px; default 76 (the mockup's). Widen it for row markers. */
  labelWidth?: number;
  /** Value formatting inside cells; default `34%`. */
  format?: (value: number) => string;
  /** The values that map to the lightest and darkest cell; default 0 to 100. */
  domain?: readonly [number, number];
  /** Rendered in the row header, for example a marker for cohorts that start after an annotation. */
  renderRowMarker?: (row: HeatmapRow) => ReactNode;
  /**
   * Where the ink flips to white, as a share of the domain. The mockup flips at 0.55, but in the
   * light theme white ink fails WCAG contrast (the mix tops out at 80%: 3.1:1 there, about 2:1 at
   * 60%), so the default is above 1: text ink on every cell (an intentional difference from the
   * mockup). Pass 0.55 to get the mockup's behaviour.
   */
  inkFrom?: number;
  cellTitle?: (row: HeatmapRow, colIndex: number, col: string, value: number) => string;
}

/** The mockup mixes `--s1` into the surface up to 80%. */
const MAX_MIX = 0.8;
const DEFAULT_INK_FROM = 1.01;

/** The sequential scale: the --s1 token mixed into the surface token, as in the mockup. */
const mix = (n: number) =>
  `color-mix(in oklab, var(--s1) ${String(Math.round(n * 100 * MAX_MIX))}%, var(--surface))`; // color-check-ignore: mixes tokens only (ADR-0023)

const head: CSSProperties = {
  color: 'var(--fg-3)',
  fontWeight: 400,
  fontSize: 11,
  textAlign: 'center',
};

/**
 * An HTML grid like the mockup's `.heat`: row header, a size column, period columns, text in every
 * cell. One hue (`--s1`) mixed toward the surface; the ink switches at the midpoint.
 */
export function Heatmap({
  rows,
  cols,
  sizeLabel = 'Size',
  labelWidth = 76,
  format = (v) => `${String(Math.round(v))}%`,
  domain = [0, 100],
  inkFrom = DEFAULT_INK_FROM,
  renderRowMarker,
  cellTitle,
  ...frame
}: HeatmapProps) {
  const [lo, hi] = domain;
  const norm = (v: number) => Math.max(0, Math.min(1, (v - lo) / (hi - lo || 1)));
  const hasSize = rows.some((r) => r.size != null);
  const status = frame.status ?? (rows.length ? 'ready' : 'empty');

  return (
    <ChartFrame {...frame} variant="panel" status={status}>
      <div style={{ overflowX: 'auto' }}>
        <table
          style={{
            borderCollapse: 'separate',
            borderSpacing: 2,
            fontSize: 11,
            width: '100%',
            tableLayout: 'fixed',
          }}
        >
          <caption
            style={{
              position: 'absolute',
              width: 1,
              height: 1,
              overflow: 'hidden',
              clip: 'rect(0 0 0 0)',
            }}
          >
            {frame.title}
          </caption>
          <colgroup>
            <col style={{ width: labelWidth }} />
            {hasSize ? <col style={{ width: 48 }} /> : null}
            {cols.map((_, i) => (
              <col key={i} style={{ minWidth: 34 }} />
            ))}
          </colgroup>
          <thead>
            <tr>
              <td />
              {hasSize ? (
                <th scope="col" style={head}>
                  {sizeLabel}
                </th>
              ) : null}
              {cols.map((c, i) => (
                <th key={i} scope="col" style={head}>
                  {c}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => (
              <tr key={row.id}>
                <th
                  scope="row"
                  style={{ ...head, textAlign: 'left', whiteSpace: 'nowrap', paddingRight: 6 }}
                >
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                    {row.label}
                    {renderRowMarker ? renderRowMarker(row) : null}
                  </span>
                </th>
                {hasSize ? (
                  <td style={{ ...head, fontVariantNumeric: 'tabular-nums' }}>{row.size ?? ''}</td>
                ) : null}
                {cols.map((col, i) => {
                  const v = row.values[i];
                  if (v == null) return <td key={i} />;
                  const n = norm(v);
                  const light = n >= inkFrom;
                  return (
                    <td
                      key={i}
                      data-ink={light ? 'light' : 'dark'}
                      title={
                        cellTitle ? cellTitle(row, i, col, v) : `${row.label}, ${col}: ${format(v)}`
                      }
                      style={{
                        height: 26,
                        padding: 0,
                        textAlign: 'center',
                        borderRadius: 3,
                        fontVariantNumeric: 'tabular-nums',
                        background: mix(n),
                        color: light ? 'var(--on-glyph)' : 'var(--ink-strong)',
                      }}
                    >
                      {format(v)}
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </ChartFrame>
  );
}
