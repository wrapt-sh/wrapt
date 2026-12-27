import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  makeFunnel,
  makeSpend,
  makeWorld,
  problem,
  renderPage,
  serveWorld,
  type World,
} from './page-test-kit';
import { installServer, makeCampaign, seen } from './test-kit';
import { IMPORT_REFRESH_MS } from '../import-model';
import type { AdConnector, CampaignImport, FunnelStage, ImportSource } from '../types';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@wrapt/editor', async () => (await import('./page-test-kit')).editorMock());

const { FunnelPanel } = await import('./FunnelPanel');
const { SpendPanel } = await import('./SpendPanel');
const { CampaignPage } = await import('./CampaignPage');

installServer();
afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const BASE = '/api/v1/campaigns/MC-1';
const IMPORT = `${BASE}/import`;
const CONNECTORS = '/api/v1/campaigns/import/connectors';
const usd = (amount_minor: number) => ({ amount_minor, currency: 'USD' });

const source = (over: Partial<ImportSource> = {}): ImportSource => ({
  platform: 'meta',
  spend: usd(80000),
  impressions: 188000,
  clicks: 1460,
  first_day: '2026-10-06',
  imported_through: '2026-10-19',
  stale_since: null,
  objects: 2,
  status: 'active',
  pending_restatements: 0,
  ...over,
});

const connector = (platform: string, name: string): AdConnector => ({
  provider: `${platform}_ads`,
  name,
  platform,
  installed: true,
  connected: true,
});

/** Two sources (LinkedIn stale), reach rows (one unavailable) and one overlapping hand entry. */
const IMPORTED: CampaignImport = {
  sources: [
    source({
      platform: 'linkedin',
      spend: usd(198000),
      impressions: 412300,
      clicks: 3120,
      imported_through: '2026-10-11',
      stale_since: '2026-10-11',
      objects: 1,
      status: 'needs_reauth',
      pending_restatements: 2,
    }),
    source(),
  ],
  reach: [
    {
      platform: 'linkedin',
      object: 'Pilot program | founders',
      kind: 'campaign',
      window_from: '2026-07-20',
      window_to: '2026-10-19',
      reach: 96400,
      approximate: false,
      available: true,
      reason: null,
    },
    {
      platform: 'meta',
      object: 'Pilot attendees retargeting',
      kind: 'adset',
      window_from: '2026-10-06',
      window_to: '2026-10-19',
      reach: 44100,
      approximate: true,
      available: true,
      reason: null,
    },
    {
      platform: 'meta',
      object: 'LinkedIn pilot retargeting',
      kind: 'campaign',
      window_from: '2026-10-06',
      window_to: '2026-10-19',
      reach: 0,
      approximate: false,
      available: false,
      reason: 'ad_set_override',
    },
  ],
  overlaps: [
    {
      entry_id: 's1',
      amount: usd(50000),
      channel: 'linkedin',
      date: '2026-10-08',
      platform: 'linkedin',
    },
  ],
};

const reachStage: FunnelStage = {
  amount: null,
  available: true,
  cost_per: null,
  cost_reason: null,
  count: 10000,
  key: 'reach',
  unavailable_reason: null,
};

function world(over: Partial<World> = {}, campaign = {}): World {
  return makeWorld({
    campaign: makeCampaign('MC-1', { start: '2026-06-01', end: '2026-11-20', ...campaign }),
    spend: [
      makeSpend('s1', usd(50000), { date: '2026-10-08', channel: 'linkedin' }),
      makeSpend('s2', usd(198000), { date: '2026-10-09', channel: '', source: 'import' }),
      makeSpend('s3', usd(80000), { date: '2026-10-10', channel: '', source: 'import' }),
    ],
    funnel: makeFunnel({ stages: [reachStage] }),
    adImport: IMPORTED,
    adConnectors: [connector('linkedin', 'LinkedIn Ads'), connector('meta', 'Meta Ads')],
    ...over,
  });
}

function show(w: World, write?: Parameters<typeof serveWorld>[1]) {
  serveWorld(w, write);
  return renderPage(() => (
    <>
      <FunnelPanel campaignKey="MC-1" campaign={w.campaign} />
      <SpendPanel campaign={w.campaign} editable />
    </>
  ));
}

const spendRegion = async () => within(await screen.findByRole('region', { name: 'Spend' }));
const sourcesSwitch = async () =>
  (await spendRegion()).findByRole('switch', { name: 'Show ad sources' });
