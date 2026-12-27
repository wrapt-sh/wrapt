import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { runAxe } from './test/axe';
import { ANNOTATIONS, WEEKS, activation, pct, signups } from './fixtures';
import { TimeSeriesChart, type TimeSeriesChartProps } from './TimeSeriesChart';

function chart(extra: Partial<TimeSeriesChartProps> = {}) {
  return (
    <TimeSeriesChart
      title="Activation rate"
      width={600}
      height={240}
      variant="panel"
      grain="week"
      yFormat={pct}
      yAxisFormat={pct}
      y={{ min: 20 }}
      series={[activation()]}
      {...extra}
    />
  );
}

const plot = () => screen.getByRole('group', { name: /chart\. Use/ });
const tooltip = (c: HTMLElement) => c.querySelector('[data-tooltip]');

afterEach(() => {
  vi.useRealTimers();
});

describe('TimeSeriesChart frame', () => {
  it('has a figcaption with the title and the automatic summary', () => {
    render(chart());
    expect(screen.getByRole('figure', { name: 'Activation rate' })).toBeInTheDocument();
    expect(
      screen.getByText(
        'Activation rate, Jul 27 – Oct 12, weekly: min 24.1%, max 33.6% (Oct 12), last 33.6%.',
      ),
    ).toBeInTheDocument();
  });

  it('keeps a hidden title for screen readers', () => {
    render(chart({ hideTitle: true }));
    const title = screen.getByText('Activation rate');
    expect(title.parentElement?.style.position).toBe('absolute');
    expect(screen.getByRole('figure', { name: 'Activation rate' })).toBeInTheDocument();
  });

  it('shows the legend for two series only', () => {
    const { rerender } = render(chart());
    expect(screen.queryByRole('list')).toBeNull();
    rerender(chart({ series: [activation(), signups()] }));
    const items = within(screen.getByRole('list')).getAllByRole('listitem');
    expect(items.map((i) => i.textContent)).toEqual(['Activation rate', 'Signups']);
  });

  it('renders untrusted series names as text, never as markup', () => {
    const evil = { ...activation(), label: '<img src=x onerror=alert(1)>' };
    const { container } = render(chart({ series: [evil, signups()] }));
    expect(container.querySelector('img')).toBeNull();
    expect(screen.getAllByText('<img src=x onerror=alert(1)>').length).toBeGreaterThan(0);
  });
});

describe('TimeSeriesChart marks', () => {
  it('draws one line per series in its slot colour, an end dot and an area for a single series', () => {
    const { container } = render(chart({ area: true }));
    const line = container.querySelector('path[data-series="act"]');
    expect(line).not.toBeNull();
    expect((line as SVGElement).style.stroke).toBe('var(--s1)');
    expect((line as SVGElement).style.strokeWidth).toBe('2');
    const dot = container.querySelector('circle[data-end-dot="act"]') as SVGElement;
    expect(dot.getAttribute('r')).toBe('4');
    expect(dot.style.stroke).toBe('var(--surface)');
    expect(container.querySelectorAll('path').length).toBe(2); // area + line
  });

  it('draws no area with two series, and uses --s2 for the second slot', () => {
    const { container } = render(chart({ area: true, series: [activation(), signups()] }));
    expect(container.querySelectorAll('path').length).toBe(2);
    expect((container.querySelector('path[data-series="sign"]') as SVGElement).style.stroke).toBe(
      'var(--s2)',
    );
  });

  it('breaks the line at a null instead of interpolating', () => {
    const s = activation();
    const data = s.data.map((p, i) => (i === 5 ? { ...p, y: null } : p));
    const { container } = render(chart({ series: [{ ...s, data }] }));
    // One path per series; the null starts a new sub-path.
    expect(container.querySelectorAll('path[data-series="act"]')).toHaveLength(1);
    const d = container.querySelector('path[data-series="act"]')?.getAttribute('d') ?? '';
    expect(d.match(/M/g)).toHaveLength(2);
  });

  it('draws an isolated point as a dot', () => {
    const s = activation();
    const data = s.data.map((p, i) => (i === 1 || i === 3 ? { ...p, y: null } : p));
    const { container } = render(chart({ series: [{ ...s, data }] }));
    expect(container.querySelectorAll('path[data-series="act"]').length).toBe(1);
    expect(container.querySelectorAll('circle[data-run^="act:"]').length).toBe(2);
  });

  it('draws the compare series dashed in --fg-3', () => {
    const { container } = render(
      chart({
        compare: { label: 'Previous period', data: WEEKS.map((x, i) => ({ x, y: 20 + i })) },
      }),
    );
    const cmp = container.querySelector('path[data-series="__compare"]') as SVGElement;
    expect(cmp.getAttribute('stroke-dasharray')).toBe('4 4');
    expect(cmp.style.stroke).toBe('var(--fg-3)');
    expect(screen.getByText('Previous period')).toBeInTheDocument(); // legend
  });

  it('labels line ends only when asked and for four series or fewer', () => {
    const { container, rerender } = render(chart({ endLabels: true }));
    expect(container.textContent).toContain('Activation rate 33.6%');
    rerender(chart());
    expect(container.querySelector('svg')?.textContent).not.toContain('Activation rate 33.6%');
  });

  it('puts y tick labels from nice ticks in the formatter', () => {
    const { container } = render(chart());
    const texts = [...container.querySelectorAll('svg text')].map((t) => t.textContent);
    expect(texts).toEqual(expect.arrayContaining(['20.0%', '25.0%', '30.0%', '35.0%']));
    expect(texts).toContain('Jul 27');
    expect(texts).toContain('Oct 12');
  });

  it('downsamples dense series to about two points per pixel', () => {
    const data = Array.from({ length: 5000 }, (_, i) => ({
      x: new Date(Date.UTC(2026, 0, 1) + i * 60_000),
      y: Math.sin(i / 50) + 2,
    }));
    const { container } = render(
      <TimeSeriesChart
        title="Dense"
        width={300}
        series={[{ id: 'd', label: 'D', slot: 1, data }]}
      />,
    );
    const d =
      (container.querySelector('path[data-series="d"]') as SVGElement).getAttribute('d') ?? '';
    const points = d.split(/[ML]/).filter(Boolean).length;
    expect(points).toBeLessThanOrEqual(2 * (300 - 44 - 14));
    expect(points).toBeGreaterThan(100);
  });
});

