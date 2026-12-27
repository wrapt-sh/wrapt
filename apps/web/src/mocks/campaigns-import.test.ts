import { describe, expect, it } from 'vitest';
import { mockCampaigns, resetMockCampaigns } from './campaigns';
import { campaignImportHandlers } from './campaigns-import';
import { handlerPaths } from './handlers';
import { startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface Account {
  id: string;
  platform: string;
  platform_account_id: string;
  name: string;
  currency: string;
  status: string;
  status_detail: string;
  last_success_at: string | null;
  token_expires_at: string | null;
}
interface AdObject {
  id: string;
  platform: string;
  kind: string;
  name: string;
  state: string;
  campaign: string | null;
  how: string | null;
  ignore_reason: string | null;
  parent_name: string | null;
  spend_30d: { amount_minor: number; currency: string } | null;
  utm_values: string[];
  suggestion: { campaign: string; reason: string } | null;
}
interface Run {
  id: string;
  account_id: string;
  kind: string;
  status: string;
  window_from: string;
  window_to: string;
  error_code: string | null;
}
interface Summary {
  sources: {
    platform: string;
    spend: { amount_minor: number; currency: string };
    impressions: number;
    clicks: number;
    imported_through: string | null;
    stale_since: string | null;
    status: string;
    objects: number;
    pending_restatements: number;
  }[];
  reach: {
    platform: string;
    object: string;
    available: boolean;
    reason: string | null;
    reach: number;
  }[];
  overlaps: { entry_id: string; platform: string; channel: string; date: string }[];
}
interface Problem {
  code: string;
  module_code?: string;
  errors?: { pointer: string }[];
}

mockServer(resetMockCampaigns);

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `imp-${String((counter += 1))}` });
const patch = (path: string, body: unknown) => request(path, 'PATCH', body, key());
const post = (path: string, body: unknown = {}) => request(path, 'POST', body, key());
const accounts = async () =>
  (await json<{ items: Account[] }>(await request('campaigns/import/accounts'))).items;
const objects = async (state?: string) =>
  json<{ items: AdObject[]; truncated: boolean }>(
    await request(`campaigns/import/objects${state === undefined ? '' : `?state=${state}`}`),
  );
const byName = <T extends { name: string }>(list: T[], name: string): T => {
  const found = list.find((x) => x.name === name);
  if (!found) throw new Error(`No ${name}`);
  return found;
};

describe('the registration', () => {
  it('serves the eight import operations and the campaign summary', () => {
    expect([...new Set(handlerPaths(campaignImportHandlers))].sort()).toEqual([
      '/api/v1/campaigns/import/accounts',
      '/api/v1/campaigns/import/accounts/{id}',
      '/api/v1/campaigns/import/accounts/{id}:resync',
      '/api/v1/campaigns/import/connectors',
      '/api/v1/campaigns/import/objects',
      '/api/v1/campaigns/import/objects/{id}',
      '/api/v1/campaigns/import/runs',
      '/api/v1/campaigns/import/unattributed',
      '/api/v1/campaigns/{key}/import',
    ]);
  });
});

describe('GET /campaigns/import/accounts', () => {
  it('lists the fictional Acme accounts of three platforms', async () => {
    const list = await accounts();
    expect(list.map((a) => [a.platform, a.name, a.status])).toEqual([
      ['meta', 'Acme Growth EU', 'active'],
      ['meta', 'Acme Dev Tools', 'off'],
      ['google', 'Acme Search', 'active'],
      ['google', 'Acme Brand EU', 'blocked_currency'],
      ['linkedin', 'Acme B2B Ads', 'needs_reauth'],
    ]);
    expect(byName(list, 'Acme Brand EU')).toMatchObject({ currency: 'EUR', last_success_at: null });
    expect(byName(list, 'Acme B2B Ads').token_expires_at).not.toBeNull();
  });

  it('refuses an agent', async () => {
    const agent = await request('campaigns/import/accounts', 'GET', undefined, {
      'x-mock-principal': 'agent',
    });
    expect(agent.status).toBe(403);
    expect((await json<Problem>(agent)).module_code).toBe('campaigns.agent_unsupported');
  });
});

