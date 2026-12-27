import { screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { mockRevenue, resetMockRevenue } from '@/mocks/revenue';
import { MAYA, resetWorld, startApp, stopAllApps } from '../journeys/widget-app';

/*
 * ADR-0020 in real Chromium, where rows have layout: the Customers tab above 200 rows mounts a
 * window. Jsdom has no layout, so `customers-window.test.tsx` covers what does not depend on it.
 * Fictional data only.
 */
const TOTAL = 1000;

beforeEach(async () => {
  await resetWorld(MAYA);
  resetMockRevenue();
});
afterEach(() => {
  stopAllApps();
  resetMockRevenue();
});

describe('Customers tab above 200 rows in Chromium', { timeout: 30_000 }, () => {
  it('mounts a window of the loaded rows', async () => {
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
    mockRevenue.customerPageSize = 600;
    await startApp('/revenue?tab=customers');
    await screen.findByRole('columnheader', { name: 'Plan' }, { timeout: 15_000 });
    const panel = screen.getByRole('region', { name: 'Customers by MRR' });
    const table = within(panel).getByRole('table');
    await waitFor(() => {
      expect(table.querySelectorAll('tbody tr[data-index]').length).toBeGreaterThan(0);
    });
    expect(table.querySelectorAll('tbody tr:not([data-table-spacer])').length).toBeLessThan(120);
    expect(table).toHaveAttribute('aria-rowcount', '601');
    expect(table.querySelector('[data-table-spacer]')).not.toBeNull();
  });
});
