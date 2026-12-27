import { ChartFrame, type ChartFrameProps, type ChartTable, type LegendItem } from './ChartFrame';
import { formatNumber, percent } from './format';
import { slotColor, srOnly } from './internal';

export interface FunnelSeries {
  id: string;
  label: string;
  /** One count per step. */
  values: readonly number[];
}

export interface FunnelProps extends Pick<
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
  steps: readonly string[];
  /** One series, or up to four to compare (colours `--s1..--s4`). */
  series: readonly FunnelSeries[];
  format?: (value: number) => string;
}

const MAX_SERIES = 4;

/**
 * HTML bars like the mockup's `.funnel`: the step label, bars as wide as the share of the first
 * step, and on the right the count for the first step and the share of the previous step after it.
 */
export function Funnel({
  steps,
  series: all,
  format = (v) => formatNumber(v),
  ...frame
}: FunnelProps) {
  const series = all.slice(0, MAX_SERIES);
  const multi = series.length > 1;
  const status = frame.status ?? (steps.length && series.length ? 'ready' : 'empty');
  const share = (s: FunnelSeries, i: number, of: 'prev' | 'first') => {
    const base = of === 'prev' ? s.values[i - 1] : s.values[0];
    return base ? (s.values[i] ?? 0) / base : 0;
  };
  const legend: LegendItem[] = series.map((s, i) => ({
    id: s.id,
    label: s.label,
    color: slotColor((i + 1) as 1 | 2 | 3 | 4),
  }));

  const table: ChartTable = {
    columns: [
      'Step',
      ...series.flatMap((s) =>
        multi
          ? [s.label, `${s.label} from previous`, `${s.label} from first`]
          : ['Count', 'From previous', 'From first'],
      ),
    ],
    rows: steps.map((label, i) => [
      label,
      ...series.flatMap((s) => [
        format(s.values[i] ?? 0),
        i ? percent(share(s, i, 'prev'), 0) : '–',
        i ? percent(share(s, i, 'first'), 0) : '–',
      ]),
    ]),
  };

  return (
    <ChartFrame {...frame} variant="panel" status={status} legend={legend} table={table}>
      <ol
        style={{
          display: 'flex',
          flexDirection: 'column',
          gap: 9,
          margin: 0,
          padding: 0,
          listStyle: 'none',
        }}
      >
        {steps.map((label, i) => (
          <li
            key={i}
            style={{
              display: 'grid',
              gridTemplateColumns: '180px minmax(0, 1fr) 64px',
              gap: 12,
              alignItems: 'center',
              fontSize: 12.5,
              color: 'var(--fg)',
            }}
          >
            <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              {label}
            </span>
            <div aria-hidden="true" style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
              {series.map((s, k) => {
                const top = s.values[0] || 1;
                return (
                  <div
                    key={s.id}
                    data-bar={s.id}
                    title={`${multi ? `${s.label}: ` : ''}${format(s.values[i] ?? 0)}`}
                    style={{
                      height: 10,
                      minWidth: 2,
                      borderRadius: '0 4px 4px 0',
                      background: slotColor((k + 1) as 1 | 2 | 3 | 4),
                      width: `${String(((s.values[i] ?? 0) / top) * 100)}%`,
                    }}
                  />
                );
              })}
            </div>
            <span
              style={{
                textAlign: 'right',
                fontVariantNumeric: 'tabular-nums',
                color: 'var(--fg-2)',
              }}
            >
              {series.map((s) => (
                <span key={s.id} style={{ display: 'block' }}>
                  {multi ? <span style={srOnly}>{s.label}: </span> : null}
                  {i ? percent(share(s, i, 'prev'), 0) : format(s.values[0] ?? 0)}
                </span>
              ))}
            </span>
          </li>
        ))}
      </ol>
    </ChartFrame>
  );
}