describe('PATCH /campaigns/import/accounts/{id}', () => {
  it('lets an admin switch an account on and off, and keeps it', async () => {
    const off = byName(await accounts(), 'Acme Dev Tools');
    const on = await patch(`campaigns/import/accounts/${off.id}`, {
      status: 'on',
      backfill_from: '2026-10-01',
    });
    expect(on.status).toBe(200);
    expect(await json<Account>(on)).toMatchObject({ id: off.id, status: 'active' });
    expect(byName(await accounts(), 'Acme Dev Tools').status).toBe('active');
    const runs = await json<{ items: Run[] }>(
      await request(`campaigns/import/runs?account=${off.id}`),
    );
    expect(runs.items).toHaveLength(1);
    expect(runs.items[0]).toMatchObject({
      kind: 'backfill',
      status: 'requested',
      window_from: '2026-10-01',
    });
    const back = await patch(`campaigns/import/accounts/${off.id}`, { status: 'off' });
    expect(await json<Account>(back)).toMatchObject({ status: 'off' });
  });

  it('refuses a member with 403 campaigns.not_admin and changes nothing', async () => {
    const off = byName(await accounts(), 'Acme Dev Tools');
    startMockSession(tom);
    const refused = await patch(`campaigns/import/accounts/${off.id}`, { status: 'on' });
    expect(refused.status).toBe(403);
    expect((await json<Problem>(refused)).module_code).toBe('campaigns.not_admin');
    expect(byName(await accounts(), 'Acme Dev Tools').status).toBe('off');
  });

  it('refuses switching on an account in another currency and one that needs attention', async () => {
    const list = await accounts();
    const eur = byName(list, 'Acme Brand EU');
    const blocked = await patch(`campaigns/import/accounts/${eur.id}`, { status: 'on' });
    expect(blocked.status).toBe(422);
    expect((await json<Problem>(blocked)).errors?.[0]?.pointer).toBe('/status');
    const reauth = byName(list, 'Acme B2B Ads');
    expect((await patch(`campaigns/import/accounts/${reauth.id}`, { status: 'on' })).status).toBe(
      422,
    );
  });

  it('answers 404 for an unknown account and 422 for a bad status or date', async () => {
    const off = byName(await accounts(), 'Acme Dev Tools');
    expect((await patch('campaigns/import/accounts/nope', { status: 'on' })).status).toBe(404);
    expect((await patch(`campaigns/import/accounts/${off.id}`, { status: 'paused' })).status).toBe(
      422,
    );
    expect(
      (await patch(`campaigns/import/accounts/${off.id}`, { status: 'on', backfill_from: 'x' }))
        .status,
    ).toBe(422);
  });
});

describe('POST /campaigns/import/accounts/{id}:resync', () => {
  it('answers 202 with the requested run of an active account', async () => {
    const active = byName(await accounts(), 'Acme Growth EU');
    const response = await post(`campaigns/import/accounts/${active.id}:resync`, {
      from: '2026-10-01',
      to: '2026-10-10',
    });
    expect(response.status).toBe(202);
    expect(await json<Run>(response)).toMatchObject({
      account_id: active.id,
      kind: 'resync',
      status: 'requested',
      window_from: '2026-10-01',
      window_to: '2026-10-10',
    });
    const runs = await json<{ items: Run[]; truncated: boolean }>(
      await request(`campaigns/import/runs?account=${active.id}`),
    );
    expect(runs.items[0]?.kind).toBe('resync');
  });

  it('reads the last 90 days when no window is given', async () => {
    const active = byName(await accounts(), 'Acme Growth EU');
    const run = await json<Run>(await post(`campaigns/import/accounts/${active.id}:resync`));
    const days = (Date.parse(run.window_to) - Date.parse(run.window_from)) / 86_400_000 + 1;
    expect(days).toBe(90);
  });

  it('refuses an account that is off, a window that ends before it starts, and a member', async () => {
    const list = await accounts();
    const off = byName(list, 'Acme Dev Tools');
    expect((await post(`campaigns/import/accounts/${off.id}:resync`)).status).toBe(422);
    const active = byName(list, 'Acme Growth EU');
    expect(
      (
        await post(`campaigns/import/accounts/${active.id}:resync`, {
          from: '2026-10-10',
          to: '2026-10-01',
        })
      ).status,
    ).toBe(422);
    startMockSession(tom);
    const member = await post(`campaigns/import/accounts/${active.id}:resync`);
    expect(member.status).toBe(403);
    expect((await json<Problem>(member)).module_code).toBe('campaigns.not_admin');
  });
});