describe('TimeSeriesChart annotations', () => {
  it('renders numbered buttons at the right x with an accessible label', () => {
    render(chart({ annotations: ANNOTATIONS }));
    const buttons = screen.getAllByRole('button', { name: /^Annotation/ });
    expect(buttons.map((b) => b.textContent)).toEqual(['1', '2']);
    expect(buttons[1]?.getAttribute('aria-label')).toBe(
      'Annotation 2: Faster report generation shipped (T-197)',
    );
    // plot spans x 44..586 (width 600, right padding 14); Sep 28 is point 9 of 11 gaps
    const x = 44 + (542 * 9) / 11;
    expect(parseFloat((buttons[1] as HTMLElement).style.left)).toBeCloseTo(x - 9, 1);
    const x1 = 44 + (542 * 3) / 11;
    expect(parseFloat((buttons[0] as HTMLElement).style.left)).toBeCloseTo(x1 - 9, 1);
  });

  it('grows the top padding when there are annotations (the mockup geometry)', () => {
    render(chart({ annotations: ANNOTATIONS }));
    // padT 28: marker circle top = 28 - 23
    expect(screen.getByRole('button', { name: /Annotation 1/ }).style.top).toBe('5px');
  });

  it('calls onAnnotationClick with the annotation and its index', () => {
    const onClick = vi.fn();
    render(chart({ annotations: ANNOTATIONS, onAnnotationClick: onClick }));
    fireEvent.click(screen.getByRole('button', { name: /Annotation 2/ }));
    expect(onClick).toHaveBeenCalledWith(ANNOTATIONS[1], 1);
  });

  it('draws a mark marker with its own text, outside the numbering', () => {
    const onClick = vi.fn();
    render(
      chart({
        annotations: [
          ANNOTATIONS[0] as (typeof ANNOTATIONS)[number],
          { at: '2026-09-07', label: 'Definition changed', mark: 'v2' },
          ANNOTATIONS[1] as (typeof ANNOTATIONS)[number],
        ],
        onAnnotationClick: onClick,
      }),
    );
    const numbered = screen.getAllByRole('button', { name: /^Annotation/ });
    expect(numbered.map((b) => b.textContent)).toEqual(['1', '2']);
    const version = screen.getByRole('button', { name: 'v2: Definition changed' });
    expect(version.textContent).toBe('v2');
    expect(version.getAttribute('data-annotation-mark')).toBe('v2');
    fireEvent.click(version);
    expect(onClick).not.toHaveBeenCalled();
  });

  it('keeps an inert annotation out of the click path', () => {
    const onClick = vi.fn();
    render(
      chart({
        annotations: [{ at: '2026-08-17', label: 'Restricted change', inert: true }],
        onAnnotationClick: onClick,
      }),
    );
    const button = screen.getByRole('button', { name: /^Annotation 1/ });
    expect(button).toHaveAttribute('aria-disabled', 'true');
    fireEvent.click(button);
    expect(onClick).not.toHaveBeenCalled();
  });

  it('shows the module tooltip slot on focus and the default label otherwise', () => {
    const { rerender } = render(chart({ annotations: ANNOTATIONS }));
    fireEvent.focus(screen.getByRole('button', { name: /Annotation 1/ }));
    expect(screen.getByText('Server-side CLI ingestion')).toBeInTheDocument();
    rerender(
      chart({
        annotations: ANNOTATIONS,
        renderAnnotationTooltip: (a) => <span data-testid="chip">chip:{a.ref}</span>,
      }),
    );
    expect(screen.getByTestId('chip')).toHaveTextContent('chip:T-195');
  });
});

