import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { describe, expect, it } from 'vitest';
import { TimeSeriesChart } from './TimeSeriesChart';

const values = Array.from({ length: 29 }, (_, i) => 1000 + i * 10);
values[5] = 902;
values[17] = 4480;
values[28] = 2316;
const start = Date.parse('2026-09-21T00:00:00Z');
const iso = (i: number) => new Date(start + i * 86_400_000).toISOString().slice(0, 10);
const data = values.map((y, i) => ({ x: iso(i), y }));
const signups = values.map((_, i) => i + 1);

function chart(props: Partial<React.ComponentProps<typeof TimeSeriesChart>> = {}) {
  return (
    <TimeSeriesChart
      title="Visitors per day"
      grain="day"
      series={[{ id: 'visitors', label: 'Visitors', slot: 1, data }]}
      extras={[{ label: 'Signups', values: signups }]}
      {...props}
    />
  );
}

describe('TimeSeriesChart as a figure', () => {
  it('is a figure whose caption holds the title and the automatic summary', () => {
    render(chart());
    const figure = screen.getByRole('figure');
    const caption = figure.querySelector('figcaption');
    expect(caption).toHaveTextContent('Visitors per day');
    expect(caption).toHaveTextContent(
      'Visitors, Sep 21 – Oct 19, daily: min 902, max 4,480 (Oct 8), last 2,316.',
    );
  });

  it('paints series with CSS variables and breaks the line at a null', () => {
    const gappy = data.map((p, i) => (i === 10 ? { ...p, y: null } : p));
    const { container } = render(
      chart({ series: [{ id: 'visitors', label: 'Visitors', slot: 2, data: gappy }] }),
    );
    const line = container.querySelector('path[data-series="visitors"]');
    expect(line?.getAttribute('style')).toContain('var(--s2)');
    expect((line?.getAttribute('d') ?? '').match(/M/g)).toHaveLength(2);
  });

  it('never renders a series name as markup', () => {
    const { container } = render(
      chart({
        series: [{ id: 'x', label: '<img src=x onerror=alert(1)>', slot: 1, data }],
        extras: [],
      }),
    );
    expect(container.querySelector('img')).toBeNull();
    expect(container.textContent).toContain('<img src=x onerror=alert(1)>');
  });
});

describe('Chart / Table toggle', () => {
  it('shows a table with the same formatted values as the tooltip and summary', async () => {
    const user = userEvent.setup();
    render(chart());
    expect(screen.queryByRole('table')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Table' }));
    const table = screen.getByRole('table');
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual(['Day', 'Visitors', 'Signups']);
    const rows = within(table).getAllByRole('row').slice(1);
    expect(rows).toHaveLength(29);
    expect(Array.from(rows[17]?.querySelectorAll('th,td') ?? []).map((c) => c.textContent)).toEqual(
      ['Thu, Oct 8', '4,480', '18'],
    );
    expect(screen.getByRole('button', { name: 'Table' })).toHaveAttribute('aria-pressed', 'true');
    await user.click(screen.getByRole('button', { name: 'Chart' }));
    expect(screen.queryByRole('table')).toBeNull();
  });

  it('can be controlled from outside', () => {
    render(chart({ view: 'table', onViewChange: () => undefined }));
    expect(screen.getByRole('table')).toBeVisible();
  });
});

describe('keyboard', () => {
  it('moves the crosshair with the arrows, Home and End and announces the value', async () => {
    const user = userEvent.setup();
    render(chart());
    const plot = screen.getByRole('group', { name: /Visitors per day chart/ });
    const live = screen.getByRole('status');
    expect(plot).toHaveAttribute('tabindex', '0');
    await user.tab();
    await user.tab();
    await user.tab();
    expect(plot).toHaveFocus();
    await waitFor(() => {
      expect(live).toHaveTextContent('Mon, Oct 19: Visitors 2,316, Signups 29');
    });
    await user.keyboard('{ArrowLeft}');
    await waitFor(() => {
      expect(live).toHaveTextContent('Sun, Oct 18: Visitors 1,270, Signups 28');
    });
    await user.keyboard('{Home}');
    await waitFor(() => {
      expect(live).toHaveTextContent('Mon, Sep 21: Visitors 1,000, Signups 1');
    });
    await user.keyboard('{ArrowRight}');
    await waitFor(() => {
      expect(live).toHaveTextContent('Tue, Sep 22: Visitors 1,010, Signups 2');
    });
    await user.keyboard('{End}');
    await waitFor(() => {
      expect(live).toHaveTextContent('Mon, Oct 19: Visitors 2,316');
    });
    expect(screen.getByRole('tooltip')).toHaveTextContent('Visitors');
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('tooltip')).toBeNull();
  });

  it('does not run past either end', async () => {
    const user = userEvent.setup();
    render(chart());
    const live = screen.getByRole('status');
    act(() => {
      screen.getByRole('group', { name: /chart/ }).focus();
    });
    await user.keyboard('{ArrowRight}{ArrowRight}');
    await waitFor(() => {
      expect(live).toHaveTextContent('Mon, Oct 19');
    });
  });
});