async function turnOn() {
  const user = userEvent.setup();
  await user.click(await sourcesSwitch());
  return user;
}
const importReads = () => seen.filter((r) => r.path.includes('/import'));
const funnelRow = async (name: string) => {
  const table = within(await screen.findByRole('table', { name: 'Funnel by stage' }));
  return within(table.getByRole('rowheader', { name }).closest('[role=row]') as HTMLElement);
};

describe('an untouched campaign page', () => {
  it('makes no import request and has the switch off', async () => {
    const w = world();
    serveWorld(w);
    renderPage(() => <CampaignPage campaignKey="MC-1" />);
    const spend = await spendRegion();
    expect((await spend.findAllByText('$3,280')).length).toBeGreaterThan(0);
    expect(await spend.findByRole('switch', { name: 'Show ad sources' })).toHaveAttribute(
      'aria-checked',
      'false',
    );
    expect(spend.queryByRole('table', { name: 'Spend by source' })).toBeNull();
    expect(importReads()).toEqual([]);
    expect(seen.some((r) => r.path === CONNECTORS)).toBe(false);
  });
});

describe('Show ad sources', () => {
  it('reads the summary and the connector names once for the spend panel and the funnel', async () => {
    show(world());
    await turnOn();
    await screen.findByRole('table', { name: 'Spend by source' });
    await screen.findByRole('rowheader', { name: 'LinkedIn Ads reach' });
    expect(importReads().filter((r) => r.path === IMPORT)).toHaveLength(1);
    expect(seen.filter((r) => r.path === CONNECTORS)).toHaveLength(1);
  });

  it('is remembered in this browser, and off again sends nothing new', async () => {
    const first = show(world());
    const user = await turnOn();
    await screen.findByRole('table', { name: 'Spend by source' });
    expect(window.localStorage.getItem('campaigns.adSources')).toBe('1');
    first.unmount();
    seen.length = 0;
    show(world());
    expect(await sourcesSwitch()).toHaveAttribute('aria-checked', 'true');
    await screen.findByRole('table', { name: 'Spend by source' });
    await user.click(await sourcesSwitch());
    expect(screen.queryByRole('table', { name: 'Spend by source' })).toBeNull();
    expect(window.localStorage.getItem('campaigns.adSources')).toBeNull();
  });

  it('says "Nothing imported." when the summary is empty', async () => {
    show(world({ adImport: { sources: [], reach: [], overlaps: [] }, spend: [] }));
    await turnOn();
    expect(await screen.findByText('Nothing imported.')).toBeInTheDocument();
    expect(screen.queryByRole('table', { name: 'Spend by source' })).toBeNull();
  });

  it('shows a load error with Try again', async () => {
    let failing = true;
    show(world(), (request) =>
      request.path === IMPORT && failing ? problem(500, 'internal') : undefined,
    );
    const user = await turnOn();
    expect(await screen.findByText('Could not load the ad sources.')).toBeInTheDocument();
    failing = false;
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByRole('table', { name: 'Spend by source' })).toBeInTheDocument();
  });
});

