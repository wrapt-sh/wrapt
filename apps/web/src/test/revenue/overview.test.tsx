import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockRevenue } from '@/mocks/revenue';
import { runAxe } from '../axe';
import { open, queryClient, setupRevenueWorld } from './harness';

setupRevenueWorld();

const tile = async (name: string) => within(await screen.findByRole('group', { name }));
const panel = (name: string) => screen.findByRole('region', { name });

describe('Revenue reports after a new build (DT7c-b review M4)', () => {
  it('reloads the open reports when the status shows another published build', async () => {
    await open('/revenue');
    expect((await tile('MRR')).getByText('$52,380')).toBeVisible();
    const build = mockRevenue.status.current_build;
    if (!build) throw new Error('the fixture has a published build');
    // A build lands: the status polls it, the report data behind it changed.
    mockRevenue.status.current_build = {
      ...build,
      id: '00000000-0000-7000-8000-0000000000b2',
      number: 13,
    };
    mockRevenue.summary.tiles.mrr_cents = 5400000;
    await queryClient.refetchQueries({
      predicate: (q) => q.queryKey.includes('status'),
    });
    expect(await (await tile('MRR')).findByText('$54,000')).toBeVisible();
  });
});

describe('Revenue Overview tiles (DT7c-b S2, mockup vRevenue)', () => {
  it("prints the six tiles with the mockup's labels, values and delta lines", async () => {
    await open('/revenue');
    const mrr = await tile('MRR');
    expect(mrr.getByText('$52,380')).toBeVisible();
    expect(mrr.getByText('+13.9% vs September · ARR $628.6k')).toBeVisible();

    const net = await tile('Net new MRR, October');
    expect(net.getByText('+$6,380')).toBeVisible();
    expect(net.getByText('+$8,560 in, −$2,180 out')).toBeVisible();

    const active = await tile('Active customers');
    expect(active.getByText('131')).toBeVisible();
    expect(active.getByText('148 subscriptions · 921 seats')).toBeVisible();

    const churn = await tile('Gross revenue churn');
    expect(churn.getByText('4.7%')).toBeVisible();
    expect(churn.getByText('4 customers churned this month')).toBeVisible();

    const nrr = await tile('Net MRR retention');
    expect(nrr.getByText('100.2%')).toBeVisible();
    expect(nrr.getByText('Expansion covers churn and contraction')).toBeVisible();

    const arpa = await tile('ARPA');
    expect(arpa.getByText('$400')).toBeVisible();
    expect(arpa.getByText('$56.87 per seat after annual discounts')).toBeVisible();
  });

  it("shows the server's definition of a tile as its tooltip", async () => {
    await open('/revenue');
    const group = await screen.findByRole('group', { name: 'ARPA' });
    expect(group).toHaveAttribute('title', expect.stringContaining('per seat it is MRR / seats'));
  });

  it('colours a falling MRR as bad and says so when there was no MRR before', async () => {
    mockRevenue.summary.tiles.mrr_change_bp = -250;
    await open('/revenue');
    const mrr = await tile('MRR');
    expect(mrr.getByText('−2.5% vs September · ARR $628.6k')).toHaveAttribute('data-tone', 'bad');
  });

  it('shows a dash for a ratio the server could not compute', async () => {
    delete mockRevenue.summary.tiles.gross_mrr_churn_bp;
    delete mockRevenue.summary.tiles.net_mrr_retention_bp;
    delete mockRevenue.summary.tiles.arpa_cents;
    delete mockRevenue.summary.tiles.arpa_per_seat_cents;
    await open('/revenue');
    expect((await tile('Gross revenue churn')).getByText('–')).toBeVisible();
    expect((await tile('Net MRR retention')).getByText('–')).toBeVisible();
    expect((await tile('ARPA')).getByText('–')).toBeVisible();
  });

  it("reads the page's source: ?source=eu is sent with every read", async () => {
    await open('/revenue?source=eu');
    await tile('MRR');
    const sent = mockRevenue.reads.filter((r) => r.path === '/api/v1/revenue/summary');
    expect(sent.length).toBeGreaterThan(0);
    expect(sent.every((r) => r.search.get('source') === 'eu')).toBe(true);
  });
});

