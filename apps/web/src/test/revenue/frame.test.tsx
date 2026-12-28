import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, setupRevenueWorld } from './harness';

setupRevenueWorld();

const MAYA = 0;
const TOM = 1;
const sections = () => screen.findByRole('navigation', { name: 'Revenue sections' });
const minutesAgo = (n: number) => new Date(Date.now() - n * 60_000).toISOString();

describe('Revenue frame (DT7c-b S1)', () => {
  it('titles the view Revenue with the sub line from the status', async () => {
    await open('/revenue');
    expect(await screen.findByRole('heading', { level: 1, name: 'Revenue' })).toBeVisible();
    const sub = await screen.findByText(/replaces ChartMogul/);
    expect(sub.textContent).toMatch(/^Stripe · replaces ChartMogul · refreshed \d{2}:\d{2}$/);
  });

  it('lists the eight tabs in order, Overview current', async () => {
    await open('/revenue');
    const nav = await sections();
    // The Customers tab carries the active-customer count once the summary has loaded (mockup).
    await within(nav).findByRole('button', { name: /^Customers\s?131$/ });
    expect(
      within(nav)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual([
      'Overview',
      'MRR movements',
      'Cohorts',
      'Customers131',
      'Cash flow',
      'Churn',
      'Metered',
      'Segments',
    ]);
    expect(within(nav).getByRole('button', { name: 'Overview' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('writes the tab to ?tab= and reads it back from the URL', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue');
    await user.click(await screen.findByRole('button', { name: 'Cohorts' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'cohorts' });
    });
    await user.click(screen.getByRole('button', { name: 'Overview' }));
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('tab');
    });
  });

  it('opens the tab named in the URL and ignores an unknown one', async () => {
    const first = await open('/revenue?tab=cash');
    const nav = await sections();
    expect(within(nav).getByRole('button', { name: 'Cash flow' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    first.unmount();
    await open('/revenue?tab=nonsense');
    expect(await screen.findByRole('button', { name: 'Overview' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('selects tabs with 1 to 8', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue');
    await sections();
    await user.keyboard('4');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'customers' });
    });
    await user.keyboard('8');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'segments' });
    });
    await user.keyboard('1');
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('tab');
    });
  });

  it('opens Customers and focuses the search box on /', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue');
    await sections();
    await user.keyboard('/');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'customers' });
    });
    await waitFor(() => {
      expect(screen.getByRole('searchbox', { name: 'Search customers' })).toHaveFocus();
    });
  });

  it('cycles the source with s: all, each source, all', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue');
    await sections();
    await user.keyboard('s');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ source: 'main' });
    });
    await user.keyboard('s');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ source: 'eu' });
    });
    await user.keyboard('s');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ source: 'all' });
    });
  });

  it('switches the source from the switcher menu', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue');
    await user.click(await screen.findByRole('button', { name: 'Source: All sources' }));
    await user.click(await screen.findByRole('menuitemradio', { name: 'EU account' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ source: 'eu' });
    });
    expect(screen.getByRole('button', { name: 'Source: EU account' })).toBeVisible();
  });

  it('shows no switcher with one source, and reads that source', async () => {
    mockRevenue.status.sources = mockRevenue.status.sources.slice(0, 1);
    await open('/revenue');
    await sections();
    expect(screen.queryByRole('button', { name: /^Source:/ })).toBeNull();
    expect(document.querySelector('[data-revenue-source="main"]')).not.toBeNull();
  });

  it('shows the checks badge green for fresh data and passing checks', async () => {
    await open('/revenue');
    const badge = await screen.findByText('Checks passing');
    expect(badge).toHaveAttribute('data-tone', 'ok');
  });

  it('turns the checks badge yellow when the data is over 60 minutes old', async () => {
    mockRevenue.status.data_through = minutesAgo(90);
    await open('/revenue');
    expect(await screen.findByText('Data is stale')).toHaveAttribute('data-tone', 'warn');
  });

  it('turns the checks badge yellow when the checks fail', async () => {
    mockRevenue.status.checks_failing_since = minutesAgo(20);
    await open('/revenue');
    expect(await screen.findByText('Checks failing')).toHaveAttribute('data-tone', 'warn');
  });

  it('opens the settings pages from the overflow menu', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue');
    await user.click(await screen.findByRole('button', { name: 'More' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Settings: Methodology' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/revenue/settings/methodology');
    });
    expect(await screen.findByRole('navigation', { name: 'Revenue settings' })).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/revenue');
    await sections();
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Revenue routes', () => {
  it('serves each settings page and refuses an unknown one', async () => {
    for (const section of ['sources', 'methodology', 'overrides', 'mapping']) {
      const view = await open(`/revenue/settings/${section}`);
      expect(
        await screen.findByRole('link', { name: new RegExp(`^${section}$`, 'i'), current: 'page' }),
      ).toBeVisible();
      expect((await screen.findAllByRole('heading', { level: 3 })).length).toBeGreaterThan(0);
      view.unmount();
    }
    const missing = await open('/revenue/settings/nothing');
    expect(await screen.findByText(/not found/i)).toBeVisible();
    missing.unmount();
  });

  it('sends the canonical customer link to the Customers tab with the drawer ref', async () => {
    const { router } = await open('/revenue/customers/main/cus_DT7cAcme01');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/revenue');
    });
    expect(router.state.location.search).toMatchObject({
      tab: 'customers',
      source: 'main',
      peek: 'stripe:main:cus_DT7cAcme01',
    });
  });
});

