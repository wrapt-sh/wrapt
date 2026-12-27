import { render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { runAxe } from './test/axe';
import { Heatmap, type HeatmapRow } from './Heatmap';

const ROWS: HeatmapRow[] = [
  { id: 'a', label: 'Sep 7', size: 41, values: [100, 62, 54, 55.4, null] },
  { id: 'b', label: 'Sep 14', size: 38, values: [100, 40, null, null, null] },
];
const COLS = ['W0', 'W1', 'W2', 'W3', 'W4'];

describe('Heatmap', () => {
  it('is a grid with row headers, a size column and period columns, text in every cell', () => {
    render(<Heatmap title="Weekly retention" rows={ROWS} cols={COLS} />);
    const table = screen.getByRole('table', { name: 'Weekly retention' });
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual(['Size', ...COLS]);
    const row = within(table).getAllByRole('row')[1] as HTMLElement;
    expect(within(row).getByRole('rowheader')).toHaveTextContent('Sep 7');
    expect(
      within(row)
        .getAllByRole('cell')
        .map((c) => c.textContent),
    ).toEqual(['41', '100%', '62%', '54%', '55%', '']);
  });

  it('keeps text ink on every cell by default (white fails contrast in the light theme)', () => {
    render(<Heatmap title="Retention" rows={ROWS} cols={COLS} />);
    for (const t of ['100%', '62%', '54%', '55%'])
      expect(screen.getAllByText(t)[0]?.dataset['ink']).toBe('dark');
  });

  it('mixes --s1 into the surface at 0.8 of the value and switches to white ink from inkFrom', () => {
    render(<Heatmap title="Retention" rows={ROWS} cols={COLS} inkFrom={0.55} />);
    const cell = (text: string) => screen.getAllByText(text)[0] as HTMLElement;
    expect(cell('62%').dataset['ink']).toBe('light');
    expect(cell('62%').style.color).toBe('var(--on-glyph)');
    expect(cell('54%').dataset['ink']).toBe('dark');
    expect(cell('54%').style.color).toBe('var(--ink-strong)');
    expect(cell('55%').dataset['ink']).toBe('light'); // 55.4 rounds to 55: the mockup switches at >= 55
    expect(cell('62%').getAttribute('style')).toContain(
      'color-mix(in oklab, var(--s1) 50%, var(--surface))',
    );
    expect(cell('54%').getAttribute('style')).toContain('var(--s1) 43%');
  });

  it('moves the ink switch with inkFrom', () => {
    render(<Heatmap title="Retention" rows={ROWS} cols={COLS} inkFrom={0.9} />);
    expect(screen.getAllByText('62%')[0]?.dataset['ink']).toBe('dark');
    expect(screen.getAllByText('100%')[0]?.dataset['ink']).toBe('light');
  });

  it('renders a row marker slot and a custom value format and domain', () => {
    render(
      <Heatmap
        title="Revenue retention"
        rows={[{ id: 'x', label: 'Mar', values: [120, 80] }]}
        cols={['M0', 'M1']}
        domain={[0, 150]}
        inkFrom={0.55}
        format={(v) => `${String(v)}%`}
        renderRowMarker={(r) => <span data-testid="marker">after {r.label}</span>}
      />,
    );
    expect(screen.getByTestId('marker')).toHaveTextContent('after Mar');
    expect(screen.queryByText('Size')).toBeNull();
    expect(screen.getByText('120%').dataset['ink']).toBe('light');
    expect(screen.getByText('80%').dataset['ink']).toBe('dark'); // 80/150 = 0.53
  });

  it('widens the row header column for markers', () => {
    const { container } = render(<Heatmap title="T" rows={ROWS} cols={COLS} labelWidth={160} />);
    expect(container.querySelector('col')?.style.width).toBe('160px');
  });

  it('renders row labels as text', () => {
    const { container } = render(
      <Heatmap title="T" rows={[{ id: 'e', label: '<b>x</b>', values: [1] }]} cols={['C']} />,
    );
    expect(container.querySelector('b')).toBeNull();
  });

  it('has empty, loading and error states', () => {
    const { rerender } = render(<Heatmap title="T" rows={[]} cols={COLS} />);
    expect(screen.getByRole('status')).toHaveTextContent('No data');
    rerender(<Heatmap title="T" rows={ROWS} cols={COLS} status="loading" />);
    expect(screen.getByRole('status', { name: 'Loading T' })).toBeInTheDocument();
    rerender(<Heatmap title="T" rows={ROWS} cols={COLS} status="error" />);
    expect(screen.getByRole('alert')).toBeInTheDocument();
  });

  it('passes axe', async () => {
    const { container, rerender } = render(<Heatmap title="Retention" rows={ROWS} cols={COLS} />);
    expect(await runAxe(container)).toEqual([]);
    for (const status of ['loading', 'empty', 'error'] as const) {
      rerender(<Heatmap title="Retention" rows={ROWS} cols={COLS} status={status} />);
      expect(await runAxe(container)).toEqual([]);
    }
  });
});
