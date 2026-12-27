import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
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

describe('Cash flow tab (DT7c-b S3, mockup vRevenue)', () => {
  it('shows the five windows as stats', async () => {
    await open('/revenue?tab=cash');
    const stats = (await screen.findAllByRole('group')).filter((g) =>
      /^(Today|Last 7 days|Last 30 days|Previous 30 days|All time)$/.test(
        g.getAttribute('aria-label') ?? '',
      ),
    );
    expect(stats.map((g) => g.textContent)).toEqual([
      'Today$1,840As of Oct 20',
      'Last 7 days$14,920',
      'Last 30 days$61,300+18.0% vs previous 30 days',
      'Previous 30 days$51,950',
      'All time$412,600',
    ]);
    expect(within(stats[2] as HTMLElement).getByText(/vs previous 30 days/)).toHaveClass(
      'text-good-ink',
    );
  });

  it('draws the daily bars with the mockup legend and a table view', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=cash');
    const chart = within(await panel('Cash collected per day'));
    expect(chart.getByText('Monthly invoices')).toBeVisible();
    expect(chart.getByText('Prepayments')).toBeVisible();
    expect(
      await chart.findByText(
        /Total, Sep 21 – Oct 20: min \$391, max \$23,039 \(Oct 2\), last \$1,585\./,
      ),
    ).toBeVisible();
    await user.click(chart.getByRole('button', { name: 'Table' }));
    expect(chart.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Day',
      'Monthly invoices',
      'Prepayments',
    ]);
  });

  it('lists the prepayments with date, what and amount, and the refunds note', async () => {
    await open('/revenue?tab=cash');
    const table = within(await panel('Prepayments in the last 30 days'));
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Date',
      'What',
      'Amount',
    ]);
    const rows = table.getAllByRole('row').slice(1);
    expect(rows.map(cells)).toEqual([
      ['Sep 22', 'Pinecrest Games: Team, billed quarterly', '$19,500'],
      ['Oct 2', 'Quarry Labs: Team, billed yearly', '$21,600'],
      ['Oct 17', 'Lumen Labs: Team, billed yearly', '$7,200'],
      ['Oct 19', 'Pinecrest Games: Team, billed quarterly', '$2,000'],
    ]);
    expect(
      table.getByText('Annual and quarterly plans pay up front, so cash runs ahead of MRR'),
    ).toBeVisible();
    expect(
      table.getByText('Refunds count here, not in MRR: $180 refunded in the last 30 days.'),
    ).toBeVisible();
  });

  it('says there were no refunds and no prepayments when there are none', async () => {
    mockRevenue.cashflow = {
      ...mockRevenue.cashflow,
      prepayments: [],
      series: mockRevenue.cashflow.series.map((d) => ({ ...d, refunds_cents: 0 })),
    };
    await open('/revenue?tab=cash');
    expect(await screen.findByText('No prepayments in this period.')).toBeVisible();
    expect(screen.getByText('No refunds in the last 30 days.')).toBeVisible();
  });

  it('reads the cash flow of the chosen source', async () => {
    await open('/revenue?tab=cash&source=eu');
    await panel('Cash collected per day');
    const asked = mockRevenue.reads.find((r) => r.path.endsWith('/cashflow'));
    expect(asked?.search.get('source')).toBe('eu');
  });

  it('says so when the cash flow cannot be loaded', async () => {
    mockRevenue.failing = ['/api/v1/revenue/cashflow'];
    await open('/revenue?tab=cash');
    expect(await screen.findByText('The cash flow could not be loaded.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/revenue?tab=cash');
    await panel('Prepayments in the last 30 days');
    await panel('Cash collected per day');
    expect(await runAxe(container)).toEqual([]);
  });
});