describe('Revenue Overview panels', () => {
  it('draws the MRR chart and flips it to ARR', async () => {
    const user = userEvent.setup();
    await open('/revenue');
    const mrr = within(await panel('MRR'));
    expect(mrr.getByText('Last 12 months')).toBeVisible();
    expect(
      await mrr.findByText('MRR, Nov – Oct, monthly: min $9,800, max $52,380 (Oct), last $52,380.'),
    ).toBeVisible();
    expect(mrr.getByRole('button', { name: 'MRR' })).toHaveAttribute('aria-pressed', 'true');
    await user.click(mrr.getByRole('button', { name: 'ARR' }));
    expect(
      await mrr.findByText(
        'ARR, Nov – Oct, monthly: min $117,600, max $628,560 (Oct), last $628,560.',
      ),
    ).toBeVisible();
    expect(mrr.getByRole('button', { name: 'ARR' })).toHaveAttribute('aria-pressed', 'true');
  });

  it("draws the movements chart with the mockup's legend", async () => {
    await open('/revenue');
    const mov = within(await panel('MRR movements'));
    expect(mov.getByText('Bars show each movement; the dark line is net new MRR')).toBeVisible();
    for (const label of [
      'New business',
      'Expansion',
      'Reactivation',
      'Contraction',
      'Churn',
      'Net',
    ]) {
      expect(mov.getAllByText(label).length).toBeGreaterThan(0);
    }
    expect(
      await mov.findByText(/Net new MRR, Nov – Oct: min .*, max .*\(Oct\), last \+\$6,380\./),
    ).toBeVisible();
  });

  it('lists the top wins with names, never ids', async () => {
    await open('/revenue');
    const wins = within(await panel('Top wins'));
    const rows = (await wins.findAllByRole('row')).slice(1);
    expect(
      rows.map((r) =>
        within(r)
          .getAllByRole('cell')
          .map((c) => c.textContent),
      ),
    ).toEqual([
      ['Oct 8', 'Quillstack', 'New business', '+$1,800'],
      ['Oct 2', 'Quarry Labs', 'New business', '+$1,800'],
      ['Oct 1', 'Fernhill Studio', 'New business', '+$1,500'],
      ['Oct 19', 'Pinecrest Games', 'Expansion', '+$1,000'],
      ['Oct 17', 'Lumen Labs', 'New business', '+$600'],
    ]);
    expect(wins.queryByText(/cus_/)).toBeNull();
  });

  it('shows the cash collected rows and opens the Cash flow tab', async () => {
    const user = userEvent.setup();
    const { router } = await open('/revenue');
    const cash = within(await panel('Cash collected'));
    const rows = cash.getAllByText(/^(Today|Last 7 days|Last 30 days|Previous 30 days|All time)$/);
    expect(rows.map((r) => r.parentElement?.textContent)).toEqual([
      'Today$1,840',
      'Last 7 days$14,920',
      'Last 30 days$61,300+18%',
      'Previous 30 days$51,950',
      'All time$412,600',
    ]);
    await user.click(cash.getByRole('button', { name: 'Cash flow' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ tab: 'cash' });
    });
  });

  it('ends with the methodology footnote and the non-Stripe share', async () => {
    await open('/revenue');
    expect(
      await screen.findByText(/Trials don’t count as MRR until the first paid invoice\./),
    ).toBeVisible();
    expect(
      screen.getByText(/1\.2% of MRR comes from manual overrides, not Stripe\./),
    ).toBeVisible();
  });

  it('shows the zero state: zero tiles, no chart data and no wins', async () => {
    mockRevenue.summary = {
      ...mockRevenue.summary,
      mrr_series: [],
      movement_series: [],
      top_wins: [],
      non_stripe_mrr_bp: 0,
      cash: mockRevenue.summary.cash.map((w) => ({ ...w, gross_cents: 0, net_cents: 0 })),
      tiles: {
        ...mockRevenue.summary.tiles,
        mrr_cents: 0,
        previous_mrr_cents: 0,
        arr_cents: 0,
        net_new_mrr_cents: 0,
        mrr_in_cents: 0,
        mrr_out_cents: 0,
        active_customers: 0,
        active_subscriptions: 0,
        seats: 0,
        churned_customers: 0,
      },
    };
    delete mockRevenue.summary.tiles.mrr_change_bp;
    await open('/revenue');
    const mrr = await tile('MRR');
    expect(mrr.getByText('$0')).toBeVisible();
    expect(mrr.getByText('No MRR in September · ARR $0')).toBeVisible();
    expect((await tile('Active customers')).getByText('0 subscriptions · 0 seats')).toBeVisible();
    expect(await screen.findByText('No new or expansion movements in this period.')).toBeVisible();
    expect(screen.getAllByText(/no data\./)).toHaveLength(2);
    expect(screen.queryByText(/manual overrides/)).toBeNull();
  });

  it('says so when the Overview cannot be loaded', async () => {
    mockRevenue.failing = ['/api/v1/revenue/summary'];
    await open('/revenue');
    expect(await screen.findByText('The Overview could not be loaded.')).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = await open('/revenue');
    await panel('Top wins');
    await screen.findByText(/Last 12 months/);
    expect(await runAxe(container)).toEqual([]);
  });
});
