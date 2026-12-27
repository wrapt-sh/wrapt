import { screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

const panel = (name: string) => screen.findByRole('region', { name });
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);

describe('Churn tab (DT7c-b S3, PRD-09 REV-FR-17)', () => {
  it('shows the latest month as stats', async () => {
    await open('/revenue?tab=churn');
    const stats = await screen.findAllByRole('group', {
      name: /^(Customers churned|Gross MRR churn|Net MRR churn|Churned MRR)$/,
    });
    expect(stats.map((g) => g.textContent)).toEqual([
      'Customers churned5October 2026',
      'Gross MRR churn4.7%Churn and contraction',
      'Net MRR churn−0.2%Expansion and reactivation outweigh it',
      'Churned MRR$1,800Contraction $380',
    ]);
  });

  it('lists churn per month with start MRR, rates and the movements that make it', async () => {
    await open('/revenue?tab=churn');
    const table = within(await panel('Churn by month'));
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Month',
      'MRR at start',
      'Customers churned',
      'Churn',
      'Contraction',
      'Expansion',
      'Reactivation',
      'Gross churn',
      'Net churn',
    ]);
    const rows = table.getAllByRole('row').slice(1);
    expect(cells(rows[2] as HTMLElement)).toEqual([
      'October 2026',
      '$46,000',
      '5',
      '−$1,800',
      '−$380',
      '+$1,900',
      '+$360',
      '4.7%',
      '−0.2%',
    ]);
  });

  it('lists churned customers, labelling inferred churn, and reactivated ones', async () => {
    await open('/revenue?tab=churn');
    const churned = within(await panel('Churned customers'));
    const row = churned.getAllByRole('row').find((r) => within(r).queryByText('Orchard Mobile'));
    expect(cells(row as HTMLElement)).toEqual([
      'Oct 12',
      'Orchard Mobile',
      'Churn',
      '−$540',
      '$540 → $0 MRR · Payment stopped',
      'Monthly',
      'Unmapped → map',
    ]);
    const back = within(await panel('Reactivated customers'));
    expect(back.getByText('Nimbus Freight')).toBeVisible();
    expect(back.queryByText(/cus_/)).toBeNull();
  });

  it('shows empty lists and a zero state', async () => {
    mockRevenue.churn = { ...mockRevenue.churn, series: [], churned: [], reactivated: [] };
    await open('/revenue?tab=churn');
    expect(await screen.findByText('No churn data yet.')).toBeVisible();
    expect(screen.getByText('No customers churned in this period.')).toBeVisible();
    expect(screen.getByText('No customers came back in this period.')).toBeVisible();
  });

  it('says so when churn cannot be loaded', async () => {
    mockRevenue.failing = ['/api/v1/revenue/churn'];
    await open('/revenue?tab=churn');
    expect(await screen.findByText('Churn could not be loaded.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/revenue?tab=churn');
    await panel('Churned customers');
    await panel('Churn by month');
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Metered tab (DT7c-b S3, PRD-09 REV-FR-18)', () => {
  it('shows paid and open as stats', async () => {
    await open('/revenue?tab=metered');
    const stats = await screen.findAllByRole('group', { name: /^(Paid|Open|Metered total)$/ });
    expect(stats.map((g) => g.textContent)).toEqual([
      'Paid$1,295Oct 1 – Oct 20',
      'Open$80On open invoices',
      'Metered total$1,375Paid and open',
    ]);
  });

  it('draws the daily bars, paid against open', async () => {
    await open('/revenue?tab=metered');
    const chart = within(await panel('Metered revenue per day'));
    expect(chart.getByText('Paid')).toBeVisible();
    expect(chart.getByText('Open')).toBeVisible();
  });

  it('adds the days up per plan, with the product name', async () => {
    await open('/revenue?tab=metered');
    const table = within(await panel('Metered revenue by plan'));
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Plan',
      'Invoice lines',
      'Paid',
      'Open',
    ]);
    const rows = table.getAllByRole('row').slice(1);
    expect(rows.map(cells)).toEqual([
      ['API calls', '42', '$1,050', '$80'],
      ['Storage', '14', '$245', '$0'],
    ]);
  });

  it('shows an empty report as such', async () => {
    mockRevenue.metered = { ...mockRevenue.metered, items: [], paid_cents: 0, open_cents: 0 };
    await open('/revenue?tab=metered');
    expect(await screen.findByText('No metered revenue in this period.')).toBeVisible();
  });

  it('says so when metered revenue cannot be loaded', async () => {
    mockRevenue.failing = ['/api/v1/revenue/metered'];
    await open('/revenue?tab=metered');
    expect(await screen.findByText('Metered revenue could not be loaded.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/revenue?tab=metered');
    await panel('Metered revenue by plan');
    await panel('Metered revenue per day');
    expect(await runAxe(container)).toEqual([]);
  });
});
