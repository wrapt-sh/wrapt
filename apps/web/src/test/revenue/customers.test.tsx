import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

const PINECREST = 'stripe:main:cus_DT7cpinecrestgames';
/** The Customers panel once its table has loaded (the loading panel has the same name). */
const panel = async (name: string) => {
  await screen.findByRole('columnheader', { name: 'Plan' });
  return screen.getByRole('region', { name });
};
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);
const dataRows = (table: HTMLElement) => within(table).getAllByRole('row').slice(1);
const customerReads = () => mockRevenue.reads.filter((r) => r.path.endsWith('/revenue/customers'));

describe('Customers tab (DT7c-b S3, PRD-09 REV-FR-13)', () => {
  it('lists customers by MRR with the mockup columns and a Linked column', async () => {
    await open('/revenue?tab=customers');
    const table = within(await panel('Customers by MRR'));
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Customer',
      'Plan',
      'Billing',
      'Seats',
      'MRR',
      'Paying since',
      'Linked',
    ]);
    const rows = dataRows(await panel('Customers by MRR'));
    expect(rows).toHaveLength(8);
    expect(cells(rows[0] as HTMLElement)).toEqual([
      'Pinecrest Games',
      'Team',
      'Quarterly',
      '150',
      '$7,500',
      'Sep 22',
      'Pinecrest Games',
    ]);
    expect(screen.getByText('Showing 8 of 8')).toBeVisible();
  });

  it('follows next_cursor with Load more and offers the plans of every loaded page', async () => {
    mockRevenue.customerPageSize = 3;
    const user = userEvent.setup();
    await open('/revenue?tab=customers');
    expect(dataRows(await panel('Customers by MRR'))).toHaveLength(3);
    expect(screen.getByText('Showing 3 of 8')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Load more customers' }));
    await waitFor(() => {
      expect(dataRows(screen.getByRole('region', { name: 'Customers by MRR' }))).toHaveLength(6);
    });
    await user.click(screen.getByRole('button', { name: 'Load more customers' }));
    await waitFor(() => {
      expect(dataRows(screen.getByRole('region', { name: 'Customers by MRR' }))).toHaveLength(8);
    });
    expect(screen.getByText('Showing 8 of 8')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Load more customers' })).toBeNull();
    expect(customerReads().map((r) => r.search.get('cursor'))).toEqual([null, '3', '6']);
    const control = screen.getByRole('group', { name: 'Plan' });
    expect(
      within(control)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['All plans', 'Pilot', 'Team']);
  });

  it('shows the company by name, or "Unmapped → map" to the mapping settings', async () => {
    await open('/revenue?tab=customers');
    const rows = dataRows(await panel('Customers by MRR'));
    expect(within(rows[0] as HTMLElement).getAllByText('Pinecrest Games')).toHaveLength(2);
    const unmapped = within(rows[3] as HTMLElement).getByRole('link', { name: 'Unmapped → map' });
    expect(unmapped).toHaveAttribute('href', expect.stringContaining('/revenue/settings/mapping'));
  });

  it('shows the seats summary of the customers the filters match', async () => {
    await open('/revenue?tab=customers');
    const seats = await screen.findByRole('group', { name: 'Seats' });
    expect(seats).toHaveTextContent('310');
    expect(seats).toHaveTextContent('304 paid · 6 free');
    expect(screen.getByRole('group', { name: 'Paid seats per customer' })).toHaveTextContent('38');
  });

  it('filters by plan through the segment control and sends the plan to the server', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue?tab=customers');
    await panel('Customers by MRR');
    const control = screen.getByRole('group', { name: 'Plan' });
    expect(
      within(control)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['All plans', 'Pilot', 'Team']);
    await user.click(within(control).getByRole('button', { name: 'Pilot' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ plan: 'Pilot' });
    });
    await waitFor(() => {
      expect(dataRows(screen.getByRole('region', { name: 'Customers by MRR' }))).toHaveLength(2);
    });
    expect(screen.getByText('Showing 2 of 8')).toBeVisible();
    expect(customerReads().some((r) => r.search.get('plan') === 'Pilot')).toBe(true);
    expect(within(control).getByRole('button', { name: 'Pilot' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByRole('group', { name: 'Seats' })).toHaveTextContent('54 paid');
  });

  it('searches by name through ?q=', async () => {
    const user = userEvent.setup();
    await open('/revenue?tab=customers');
    await panel('Customers by MRR');
    await user.type(screen.getByRole('searchbox', { name: 'Search customers' }), 'pine');
    await waitFor(() => {
      expect(dataRows(screen.getByRole('region', { name: 'Customers by MRR' }))).toHaveLength(1);
    });
    expect(customerReads().some((r) => r.search.get('q') === 'pine')).toBe(true);
  });

  it('reads the customers of the chosen source', async () => {
    await open('/revenue?tab=customers&source=main');
    await panel('Customers by MRR');
    expect(customerReads().every((r) => r.search.get('source') === 'main')).toBe(true);
  });

  it('opens the customer in the drawer from a row, with ?peek=', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue?tab=customers');
    await panel('Customers by MRR');
    await user.click(screen.getByRole('button', { name: 'Quillstack' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        peek: 'stripe:main:cus_DT7cquillstack',
      });
    });
    const drawer = await screen.findByRole('dialog');
    expect(await within(drawer).findByRole('heading', { name: 'Quillstack' })).toBeVisible();
  });

  it('reports a failed customers read', async () => {
    mockRevenue.failing.push('/api/v1/revenue/customers');
    await open('/revenue?tab=customers');
    expect(await screen.findByText('Customers could not be loaded.')).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/revenue?tab=customers');
    await panel('Customers by MRR');
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Customer drawer (DT7c-b S3, ADR-0026)', () => {
  it('shows the customer by name with MRR, plan, billing, seats and paying since', async () => {
    await open(`/revenue?tab=customers&peek=${PINECREST}`);
    const drawer = await screen.findByRole('dialog');
    expect(await within(drawer).findByRole('heading', { name: 'Pinecrest Games' })).toBeVisible();
    const revenue = within(await within(drawer).findByRole('region', { name: 'Revenue' }));
    expect(revenue.getByText('$7,500 MRR')).toBeVisible();
    expect(
      revenue.getByText('Team, quarterly · 150 seats · paying since Sep 22', { exact: false }),
    ).toBeVisible();
  });

  it('lists the movement history and the MRR by month', async () => {
    await open(`/revenue?tab=customers&peek=${PINECREST}`);
    const drawer = await screen.findByRole('dialog');
    const history = within(await within(drawer).findByRole('region', { name: 'Movement history' }));
    expect(history.getByText('Oct 19: Expansion +$1,000', { exact: false })).toBeVisible();
    const months = within(await within(drawer).findByRole('region', { name: 'MRR by month' }));
    expect(months.getByText('Oct 2026')).toBeVisible();
    expect(months.getByText('$7,500')).toBeVisible();
  });

  it('links the company by name and gives the evidence of the link', async () => {
    await open(`/revenue?tab=customers&peek=${PINECREST}`);
    const drawer = await screen.findByRole('dialog');
    const linked = within(await within(drawer).findByRole('region', { name: 'Linked to' }));
    expect(linked.getByText('Pinecrest Games')).toBeVisible();
    expect(linked.getByText(/Company: from the product account/)).toBeVisible();
    expect(linked.getByText(/Account: app:acct_DT7cc-11, by product trait/)).toBeVisible();
  });

  it('says "Unmapped → map" for a customer without a company', async () => {
    await open('/revenue?tab=customers&peek=stripe:main:cus_DT7cquarrylabs');
    const drawer = await screen.findByRole('dialog');
    expect(await within(drawer).findByRole('link', { name: 'Unmapped → map' })).toBeVisible();
  });

  it('lists the subscription items and keeps the Stripe id as secondary detail', async () => {
    await open(`/revenue?tab=customers&peek=${PINECREST}`);
    const drawer = await screen.findByRole('dialog');
    const subs = within(await within(drawer).findByRole('region', { name: 'Subscriptions' }));
    expect(subs.getByText('Team · 150 × $50', { exact: false })).toBeVisible();
    expect(within(drawer).getByText('cus_DT7cpinecrestgames')).toBeVisible();
  });

  it('opens from the canonical route onto the Customers tab with the drawer', async () => {
    const { router } = await open('/revenue/customers/main/cus_DT7cpinecrestgames');
    const drawer = await screen.findByRole('dialog');
    expect(await within(drawer).findByRole('heading', { name: 'Pinecrest Games' })).toBeVisible();
    expect(router.state.location.pathname).toBe('/revenue');
    expect(router.state.location.search).toMatchObject({ tab: 'customers', peek: PINECREST });
    expect(await screen.findByRole('button', { name: /^Customers/, hidden: true })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('copies the canonical module link, and following it opens the drawer without a graph entry', async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    await open(`/revenue?tab=customers&peek=${PINECREST}`);
    const drawer = await screen.findByRole('dialog');
    await user.click(await within(drawer).findByRole('button', { name: 'Copy link' }));
    const copied = writeText.mock.calls[0]?.[0] as string;
    expect(copied).toBe(`${window.location.origin}/revenue/customers/main/cus_DT7cpinecrestgames`);
    expect(copied).not.toContain('/r/');
    // Following it: the canonical route redirects to the Customers tab; no /r/ resolution runs.
    const followed = await open(new URL(copied).pathname);
    const reopened = await screen.findByRole('dialog');
    expect(await within(reopened).findByRole('heading', { name: 'Pinecrest Games' })).toBeVisible();
    expect(followed.router.state.location.pathname).toBe('/revenue');
  });

  it('says so when the customer is not found', async () => {
    await open('/revenue?tab=customers&peek=stripe:main:cus_DT7cmissing');
    const drawer = await screen.findByRole('dialog');
    expect(await within(drawer).findByText('Customer not found.')).toBeVisible();
  });

  it('closes with Close and leaves the tab', async () => {
    const user = userEvent.setup();
    const { router } = await open(`/revenue?tab=customers&peek=${PINECREST}`);
    const drawer = await screen.findByRole('dialog');
    await within(drawer).findByRole('heading', { name: 'Pinecrest Games' });
    await user.click(within(drawer).getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('peek');
    });
    expect(router.state.location.search).toMatchObject({ tab: 'customers' });
  });

  it('has no accessibility violations', async () => {
    await open(`/revenue?tab=customers&peek=${PINECREST}`);
    const drawer = await screen.findByRole('dialog');
    await within(drawer).findByRole('region', { name: 'Subscriptions' });
    expect(await runAxe(drawer)).toEqual([]);
  });
});