describe('GET /campaigns/import/objects', () => {
  it('lists the queue by default, the biggest spend first', async () => {
    const queue = await objects();
    expect(queue.truncated).toBe(false);
    expect(queue.items.map((o) => o.state).sort()).toEqual([
      'ambiguous',
      'unmapped',
      'unmapped',
      'unmapped',
      'unmapped',
      'unmapped',
      'unmapped',
    ]);
    const spends = queue.items.map((o) => o.spend_30d?.amount_minor ?? 0);
    expect(spends).toEqual([...spends].sort((a, b) => b - a));
    expect(queue.items[0]?.name).toBe('Brand | search');
  });

  it('filters by state', async () => {
    expect((await objects('mapped')).items.map((o) => o.campaign).sort()).toEqual([
      'MC-2',
      'MC-2',
      'MC-6',
    ]);
    expect((await objects('ignored')).items.map((o) => o.ignore_reason)).toEqual([
      'Internal test, no real spend',
    ]);
    expect((await objects('all')).items).toHaveLength(11);
    expect((await objects('ambiguous')).items).toHaveLength(1);
    expect((await objects('unmapped')).items).toHaveLength(6);
    expect((await request('campaigns/import/objects?state=bogus')).status).toBe(422);
  });

  it('carries the parent name, the UTM values and the suggestion', async () => {
    const all = (await objects('all')).items;
    expect(byName(all, 'Retargeting | webinar attendees')).toMatchObject({
      kind: 'adset',
      parent_name: 'Spring launch | prospecting',
    });
    expect(byName(all, 'Competitors | search')).toMatchObject({
      state: 'ambiguous',
      utm_values: ['linkedin-pilot-ads', 'webinar-reports'],
      suggestion: null,
    });
    expect(byName(all, 'Agents night teaser').suggestion).toEqual({
      campaign: 'MC-4',
      reason: 'utm_campaign “mc-4” is the key MC-4 in another case',
    });
    expect(byName(all, 'Pilot program | founders')).toMatchObject({ state: 'mapped', how: 'utm' });
  });
});