describe('TimeSeriesChart keyboard', () => {
  it('moves the crosshair with the arrows, Home and End, and hides it with Esc', () => {
    const { container } = render(chart({ series: [activation(), signups()] }));
    expect(tooltip(container)).toBeNull();
    fireEvent.keyDown(plot(), { key: 'ArrowLeft' });
    expect(tooltip(container)?.textContent).toContain('Week of Oct 12');
    fireEvent.keyDown(plot(), { key: 'ArrowLeft' });
    expect(tooltip(container)?.textContent).toContain('Week of Oct 5');
    fireEvent.keyDown(plot(), { key: 'Home' });
    expect(tooltip(container)?.textContent).toContain('Week of Jul 27');
    fireEvent.keyDown(plot(), { key: 'ArrowLeft' });
    expect(tooltip(container)?.textContent).toContain('Week of Jul 27'); // clamped
    fireEvent.keyDown(plot(), { key: 'ArrowRight' });
    expect(tooltip(container)?.textContent).toContain('Week of Aug 3');
    fireEvent.keyDown(plot(), { key: 'End' });
    expect(tooltip(container)?.textContent).toContain('Week of Oct 12');
    fireEvent.keyDown(plot(), { key: 'Escape' });
    expect(tooltip(container)).toBeNull();
    expect(container.querySelector('[data-crosshair]')).toBeNull();
  });

  it('lists every series, value first and label second', () => {
    const { container } = render(chart({ series: [activation(), signups()] }));
    fireEvent.keyDown(plot(), { key: 'End' });
    const lines = [...(tooltip(container)?.children ?? [])].map((c) => c.textContent);
    expect(lines).toEqual(['Week of Oct 12', 'Activation rate: 33.6%', 'Signups: 298.0%']);
  });

  it('puts the crosshair on the snapped x', () => {
    const { container } = render(chart());
    fireEvent.keyDown(plot(), { key: 'Home' });
    expect(container.querySelector('[data-crosshair]')?.getAttribute('x1')).toBe('44');
    fireEvent.keyDown(plot(), { key: 'End' });
    expect(container.querySelector('[data-crosshair]')?.getAttribute('x1')).toBe('586');
  });

  it('hides the tooltip on blur', () => {
    const { container } = render(chart());
    fireEvent.keyDown(plot(), { key: 'End' });
    expect(tooltip(container)).not.toBeNull();
    fireEvent.blur(plot());
    expect(tooltip(container)).toBeNull();
  });

  it('mirrors the tooltip into a polite live region, at most once per 300 ms', () => {
    vi.useFakeTimers();
    render(chart());
    const live = screen.getByRole('status');
    expect(live).toHaveAttribute('aria-live', 'polite');
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    fireEvent.keyDown(plot(), { key: 'End' });
    expect(live).toHaveTextContent('Week of Oct 12: Activation rate 33.6%');
    fireEvent.keyDown(plot(), { key: 'ArrowLeft' });
    fireEvent.keyDown(plot(), { key: 'ArrowLeft' });
    expect(live).toHaveTextContent('Week of Oct 12'); // throttled
    act(() => {
      vi.advanceTimersByTime(299);
    });
    expect(live).toHaveTextContent('Week of Oct 12');
    act(() => {
      vi.advanceTimersByTime(2);
    });
    expect(live).toHaveTextContent('Week of Sep 28: Activation rate 30.4%');
  });
});