describe('Spend by source', () => {
  const table = async () => within(await screen.findByRole('table', { name: 'Spend by source' }));
  const rowOf = async (label: RegExp) => within((await table()).getByRole('row', { name: label }));

  it('has manual entries and one row per platform, with the platform names', async () => {
    show(world());
    await turnOn();
    const manual = await rowOf(/^Manual entries/);
    expect(manual.getByText('$500')).toBeInTheDocument();
    expect(manual.getByText('Entered by hand')).toBeInTheDocument();
    const linkedin = await rowOf(/^LinkedIn Ads/);
    expect(linkedin.getByText('$1,980')).toBeInTheDocument();
    expect(linkedin.getByText('412,300')).toBeInTheDocument();
    expect(linkedin.getByText('3,120')).toBeInTheDocument();
    expect(linkedin.getByText(/1 ad campaign/)).toBeInTheDocument();
    expect(linkedin.getByText('Imported rows are read-only')).toBeInTheDocument();
    const meta = await rowOf(/^Meta Ads/);
    expect(meta.getByText('$800')).toBeInTheDocument();
    expect(meta.getByText(/2 ad campaigns/)).toBeInTheDocument();
  });

  it('shows a warning for a blocked or unset-up platform and a never-imported one that needs a token', async () => {
    show(
      world({
        adImport: {
          sources: [
            source({
              platform: 'google',
              imported_through: null,
              stale_since: null,
              status: 'blocked_currency',
            }),
            source({
              platform: 'linkedin',
              imported_through: null,
              stale_since: null,
              status: 'needs_reauth',
            }),
            source({ platform: 'meta', imported_through: null, status: 'needs_setup' }),
          ],
          reach: [],
          overlaps: [],
        },
      }),
    );
    await turnOn();
    expect(
      (await rowOf(/^google/)).getByText(
        /Nothing is imported: the account is billed in another currency/,
      ),
    ).toBeInTheDocument();
    expect(
      (await rowOf(/^LinkedIn Ads/)).getByText('The token needs to be renewed'),
    ).toBeInTheDocument();
    expect(
      (await rowOf(/^Meta Ads/)).getByText(/Nothing is imported: the account needs setup/),
    ).toBeInTheDocument();
  });

  it('manual plus imported reconciles with the total of the spend panel', async () => {
    show(world());
    await turnOn();
    const spend = await spendRegion();
    expect((await spend.findAllByText('$3,280')).length).toBeGreaterThan(0);
    // $500 by hand + $1,980 + $800 imported.
    const rows = await table();
    expect(rows.getByText('$500')).toBeInTheDocument();
    expect(rows.getByText('$1,980')).toBeInTheDocument();
    expect(rows.getByText('$800')).toBeInTheDocument();
  });

  it('says "imported through", the stale note and the restatements; never imported is explicit', async () => {
    show(
      world({
        adImport: {
          sources: [
            source({
              platform: 'linkedin',
              imported_through: '2026-10-11',
              stale_since: '2026-10-11',
              status: 'needs_reauth',
              pending_restatements: 2,
            }),
            source({ platform: 'google', imported_through: null }),
          ],
          reach: [],
          overlaps: [],
        },
      }),
    );
    await turnOn();
    const linkedin = await rowOf(/^LinkedIn Ads/);
    expect(linkedin.getByText('Imported through Oct 11')).toBeInTheDocument();
    expect(
      linkedin.getByText('Stale since Oct 11: the token needs to be renewed'),
    ).toBeInTheDocument();
    expect(
      linkedin.getByText('2 restated days wait for a person to apply them'),
    ).toBeInTheDocument();
    const google = await rowOf(/^google/);
    expect(google.getByText('Not yet imported')).toBeInTheDocument();
    expect(google.queryByText(/Imported through/)).toBeNull();
  });

  it('marks imported entries read-only: a lock and no Edit or Delete', async () => {
    show(world());
    const spend = await spendRegion();
    expect(
      await spend.findByRole('button', { name: 'Edit spend of $500 on Oct 8' }),
    ).toBeInTheDocument();
    expect(
      spend.getByRole('button', { name: 'Delete spend of $500 on Oct 8' }),
    ).toBeInTheDocument();
    expect(spend.queryByRole('button', { name: /spend of \$1,980/ })).toBeNull();
    expect(spend.queryByRole('button', { name: /spend of \$800/ })).toBeNull();
    const locks = spend.getAllByRole('img', { name: 'Imported rows are read-only' });
    expect(locks).toHaveLength(2);
    expect(locks[0]).toHaveAttribute('title', 'Imported rows are read-only');
  });

  describe('the overlap notice', () => {
    const NOTICE =
      'A hand entry of $500 on Oct 8 (LinkedIn Ads) overlaps LinkedIn Ads spend imported for the same dates. Counting both would double the cost.';

    it('names the entry and offers both choices', async () => {
      show(world());
      await turnOn();
      const list = within(await screen.findByRole('list', { name: 'Overlapping hand entries' }));
      expect(list.getByText(NOTICE)).toBeInTheDocument();
      expect(list.getByRole('button', { name: 'Keep both' })).toBeInTheDocument();
      expect(list.getByRole('button', { name: 'Remove the manual entry' })).toBeInTheDocument();
    });

    it('Keep both dismisses it, remembered per campaign and entry in this browser', async () => {
      const first = show(world());
      const user = await turnOn();
      await user.click(await screen.findByRole('button', { name: 'Keep both' }));
      expect(screen.queryByText(NOTICE)).toBeNull();
      expect(window.localStorage.getItem('campaigns.overlapKept.MC-1.s1')).toBe('1');
      expect(seen.filter((r) => r.method !== 'GET')).toEqual([]);
      first.unmount();
      show(world());
      await screen.findByRole('table', { name: 'Spend by source' });
      expect(screen.queryByText(NOTICE)).toBeNull();
    });

    it('Remove the manual entry deletes it and the summary refreshes', async () => {
      const w = world();
      show(w, (request) => {
        if (request.method !== 'DELETE' || request.path !== `${BASE}/spend/s1`) return undefined;
        w.spend = w.spend.filter((e) => e.id !== 's1');
        w.adImport = { ...IMPORTED, overlaps: [] };
        return { body: {} };
      });
      const user = await turnOn();
      await user.click(await screen.findByRole('button', { name: 'Remove the manual entry' }));
      await waitFor(() => {
        expect(
          seen.filter((r) => r.method === 'DELETE' && r.path === `${BASE}/spend/s1`),
        ).toHaveLength(1);
      });
      await waitFor(() => {
        expect(screen.queryByText(NOTICE)).toBeNull();
      });
      expect(window.localStorage.getItem('campaigns.overlapKept.MC-1.s1')).toBeNull();
    });
  });
});