describe('PATCH /campaigns/import/objects/{id}', () => {
  const pick = async (name: string) => byName((await objects('all')).items, name);

  it('maps an object to an open campaign and moves it out of the queue', async () => {
    const o = await pick('Agents night teaser');
    const response = await patch(`campaigns/import/objects/${o.id}`, { campaign: 'MC-4' });
    expect(response.status).toBe(200);
    expect(await json<AdObject>(response)).toMatchObject({
      id: o.id,
      state: 'mapped',
      campaign: 'MC-4',
      how: 'manual',
      suggestion: null,
    });
    expect((await objects()).items.map((x) => x.id)).not.toContain(o.id);
    expect((await objects('mapped')).items.map((x) => x.id)).toContain(o.id);
  });

  it('remaps a mapped object and clears a mapping with null', async () => {
    const o = await pick('LinkedIn pilot retargeting');
    const moved = await patch(`campaigns/import/objects/${o.id}`, { campaign: 'mc-3' });
    expect(await json<AdObject>(moved)).toMatchObject({ campaign: 'MC-3', how: 'manual' });
    const cleared = await patch(`campaigns/import/objects/${o.id}`, { campaign: null });
    expect(await json<AdObject>(cleared)).toMatchObject({
      state: 'unmapped',
      campaign: null,
      how: null,
    });
  });

  it('refuses a closed campaign with 409 campaigns.closed and an unknown one with 404', async () => {
    const o = await pick('Brand | search');
    const closed = await patch(`campaigns/import/objects/${o.id}`, { campaign: 'MC-8' });
    expect(closed.status).toBe(409);
    expect((await json<Problem>(closed)).module_code).toBe('campaigns.closed');
    expect((await patch(`campaigns/import/objects/${o.id}`, { campaign: 'MC-99' })).status).toBe(
      404,
    );
    expect((await pick('Brand | search')).state).toBe('unmapped');
  });

  it('refuses a campaign the caller cannot change with 403 and leaves the object alone', async () => {
    const o = await pick('Brand | search');
    startMockSession(tom);
    // Tom is not on MC-1; he owns MC-4.
    const refused = await patch(`campaigns/import/objects/${o.id}`, { campaign: 'MC-1' });
    expect(refused.status).toBe(403);
    expect((await patch(`campaigns/import/objects/${o.id}`, { campaign: 'MC-4' })).status).toBe(
      200,
    );
  });

  it('ignores with a reason, refuses without one, and takes it back', async () => {
    const o = await pick('Dev leads | sponsored content');
    const none = await patch(`campaigns/import/objects/${o.id}`, { ignored: true });
    expect(none.status).toBe(422);
    expect((await json<Problem>(none)).errors?.[0]?.pointer).toBe('/ignore_reason');
    expect(
      (await patch(`campaigns/import/objects/${o.id}`, { ignored: true, ignore_reason: '  ' }))
        .status,
    ).toBe(422);
    expect(
      (
        await patch(`campaigns/import/objects/${o.id}`, {
          ignored: true,
          ignore_reason: 'x'.repeat(501),
        })
      ).status,
    ).toBe(422);
    const ignored = await patch(`campaigns/import/objects/${o.id}`, {
      ignored: true,
      ignore_reason: 'Agency test account',
    });
    expect(await json<AdObject>(ignored)).toMatchObject({
      state: 'ignored',
      ignore_reason: 'Agency test account',
    });
    expect((await objects('ignored')).items).toHaveLength(2);
    const back = await patch(`campaigns/import/objects/${o.id}`, { ignored: false });
    expect(await json<AdObject>(back)).toMatchObject({ state: 'unmapped', ignore_reason: null });
    expect((await objects('ignored')).items).toHaveLength(1);
  });

  it('wants exactly one of campaign or ignored', async () => {
    const o = await pick('Brand | search');
    expect((await patch(`campaigns/import/objects/${o.id}`, {})).status).toBe(422);
    expect(
      (
        await patch(`campaigns/import/objects/${o.id}`, {
          campaign: 'MC-4',
          ignored: true,
          ignore_reason: 'x',
        })
      ).status,
    ).toBe(422);
    expect((await patch('campaigns/import/objects/nope', { campaign: 'MC-4' })).status).toBe(404);
  });
});