describe('TimeSeriesChart table view', () => {
  it('toggles to a table with the same formatted values', () => {
    render(chart({ series: [activation(), signups()] }));
    const toggle = screen.getByRole('group', { name: /view/ });
    expect(within(toggle).getByRole('button', { name: 'Chart' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    fireEvent.click(within(toggle).getByRole('button', { name: 'Table' }));
    const table = screen.getByRole('table');
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual(['Date', 'Activation rate', 'Signups']);
    const rows = within(table).getAllByRole('row');
    expect(rows).toHaveLength(13);
    expect(
      within(rows[12] as HTMLElement)
        .getAllByRole('cell')
        .map((c) => c.textContent),
    ).toEqual(['33.6%', '298.0%']);
    expect(within(rows[12] as HTMLElement).getByRole('rowheader')).toHaveTextContent(
      'Week of Oct 12',
    );
    fireEvent.click(within(toggle).getByRole('button', { name: 'Chart' }));
    expect(screen.queryByRole('table')).toBeNull();
  });

  it('shows an em dash for a null', () => {
    const s = activation();
    const data = s.data.map((p, i) => (i === 2 ? { ...p, y: null } : p));
    render(chart({ series: [{ ...s, data }] }));
    fireEvent.click(screen.getByRole('button', { name: 'Table' }));
    expect(within(screen.getAllByRole('row')[3] as HTMLElement).getByText('–')).toBeInTheDocument();
  });
});

describe('TimeSeriesChart states', () => {
  it('shows an empty state when no series has data', () => {
    render(chart({ series: [{ ...activation(), data: [] }] }));
    expect(screen.getByRole('status')).toHaveTextContent('No data for this period');
    expect(screen.queryByRole('button', { name: 'Table' })).toBeNull();
  });

  it('shows loading', () => {
    render(chart({ status: 'loading' }));
    expect(screen.getByRole('status', { name: 'Loading Activation rate' })).toHaveAttribute(
      'aria-busy',
      'true',
    );
  });

  it('shows an error with a retry', () => {
    const onRetry = vi.fn();
    render(chart({ status: 'error', errorMessage: 'Query failed', onRetry }));
    expect(screen.getByRole('alert')).toHaveTextContent('Query failed');
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(onRetry).toHaveBeenCalled();
  });

  it('keeps the previous render at 60% opacity while refetching', () => {
    const { container } = render(chart({ refetching: true }));
    expect(container.querySelector('[aria-busy="true"]')).toHaveStyle({ opacity: '0.6' });
  });

  it('handles negative values and a single point', () => {
    const neg = {
      id: 'n',
      label: 'Net',
      slot: 3 as const,
      data: [
        { x: '2026-10-01', y: -5 },
        { x: '2026-10-02', y: 8 },
      ],
    };
    const { container, rerender } = render(
      <TimeSeriesChart title="Net" width={400} series={[neg]} />,
    );
    expect([...container.querySelectorAll('svg text')].map((t) => t.textContent)).toContain('−6');
    rerender(
      <TimeSeriesChart
        title="Net"
        width={400}
        series={[{ ...neg, data: [{ x: '2026-10-01', y: 3 }] }]}
      />,
    );
    expect(container.querySelector('circle[data-end-dot="n"]')).not.toBeNull();
  });
});

describe('TimeSeriesChart axe', () => {
  it('has no violations in any state', async () => {
    const { container, rerender } = render(
      chart({ series: [activation(), signups()], annotations: ANNOTATIONS }),
    );
    expect(await runAxe(container)).toEqual([]);
    fireEvent.keyDown(plot(), { key: 'End' });
    expect(await runAxe(container)).toEqual([]);
    fireEvent.click(screen.getByRole('button', { name: 'Table' }));
    expect(await runAxe(container)).toEqual([]);
    for (const status of ['loading', 'empty', 'error'] as const) {
      rerender(chart({ status }));
      expect(await runAxe(container)).toEqual([]);
    }
  });
});

describe('TimeSeriesChart x.label', () => {
  it('replaces the axis and table text of a categorical x axis', () => {
    const data = Array.from({ length: 4 }, (_, i) => ({
      x: new Date(Date.UTC(2000, 0, 1 + i)).toISOString(),
      y: 100 - i * 10,
    }));
    const { container } = render(
      <TimeSeriesChart
        title="Retention curve"
        width={600}
        height={240}
        series={[{ id: 'a', label: 'All cohorts', slot: 1, data }]}
        x={{ label: (_x, i) => `W${String(i)}` }}
        summary="Retention by week."
      />,
    );
    const axis = [...container.querySelectorAll('svg text')].map((t) => t.textContent);
    expect(axis).toContain('W0');
    expect(axis).not.toContain('Jan 1');
    expect(container.textContent).toContain('W3');
  });
});
