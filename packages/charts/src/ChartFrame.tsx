import { useVirtualRows } from '@wrapt/ui';
import { useEffect, useId, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import { srOnly } from './internal';

export type ChartView = 'chart' | 'table';

/** The four states of a chart (ADR-0023). */
export type ChartStatus = 'ready' | 'loading' | 'empty' | 'error';

export interface LegendItem {
  id: string;
  label: string;
  /** A CSS colour, normally `var(--sN)`. */
  color: string;
  dashed?: boolean;
}

/**
 * `figure`: the toggle sits above the chart and the caption below it shows the title and the
 * summary. `panel`: the module's panel already shows the title, so the caption is for screen
 * readers only, and the toggle sits in the header row at the right, outlined.
 */
export type ChartFrameVariant = 'figure' | 'panel';

export interface ChartTable {
  columns: readonly string[];
  /** Already formatted, one string per column; the first column is the row header. */
  rows: readonly (readonly string[])[];
}

const TOGGLE: CSSProperties = {
  display: 'inline-flex',
  gap: 2,
  fontSize: 12,
};
const toggleButton = (active: boolean, outlined: boolean): CSSProperties =>
  outlined
    ? {
        cursor: 'pointer',
        font: 'inherit',
        fontSize: 12,
        padding: '2px 8px',
        borderRadius: 4,
        border: '1px solid var(--line-2)',
        background: active ? 'var(--bg-hover, var(--grid))' : 'transparent',
        color: active ? 'var(--fg)' : 'var(--fg-2)',
      }
    : {
        cursor: 'pointer',
        border: 0,
        borderRadius: 4,
        padding: '2px 8px',
        font: 'inherit',
        background: active ? 'var(--hover)' : 'transparent',
        color: active ? 'var(--fg)' : 'var(--fg-3)',
      };

/** The small "Chart / Table" switch (ADR-0023). A module may place it in its panel header. */
export function ChartViewToggle({
  view,
  onChange,
  label = 'View',
  outlined = false,
}: {
  view: ChartView;
  onChange: (view: ChartView) => void;
  /** The accessible name of the group. */
  label?: string;
  /** Buttons with a border, as the `panel` frame draws them. */
  outlined?: boolean;
}) {
  return (
    <span role="group" aria-label={label} style={TOGGLE}>
      {(['chart', 'table'] as const).map((v) => (
        <button
          key={v}
          type="button"
          aria-pressed={view === v}
          style={toggleButton(view === v, outlined)}
          onClick={() => {
            onChange(v);
          }}
        >
          {v === 'chart' ? 'Chart' : 'Table'}
        </button>
      ))}
    </span>
  );
}

const stateBox: CSSProperties = {
  display: 'flex',
  alignItems: 'center',
  justifyContent: 'center',
  color: 'var(--fg-3)',
  fontSize: 12.5,
  textAlign: 'center',
};

export interface ChartFrameProps {
  title: string;
  subtitle?: string | undefined;
  /** The title stays in the caption for screen readers only (the panel already shows it). */
  hideTitle?: boolean | undefined;
  /** The figure's text summary: visible in the `figure` variant, for screen readers in `panel`. */
  summary?: string | undefined;
  /** A legend appears for two or more items. */
  legend?: readonly LegendItem[] | undefined;
  /** The same values as the chart, as text. Adds the Chart / Table views. */
  table?: ChartTable | undefined;
  status?: ChartStatus | undefined;
  emptyMessage?: string | undefined;
  errorMessage?: string | undefined;
  onRetry?: (() => void) | undefined;
  /** The previous render stays at 60% opacity while data refetches. */
  refetching?: boolean | undefined;
  /** The table scrolls inside this height so switching views does not move the page. */
  height?: number | undefined;
  variant?: ChartFrameVariant | undefined;
  /**
   * Pass `view` to place the toggle yourself (for example in a panel header); without it the frame
   * keeps the view and shows the toggle.
   */
  view?: ChartView | undefined;
  onViewChange?: ((view: ChartView) => void) | undefined;
  children: ReactNode;
}

/**
 * Every chart renders inside a frame (ADR-0023): a `<figure>` whose `<figcaption>` holds the title
 * and the automatic summary, the Chart / Table toggle and the table view with the same formatted
 * values, a legend, and the four states (ready, loading, empty, error). Titles, labels and cells
 * are React text nodes, never markup.
 */
export function ChartFrame({
  title,
  subtitle,
  hideTitle = false,
  summary,
  legend,
  table,
  status = 'ready',
  emptyMessage = 'No data for this period',
  errorMessage = 'Could not load this chart',
  onRetry,
  refetching,
  height,
  variant = 'figure',
  view: controlled,
  onViewChange,
  children,
}: ChartFrameProps) {
  const [own, setOwn] = useState<ChartView>('chart');
  const titleId = useId();
  const view = controlled ?? own;
  const panel = variant === 'panel';
  const canToggle = table !== undefined && status === 'ready';
  const showToggle = canToggle && controlled === undefined;
  const showTable = view === 'table' && canToggle;
  const toggle = showToggle ? (
    <ChartViewToggle
      view={view}
      label={`${title} view`}
      outlined={panel}
      onChange={(v) => {
        setOwn(v);
        onViewChange?.(v);
      }}
    />
  ) : null;
  const caption = (
    <figcaption
      style={
        panel
          ? { display: 'flex', alignItems: 'baseline', gap: 10, flexWrap: 'wrap' }
          : { marginTop: 6, fontSize: 12, color: 'var(--fg-3)' }
      }
    >
      <span
        style={
          hideTitle
            ? srOnly
            : panel
              ? { display: 'flex', flexDirection: 'column', gap: 2 }
              : { fontWeight: 600, color: 'var(--fg)', marginRight: 6 }
        }
      >
        <span
          id={titleId}
          style={panel ? { fontSize: 13, fontWeight: 600, color: 'var(--fg)' } : undefined}
        >
          {title}
        </span>
        {hideTitle && !panel ? '. ' : null}
        {subtitle ? (
          <span style={panel ? { fontSize: 12, color: 'var(--fg-3)' } : { fontWeight: 400 }}>
            {subtitle}
          </span>
        ) : null}
      </span>
      {summary ? <span style={panel ? srOnly : undefined}>{summary}</span> : null}
      {panel && toggle ? <span style={{ marginLeft: 'auto' }}>{toggle}</span> : null}
    </figcaption>
  );

  return (
    <figure
      style={
        panel
          ? { margin: 0, display: 'flex', flexDirection: 'column', gap: 8, minWidth: 0 }
          : { margin: 0 }
      }
      aria-labelledby={titleId}
    >
      {panel ? caption : null}
      {!panel && toggle ? (
        <div style={{ display: 'flex', justifyContent: 'flex-end', marginBottom: 4 }}>{toggle}</div>
      ) : null}
      {legend && legend.length >= 2 && status === 'ready' && !showTable ? (
        <Legend items={legend} />
      ) : null}
      {status === 'loading' ? (
        <div
          role="status"
          aria-busy="true"
          aria-label={`Loading ${title}`}
          style={{ ...stateBox, height: height ?? 240 }}
        >
          <span
            style={{ width: '100%', height: '100%', borderRadius: 6, background: 'var(--grid)' }}
          />
        </div>
      ) : status === 'empty' ? (
        <div role="status" style={{ ...stateBox, height: height ?? 240 }}>
          {emptyMessage}
        </div>
      ) : status === 'error' ? (
        <div
          role="alert"
          style={{ ...stateBox, height: height ?? 240, flexDirection: 'column', gap: 8 }}
        >
          <span>{errorMessage}</span>
          {onRetry ? (
            <button
              type="button"
              onClick={onRetry}
              style={{
                font: 'inherit',
                fontSize: 12,
                padding: '2px 10px',
                borderRadius: 4,
                border: '1px solid var(--line-2)',
                background: 'transparent',
                color: 'var(--fg)',
                cursor: 'pointer',
              }}
            >
              Retry
            </button>
          ) : null}
        </div>
      ) : (
        <div
          style={refetching ? { opacity: 0.6, transition: 'opacity 120ms' } : undefined}
          aria-busy={refetching || undefined}
        >
          {showTable ? <DataTable title={title} data={table} height={height} /> : children}
        </div>
      )}
      {panel ? null : caption}
    </figure>
  );
}

function Legend({ items }: { items: readonly LegendItem[] }) {
  return (
    <ul
      style={{
        display: 'flex',
        flexWrap: 'wrap',
        gap: 12,
        margin: 0,
        padding: 0,
        listStyle: 'none',
        fontSize: 12,
        color: 'var(--fg-2)',
      }}
    >
      {items.map((item) => (
        <li key={item.id} style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          <i
            aria-hidden="true"
            style={{
              width: 12,
              height: 0,
              borderTop: `2px ${item.dashed ? 'dashed' : 'solid'} ${item.color}`,
              borderRadius: 1,
            }}
          />
          <span>{item.label}</span>
        </li>
      ))}
    </ul>
  );
}

/** Tables with more rows than this mount only a window of them (ADR-0020). */
const TABLE_WINDOW_THRESHOLD = 200;
const ROW_ESTIMATE = 28;

interface TableLayout {
  /** The element that scrolls the rows, or null when the document does. */
  scroller: HTMLElement | null;
  /** Height of the content above the first body row inside the scroller. */
  margin: number;
}

/** An explicit height limit on the element itself, as a scroll region sets it. */
function isConstrained(element: HTMLElement): boolean {
  const { height, maxHeight } = element.style;
  if (maxHeight !== '' && maxHeight !== 'none') return true;
  if (height !== '' && height !== 'auto') return true;
  const computed = getComputedStyle(element).maxHeight;
  return computed !== 'none' && computed !== '';
}

/**
 * The element that scrolls the table: an ancestor marked `data-page-scroll`, `main#main`, or an
 * ancestor with a height limit or real overflow. A wrapper with only `overflow-x: auto` computes
 * `overflow-y: auto` too but has no limit, so it is skipped. Otherwise the document scrolls (null).
 */
function scrollingAncestor(from: HTMLElement): HTMLElement | null {
  let parent = from.parentElement;
  while (parent) {
    if (parent.hasAttribute('data-page-scroll')) return parent;
    if (/auto|scroll/.test(getComputedStyle(parent).overflowY)) {
      if (parent.id === 'main' && parent.tagName === 'MAIN') return parent;
      if (isConstrained(parent) || parent.scrollHeight > parent.clientHeight + 1) return parent;
    }
    parent = parent.parentElement;
  }
  return null;
}

function bodyOffset(body: HTMLElement, scroller: HTMLElement | null): number {
  const top = body.getBoundingClientRect().top;
  if (!scroller) return Math.max(0, top + globalThis.window.scrollY);
  return Math.max(
    0,
    top - scroller.getBoundingClientRect().top + scroller.scrollTop - scroller.clientTop,
  );
}

function DataTable({
  title,
  data,
  height,
}: {
  title: string;
  data: ChartTable;
  height: number | undefined;
}) {
  const [region, setRegion] = useState<HTMLDivElement | null>(null);
  const [layout, setLayout] = useState<TableLayout>({ scroller: null, margin: 0 });
  const tableRef = useRef<HTMLTableElement>(null);
  const bodyRef = useRef<HTMLTableSectionElement>(null);
  const { scroller, margin } = layout;
  const count = data.rows.length;

  // With a `height` the region scrolls itself; otherwise the page scroller or the window does.
  useEffect(() => {
    const body = bodyRef.current;
    if (!region || !body) return;
    const found = height === undefined ? scrollingAncestor(region) : region;
    const update = () => {
      const next = bodyOffset(body, found);
      setLayout((previous) =>
        previous.scroller === found && previous.margin === next
          ? previous
          : { scroller: found, margin: next },
      );
    };
    update();
    if (!('ResizeObserver' in globalThis)) return;
    const observer = new ResizeObserver(update);
    observer.observe(region);
    observer.observe(body);
    observer.observe(found ?? document.body);
    return () => {
      observer.disconnect();
    };
  }, [region, height, count]);

  const rows = useVirtualRows({
    count,
    threshold: TABLE_WINDOW_THRESHOLD,
    estimateSize: () => ROW_ESTIMATE,
    measure: true,
    scrollMargin: margin,
    ...(scroller ? { getScrollElement: () => scroller } : { scroll: 'window' as const }),
  });
  const { virtual } = rows;

  // Stable columns: above the threshold, freeze the header cell widths and lay the table out fixed.
  useEffect(() => {
    const table = tableRef.current;
    if (!table || !virtual) return;
    const cells = Array.from(table.querySelectorAll<HTMLElement>('thead th'));
    let width = -1;
    const clear = () => {
      table.style.tableLayout = '';
      for (const cell of cells) cell.style.width = '';
    };
    const capture = () => {
      clear();
      width = table.getBoundingClientRect().width;
      const widths = cells.map((cell) => cell.getBoundingClientRect().width);
      cells.forEach((cell, i) => {
        cell.style.width = `${String(widths[i] ?? 0)}px`;
      });
      table.style.tableLayout = 'fixed';
    };
    capture();
    if (!('ResizeObserver' in globalThis)) return clear;
    const observer = new ResizeObserver(() => {
      if (Math.abs(table.getBoundingClientRect().width - width) > 0.5) capture();
    });
    observer.observe(table);
    return () => {
      observer.disconnect();
      clear();
    };
  }, [virtual]);

  // A spacer row for every omitted interval: only the visible window is in the DOM.
  const entries: (
    { kind: 'row'; index: number } | { kind: 'spacer'; key: number; height: number }
  )[] = [];
  let cursor = margin;
  for (const item of rows.items) {
    if (virtual && item.start - cursor >= 1) {
      entries.push({ kind: 'spacer', key: entries.length, height: item.start - cursor });
    }
    entries.push({ kind: 'row', index: item.index });
    cursor = item.start + item.size;
  }
  if (virtual && rows.totalSize + margin - cursor >= 1) {
    entries.push({ kind: 'spacer', key: entries.length, height: rows.totalSize + margin - cursor });
  }

  return (
    // A scrollable region must be focusable so the keyboard can scroll it (axe: scrollable-region-focusable).
    <div
      ref={setRegion}
      role="region"
      aria-label={`${title} table`}
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={0}
      style={{ overflow: 'auto', ...(height === undefined ? {} : { maxHeight: height }) }}
    >
      <table
        ref={tableRef}
        aria-rowcount={virtual ? count + 1 : undefined}
        style={{ width: '100%', borderCollapse: 'collapse', fontSize: 12.5 }}
      >
        <thead>
          <tr aria-rowindex={virtual ? 1 : undefined}>
            {data.columns.map((c, i) => (
              <th
                key={i}
                scope="col"
                style={{
                  position: 'sticky',
                  top: 0,
                  background: 'var(--surface)',
                  textAlign: i === 0 ? 'left' : 'right',
                  padding: '4px 8px',
                  fontSize: 11.5,
                  fontWeight: 500,
                  color: 'var(--fg-3)',
                  borderBottom: '1px solid var(--line)',
                }}
              >
                {c}
              </th>
            ))}
          </tr>
        </thead>
        <tbody ref={bodyRef}>
          {entries.map((entry) => {
            if (entry.kind === 'spacer') {
              return (
                <tr key={`spacer-${String(entry.key)}`} aria-hidden="true">
                  <td
                    colSpan={data.columns.length}
                    style={{ height: entry.height, padding: 0, border: 0 }}
                  />
                </tr>
              );
            }
            const row = data.rows[entry.index] ?? [];
            return (
              <tr
                key={entry.index}
                {...(virtual
                  ? {
                      ref: rows.measureElement,
                      'data-index': entry.index,
                      'aria-rowindex': entry.index + 2,
                    }
                  : {})}
              >
                {row.map((cell, i) => {
                  const style: CSSProperties = {
                    padding: '4px 8px',
                    borderBottom: '1px solid var(--line)',
                    textAlign: i === 0 ? 'left' : 'right',
                    fontVariantNumeric: 'tabular-nums',
                    fontWeight: 400,
                  };
                  return i === 0 ? (
                    <th key={i} scope="row" style={style}>
                      {cell}
                    </th>
                  ) : (
                    <td key={i} style={style}>
                      {cell}
                    </td>
                  );
                })}
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