describe('Revenue empty and hidden states (D24)', () => {
  it('says "Revenue hidden" without the revenue data class and loads nothing', async () => {
    mockRevenue.anyone = true;
    await open('/revenue', { user: TOM });
    expect(await screen.findByText('Revenue hidden')).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Revenue sections' })).toBeNull();
  });

  it('says "Revenue hidden" when the server refuses the status', async () => {
    // The session claims the class, the server (Tom holds none) refuses with 403.
    await open('/revenue', { user: TOM, dataClasses: ['dc:revenue'] });
    expect(await screen.findByText('Revenue hidden')).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Revenue sections' })).toBeNull();
  });

  it('offers admins to connect Stripe when there is no source', async () => {
    mockRevenue.status = { runner_configured: true, sources: [] };
    await open('/revenue', { user: MAYA });
    expect(await screen.findByText('Connect Stripe', { selector: 'p' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Set up Revenue' })).toHaveAttribute(
      'href',
      '/revenue?setup=1',
    );
  });

  it('tells a member to ask a revenue admin when there is no source', async () => {
    mockRevenue.status = { runner_configured: true, sources: [] };
    mockRevenue.anyone = true;
    await open('/revenue', { user: TOM, dataClasses: ['dc:revenue'] });
    expect(await screen.findByText('Ask a revenue admin')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Set up Revenue' })).toBeNull();
  });

  it('shows the first import as the empty state until a build is published', async () => {
    const [first] = mockRevenue.status.sources;
    if (!first) throw new Error('fixture');
    mockRevenue.status = {
      runner_configured: true,
      sources: [{ ...first, last_backfill_at: null }],
    };
    await open('/revenue');
    expect(await screen.findByText('Importing your Stripe history')).toBeVisible();
    expect(screen.getByText('Importing')).toBeVisible();
    expect(screen.queryByRole('navigation', { name: 'Revenue sections' })).toBeNull();
  });

  it('says how far the first import is', async () => {
    const [first] = mockRevenue.status.sources;
    if (!first) throw new Error('fixture');
    mockRevenue.status = {
      runner_configured: true,
      sources: [{ ...first, last_backfill_at: null }],
      imports: [
        {
          source_id: first.id,
          first: true,
          planned: true,
          customers: { read: 40, months_done: 40, months: 40 },
          payments: { read: 90, months_done: 20, months: 60 },
        },
      ],
    };
    await open('/revenue');
    expect(await screen.findByText('Importing, 60%')).toBeVisible();
  });

  it('does nothing on 1 to 8 or s in an empty state', async () => {
    const user = userEvent.setup();
    mockRevenue.status = { runner_configured: true, sources: [] };
    const { router } = await open('/revenue');
    await screen.findByText('Connect Stripe', { selector: 'p' });
    await user.keyboard('4s');
    expect(router.state.location.search).not.toHaveProperty('tab');
    expect(router.state.location.search).not.toHaveProperty('source');
  });
});