describe('states and accessibility', () => {
  it('says there is no data for an empty series', () => {
    render(
      chart({ series: [{ id: 'visitors', label: 'Visitors', slot: 1, data: [] }], extras: [] }),
    );
    expect(screen.getByRole('figure').querySelector('figcaption')).toHaveTextContent(
      'Visitors: no data.',
    );
  });

  it('has no serious axe violations in either view', async () => {
    const user = userEvent.setup();
    const { container } = render(chart());
    const run = async () => {
      const r = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
      return r.violations.filter((v) => v.impact === 'critical' || v.impact === 'serious');
    };
    expect(await run()).toEqual([]);
    await user.click(screen.getByRole('button', { name: 'Table' }));
    expect(await run()).toEqual([]);
  });
});

describe('TimeSeriesChart with month labels and annotations (DT7c-b S2)', () => {
  const months = ['2026-08-01', '2026-09-01', '2026-10-01'];
  const mrr = months.map((m, i) => ({ x: m, y: 40000 + i * 6000 }));
  const monthName = (iso: string) => ['Aug', 'Sep', 'Oct'][months.indexOf(iso)] ?? iso;

  function monthly(props: Partial<React.ComponentProps<typeof TimeSeriesChart>> = {}) {
    return (
      <TimeSeriesChart
        title="MRR by month"
        grain="month"
        xFormat={monthName}
        xFormatFull={(iso) => `${monthName(iso)} 2026`}
        axisFormat={(n) => `$${String(n / 1000)}k`}
        yFormat={(n) => `$${n.toLocaleString('en-US')}`}
        series={[{ id: 'mrr', label: 'MRR', slot: 1, data: mrr }]}
        {...props}
      />
    );
  }

  it('labels the axes with xFormat and axisFormat and summarises per month', () => {
    const { container } = render(monthly());
    const labels = [...container.querySelectorAll('svg text')].map((t) => t.textContent);
    expect(labels).toEqual(expect.arrayContaining(['Aug', 'Oct', '$0k', '$50k']));
    expect(screen.getByRole('figure').querySelector('figcaption')).toHaveTextContent(
      'MRR, Aug – Oct, monthly: min $40,000, max $52,000 (Oct), last $52,000.',
    );
  });

  it('names the month in full in the tooltip', async () => {
    const user = userEvent.setup();
    render(monthly());
    const plot = screen.getByRole('group', { name: /MRR by month chart/ });
    plot.focus();
    await user.keyboard('{ArrowLeft}');
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Sep 2026');
  });

  it('draws numbered annotations with their label', () => {
    const { container } = render(
      monthly({
        annotations: [{ at: '2026-09-01', label: 'Pinecrest Games won (Sep 22)' }],
      }),
    );
    const mark = container.querySelector('[data-annotation="1"]');
    expect(mark?.getAttribute('aria-label')).toBe('Annotation 1: Pinecrest Games won (Sep 22)');
  });
});
