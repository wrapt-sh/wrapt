import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { describe, expect, it } from 'vitest';
import { StackedBarChart } from './StackedBarChart';

const x = ['2026-08-01', '2026-09-01', '2026-10-01'];
const month = (iso: string) => ['Aug', 'Sep', 'Oct'][x.indexOf(iso)] ?? iso;
const money = (n: number) => `${n < 0 ? '−' : '+'}$${Math.abs(n).toLocaleString('en-US')}`;

function chart(props: Partial<React.ComponentProps<typeof StackedBarChart>> = {}) {
  return (
    <StackedBarChart
      title="MRR movements by month"
      x={x}
      xFormat={month}
      xHeader="Month"
      series={[
        { id: 'new', label: 'New business', color: 'var(--mv-new)', values: [3000, 4200, 6300] },
        { id: 'expansion', label: 'Expansion', color: 'var(--mv-exp)', values: [900, 1100, 1900] },
        { id: 'churn', label: 'Churn', color: 'var(--mv-churn)', values: [-700, -900, -1800] },
      ]}
      net={{ label: 'Net new MRR', values: [3200, 4400, 6400] }}
      valueFormat={money}
      {...props}
    />
  );
}

describe('StackedBarChart', () => {
  it('is a figure with the title and a summary naming the net', () => {
    render(chart());
    const caption = screen.getByRole('figure').querySelector('figcaption');
    expect(caption).toHaveTextContent('MRR movements by month');
    expect(caption).toHaveTextContent(
      'Net new MRR, Aug – Oct: min +$3,200, max +$6,400 (Oct), last +$6,400.',
    );
  });

  it('paints one segment per non-zero value with the series colour and a net mark per bar', () => {
    const { container } = render(chart());
    expect(container.querySelectorAll('[data-series="new"]')).toHaveLength(3);
    expect(container.querySelector('[data-series="churn"]')?.getAttribute('style')).toContain(
      'var(--mv-churn)',
    );
    expect(container.querySelectorAll('line[data-net]')).toHaveLength(3);
  });

  it('draws no segment for a zero value', () => {
    const { container } = render(
      chart({
        series: [
          { id: 'new', label: 'New business', color: 'var(--mv-new)', values: [0, 4200, 6300] },
        ],
        net: undefined,
      }),
    );
    expect(container.querySelectorAll('[data-series="new"]')).toHaveLength(2);
    expect(container.querySelectorAll('line[data-net]')).toHaveLength(0);
  });

  it('labels the x axis with xFormat', () => {
    const { container } = render(chart());
    const labels = [...container.querySelectorAll('svg text')].map((t) => t.textContent);
    expect(labels).toEqual(expect.arrayContaining(['Aug', 'Sep', 'Oct']));
  });

  it('shows a tooltip with each series and the net on hover', async () => {
    const user = userEvent.setup();
    const { container } = render(chart());
    const plot = screen.getByRole('group', { name: /MRR movements by month chart/ });
    const svg = container.querySelector('svg');
    if (!svg) throw new Error('no svg');
    svg.getBoundingClientRect = () => new DOMRect(0, 0, 600, 240);
    await user.pointer({ target: plot, coords: { clientX: 560, clientY: 100 } });
    const tip = await screen.findByRole('tooltip');
    expect(tip).toHaveTextContent('Oct');
    expect(within(tip).getByText(/New business/)).toBeVisible();
    expect(tip).toHaveTextContent('+$6,300');
    expect(tip).toHaveTextContent('−$1,800');
    expect(tip).toHaveTextContent('Net new MRR');
  });

  it('reads with the arrow keys and announces the bar', async () => {
    const user = userEvent.setup();
    render(chart());
    const plot = screen.getByRole('group', { name: /MRR movements by month chart/ });
    plot.focus();
    await user.keyboard('{ArrowLeft}');
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Sep');
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('tooltip')).toBeNull();
  });

  it('switches to a table with every value and the net', async () => {
    const user = userEvent.setup();
    render(chart());
    await user.click(screen.getByRole('button', { name: 'Table' }));
    const table = screen.getByRole('table');
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual(['Month', 'New business', 'Expansion', 'Churn', 'Net new MRR']);
    expect(within(table).getByRole('row', { name: /Oct/ })).toHaveTextContent('+$6,300');
  });

  it('never renders a label as markup', () => {
    const { container } = render(
      chart({
        series: [
          { id: 'a', label: '<img src=x onerror=alert(1)>', color: 'var(--s1)', values: [1, 2, 3] },
        ],
      }),
    );
    expect(container.querySelector('img')).toBeNull();
  });

  it('has no axe violations', async () => {
    const { container } = render(chart());
    const result = await axe.run(container);
    expect(result.violations).toEqual([]);
  });

  it('says there is no data for an empty series', () => {
    render(chart({ x: [], series: [], net: undefined }));
    expect(screen.getByRole('figure')).toHaveTextContent('no data');
  });
});
