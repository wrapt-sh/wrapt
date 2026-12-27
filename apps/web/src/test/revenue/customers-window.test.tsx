import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

const TOTAL = 1000;

function fillCustomers(): void {
  const base = mockRevenue.customers[0];
  if (!base) throw new Error('fixture customer missing');
  mockRevenue.customers = Array.from({ length: TOTAL }, (_, i) => ({
    ...base,
    customer: {
      source: base.customer.source,
      customer_id: `cus_fixture${String(i + 1)}`,
      name: `Fixture Customer ${String(i + 1)}`,
    },
  }));
}

describe('Customers tab above 200 rows', { timeout: 30_000 }, () => {
  it('reports every row to assistive tech and keeps peek and Load more', async () => {
    fillCustomers();
    mockRevenue.customerPageSize = 600;
    const user = userEvent.setup();
    const { router } = await open('/revenue?tab=customers');
    await screen.findByRole('columnheader', { name: 'Plan' });
    const panel = screen.getByRole('region', { name: 'Customers by MRR' });
    const table = within(panel).getByRole('table');
    await waitFor(() => {
      expect(table.querySelectorAll('tbody tr[data-index]').length).toBeGreaterThan(0);
    });
    const mounted = table.querySelectorAll('tbody tr:not([data-table-spacer])').length;
    expect(mounted).toBeGreaterThan(0);
    expect(table).toHaveAttribute('aria-rowcount', '601');
    expect(screen.getByRole('button', { name: 'Load more customers' })).toBeVisible();
    // jsdom has no layout, so which rows are in the window is not fixed: open the first mounted one.
    const first =
      Number(table.querySelector('tbody tr[data-index]')?.getAttribute('data-index')) + 1;
    await user.click(
      within(table).getByRole('button', { name: `Fixture Customer ${String(first)}` }),
    );
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        peek: `stripe:main:cus_fixture${String(first)}`,
      });
    });
  });
});
