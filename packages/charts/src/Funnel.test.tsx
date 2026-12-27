import { fireEvent, render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { runAxe } from './test/axe';
import { Funnel, type FunnelSeries } from './Funnel';

const STEPS = ['Signed up', 'Connected a repo', 'First import'];
const ALL: FunnelSeries = { id: 'all', label: 'All workspaces', values: [1000, 640, 320] };
const A: FunnelSeries = { id: 'a', label: 'A: connect repo first', values: [500, 300, 120] };
const B: FunnelSeries = { id: 'b', label: 'B: reports first', values: [500, 350, 200] };

describe('Funnel', () => {
  it('draws bars as wide as the share of the first step, in --s1 for one series', () => {
    const { container } = render(<Funnel title="Activation funnel" steps={STEPS} series={[ALL]} />);
    const bars = [...container.querySelectorAll<HTMLElement>('[data-bar]')];
    expect(bars.map((b) => b.style.width)).toEqual(['100%', '64%', '32%']);
    expect(bars[0]?.style.background).toBe('var(--s1)');
    expect(bars.every((b) => b.getAttribute('title') !== null)).toBe(true);
  });

  it('shows the count on the first step and the share of the previous step after it', () => {
    render(<Funnel title="Activation funnel" steps={STEPS} series={[ALL]} />);
    const items = within(screen.getByRole('list')).getAllByRole('listitem');
    expect(items[0]).toHaveTextContent('Signed up');
    expect(items[0]).toHaveTextContent('1,000');
    expect(items[1]).toHaveTextContent('64%');
    expect(items[2]).toHaveTextContent('50%');
  });

  it('compares up to four series in --s1..--s4 and names them in the legend', () => {
    const extra = (id: string, n: number): FunnelSeries => ({
      id,
      label: id,
      values: [100 * n, 50 * n, 10 * n],
    });
    const { container } = render(
      <Funnel
        title="F"
        steps={STEPS}
        series={[A, B, extra('c', 1), extra('d', 2), extra('e', 3)]}
      />,
    );
    const firstStep = (
      container.querySelectorAll('ol > li')[0] as HTMLElement
    ).querySelectorAll<HTMLElement>('[data-bar]');
    expect([...firstStep].map((b) => b.style.background)).toEqual([
      'var(--s1)',
      'var(--s2)',
      'var(--s3)',
      'var(--s4)',
    ]);
    expect(container.querySelector('[data-bar="e"]')).toBeNull();
    expect(screen.queryByText('e')).toBeNull(); // the fifth series is dropped from the legend too
  });

  it('gives each compared bar its own width relative to its own first step', () => {
    const { container } = render(<Funnel title="F" steps={STEPS} series={[A, B]} />);
    const second = (
      container.querySelectorAll('ol > li')[1] as HTMLElement
    ).querySelectorAll<HTMLElement>('[data-bar]');
    expect([...second].map((b) => b.style.width)).toEqual(['60%', '70%']);
    expect(second[0]?.getAttribute('title')).toBe('A: connect repo first: 300');
    // the right-hand text carries the series name for screen readers
    expect(
      within(container.querySelector('ol') as HTMLElement).getAllByRole('listitem')[1],
    ).toHaveTextContent('A: connect repo first: 60%');
    expect(
      within(container.querySelector('ol') as HTMLElement).getAllByRole('listitem')[1],
    ).toHaveTextContent('B: reports first: 70%');
  });

  it('has a table view with the same values', () => {
    render(<Funnel title="F" steps={STEPS} series={[ALL]} />);
    fireEvent.click(screen.getByRole('button', { name: 'Table' }));
    const table = screen.getByRole('table');
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual(['Step', 'Count', 'From previous', 'From first']);
    const rows = within(table).getAllByRole('row');
    expect(
      within(rows[2] as HTMLElement)
        .getAllByRole('cell')
        .map((c) => c.textContent),
    ).toEqual(['640', '64%', '64%']);
    expect(
      within(rows[3] as HTMLElement)
        .getAllByRole('cell')
        .map((c) => c.textContent),
    ).toEqual(['320', '50%', '32%']);
    expect(
      within(rows[1] as HTMLElement)
        .getAllByRole('cell')
        .map((c) => c.textContent),
    ).toEqual(['1,000', '–', '–']);
  });

  it('has per-series table columns when comparing', () => {
    render(<Funnel title="F" steps={STEPS} series={[A, B]} />);
    fireEvent.click(screen.getByRole('button', { name: 'Table' }));
    expect(screen.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Step',
      'A: connect repo first',
      'A: connect repo first from previous',
      'A: connect repo first from first',
      'B: reports first',
      'B: reports first from previous',
      'B: reports first from first',
    ]);
  });

  it('passes axe, chart and table, and in each state', async () => {
    const { container, rerender } = render(<Funnel title="F" steps={STEPS} series={[A, B]} />);
    expect(await runAxe(container)).toEqual([]);
    fireEvent.click(screen.getByRole('button', { name: 'Table' }));
    expect(await runAxe(container)).toEqual([]);
    for (const status of ['loading', 'empty', 'error'] as const) {
      rerender(<Funnel title="F" steps={STEPS} series={[A, B]} status={status} />);
      expect(await runAxe(container)).toEqual([]);
    }
  });
});