describe('Show ad sources: refresh', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('reads the summary again on an interval while the switch is on', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    show(world());
    await turnOn();
    await screen.findByRole('table', { name: 'Spend by source' });
    const before = importReads().filter((r) => r.path === IMPORT).length;
    await vi.advanceTimersByTimeAsync(IMPORT_REFRESH_MS);
    await vi.waitFor(() => {
      expect(importReads().filter((r) => r.path === IMPORT).length).toBeGreaterThan(before);
    });
  });

  it('never reads on an interval while the switch is off', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    show(world());
    await sourcesSwitch();
    await vi.advanceTimersByTimeAsync(IMPORT_REFRESH_MS * 3);
    expect(importReads()).toEqual([]);
  });
});

describe('the funnel with ad sources', () => {
  it('adds no source rows while the switch is off', async () => {
    show(world());
    await funnelRow('Reach');
    expect(screen.queryByRole('rowheader', { name: 'LinkedIn Ads reach' })).toBeNull();
    expect(screen.queryByRole('rowheader', { name: /impressions/ })).toBeNull();
  });

  it('puts one reach row per object after Reach, never summed, with the platform-reported note', async () => {
    show(world());
    await turnOn();
    const table = within(await screen.findByRole('table', { name: 'Funnel by stage' }));
    await table.findByRole('rowheader', { name: 'LinkedIn Ads reach' });
    const headers = table.getAllByRole('rowheader').map((h) => h.textContent);
    expect(headers.slice(0, 1)).toEqual(['Reach']);
    expect(headers.slice(1, 5)).toEqual([
      'LinkedIn Ads reach',
      'Meta Ads reach',
      'Meta Ads reach, rest of the ad campaign: unavailable',
      'LinkedIn Ads impressions',
    ]);
    const linkedin = await funnelRow('LinkedIn Ads reach');
    expect(linkedin.getByText('96,400')).toBeInTheDocument();
    expect(
      linkedin.getByText(
        'Pilot program | founders · platform-reported, latest 92 days (Jul 20 to Oct 19)',
      ),
    ).toBeInTheDocument();
    const meta = await funnelRow('Meta Ads reach');
    expect(meta.getByText('44,100')).toBeInTheDocument();
    expect(
      meta.getByText(
        'Pilot attendees retargeting · platform-reported, approximate, Oct 6 to Oct 19',
      ),
    ).toBeInTheDocument();
    expect(screen.queryByText('140,500')).toBeNull();
  });

  it('prints the unavailable reach row as "Unavailable" with its reason', async () => {
    show(world());
    await turnOn();
    const rest = await funnelRow('Meta Ads reach, rest of the ad campaign: unavailable');
    expect(rest.getByText('Unavailable')).toBeInTheDocument();
    expect(
      rest.getByText(/an ad set of this ad campaign feeds another campaign/),
    ).toBeInTheDocument();
  });

  it('prints impressions per platform, platform-reported', async () => {
    show(world());
    await turnOn();
    const linkedin = await funnelRow('LinkedIn Ads impressions');
    expect(linkedin.getByText('412,300')).toBeInTheDocument();
    expect(linkedin.getByText('Platform-reported')).toBeInTheDocument();
    const meta = await funnelRow('Meta Ads impressions');
    expect(meta.getByText('188,000')).toBeInTheDocument();
  });

  it('says a platform has no reach figure without claiming it reports impressions only', async () => {
    show(
      world({
        adImport: { sources: [source({ platform: 'google' })], reach: [], overlaps: [] },
      }),
    );
    await turnOn();
    const google = await funnelRow('google impressions');
    expect(google.getByText('Platform-reported; no reach figure')).toBeInTheDocument();
    expect(screen.queryByText(/impressions only/)).toBeNull();
  });

  it('labels "latest 92 days" only when the campaign runs longer than the window', async () => {
    show(world({}, { start: '2026-10-06', end: '2026-11-20' }));
    await turnOn();
    const linkedin = await funnelRow('LinkedIn Ads reach');
    expect(
      linkedin.getByText('Pilot program | founders · platform-reported, Jul 20 to Oct 19'),
    ).toBeInTheDocument();
    expect(screen.queryByText(/latest 92 days/)).toBeNull();
  });
});