describe('GET /campaigns/import/runs and /unattributed and /connectors', () => {
  it('lists the runs, newest first, and filters by account', async () => {
    const all = await json<{ items: Run[]; truncated: boolean }>(
      await request('campaigns/import/runs'),
    );
    expect(all.truncated).toBe(false);
    expect(all.items).toHaveLength(3);
    const reauth = byName(await accounts(), 'Acme B2B Ads');
    const own = await json<{ items: Run[] }>(
      await request(`campaigns/import/runs?account=${reauth.id}`),
    );
    expect(own.items).toHaveLength(1);
    expect(own.items[0]).toMatchObject({ status: 'failed', error_code: 'token_expired' });
  });

  it('lists the unattributed spend per platform and month', async () => {
    const list = await json<{
      items: { platform: string; month: string; amount: { currency: string }; objects: number }[];
    }>(await request('campaigns/import/unattributed'));
    expect(list.items.map((i) => i.platform).sort()).toEqual(['google', 'linkedin', 'meta']);
    expect(new Set(list.items.map((i) => i.month)).size).toBe(1);
    expect(list.items.every((i) => i.amount.currency === 'USD')).toBe(true);
  });

  it('lists the connectors: connected, installed but not connected, and not installed', async () => {
    const list = await json<{
      items: {
        provider: string;
        name: string;
        platform: string;
        installed: boolean;
        connected: boolean;
      }[];
    }>(await request('campaigns/import/connectors'));
    const state = (platform: string) => {
      const c = list.items.find((x) => x.platform === platform);
      return c === undefined ? undefined : [c.installed, c.connected];
    };
    expect(state('meta')).toEqual([true, true]);
    expect(state('google')).toEqual([true, true]);
    expect(state('linkedin')).toEqual([true, true]);
    expect(state('tiktok')).toEqual([true, false]);
    expect(state('reddit')).toEqual([false, false]);
    expect(list.items.find((x) => x.platform === 'meta')?.name).toBe('Meta Ads');
  });

  it('starts from the fixtures again after a reset', async () => {
    const off = byName(await accounts(), 'Acme Dev Tools');
    await patch(`campaigns/import/accounts/${off.id}`, { status: 'on' });
    resetMockCampaigns();
    expect(byName(await accounts(), 'Acme Dev Tools').status).toBe('off');
  });
});

describe('GET /campaigns/{key}/import', () => {
  it('summarises MC-2 with two sources, reach rows and the overlapping hand entries', async () => {
    const summary = await json<Summary>(await request('campaigns/MC-2/import'));
    expect(summary.sources.map((s) => s.platform)).toEqual(['linkedin', 'meta']);
    expect(summary.sources[0]).toMatchObject({
      spend: { amount_minor: 198000, currency: 'USD' },
      impressions: 412300,
      status: 'needs_reauth',
      pending_restatements: 0,
    });
    expect(summary.sources[0]?.stale_since).not.toBeNull();
    expect(summary.sources[1]).toMatchObject({ stale_since: null, status: 'active' });
    expect(summary.reach).toHaveLength(3);
    expect(summary.reach.find((r) => !r.available)).toMatchObject({
      platform: 'meta',
      reason: 'ad_set_override',
      reach: 0,
    });
    // The overlap points at real hand entries of the campaign, so the entry can be removed.
    const rec = mockCampaigns.items.get('MC-2');
    expect(summary.overlaps.length).toBeGreaterThan(0);
    for (const o of summary.overlaps) {
      expect(rec?.spend.map((s) => s.id)).toContain(o.entry_id);
      expect(o).toMatchObject({ platform: 'linkedin', channel: 'LinkedIn' });
    }
  });

  it('summarises MC-6 with Google only and no overlap', async () => {
    const summary = await json<Summary>(await request('campaigns/MC-6/import'));
    expect(summary.sources.map((s) => s.platform)).toEqual(['google']);
    expect(summary.reach).toEqual([]);
    expect(summary.overlaps).toEqual([]);
  });

  it('answers an empty summary for a campaign without imports, 404 for an unknown one', async () => {
    expect(await json<Summary>(await request('campaigns/MC-3/import'))).toEqual({
      sources: [],
      reach: [],
      overlaps: [],
    });
    expect((await request('campaigns/MC-99/import')).status).toBe(404);
  });

  it('refuses an agent', async () => {
    const agent = await request('campaigns/MC-2/import', 'GET', undefined, {
      'x-mock-principal': 'agent',
    });
    expect(agent.status).toBe(403);
    expect((await json<Problem>(agent)).module_code).toBe('campaigns.agent_unsupported');
  });
});
