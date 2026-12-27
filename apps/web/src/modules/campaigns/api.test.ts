import { http, HttpResponse, type JsonBodyType } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { invalidateQueries } from '@/shell/sdk';
import {
  ApiError,
  auxKey,
  entityKey,
  listKey,
  unwrap,
  type FetchResultLike,
} from '@wrapt/api-client/query';
import type { QueryKey } from '@tanstack/react-query';
import * as api from './api';
import type { Campaign, Proposed } from './types';

// The current project the request builders read (`currentProjectSlug`); none by default.
let project: string | undefined;

// Transport is real; factory processing and read epochs are exercised in data/queries.test.tsx.
vi.mock('@/shell/sdk', async (importOriginal) => {
  const sdk = await importOriginal<typeof import('@/shell/sdk')>();
  const options = <T>(
    queryKey: QueryKey,
    fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>,
  ) => ({
    queryKey,
    queryFn: async ({ signal }: { signal: AbortSignal }) => unwrap(await fetch(signal)),
  });
  return {
    ...sdk,
    entityQueryOptions: <T>(args: {
      module: 'campaigns';
      ref: string;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(entityKey(args.module, args.ref), args.fetch),
    listQueryOptions: <T>(args: {
      module: 'campaigns';
      collection: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(listKey(args.module, args.collection, args.params), args.fetch),
    auxQueryOptions: <T>(args: {
      module: 'campaigns';
      name: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(auxKey(args.module, args.name, args.params), args.fetch),
    currentProjectSlug: () => project,
    invalidateQueries: vi.fn(() => Promise.resolve()),
  };
});

interface Seen {
  method: string;
  path: string;
  search: string;
  headers: Headers;
  body: unknown;
}
const seen: Seen[] = [];
let respond: (path: string) => { status?: number; body?: JsonBodyType } = () => ({ body: {} });
const server = setupServer(
  http.all('/api/v1/*', async ({ request }) => {
    const text = await request.text();
    const url = new URL(request.url);
    seen.push({
      method: request.method,
      path: url.pathname,
      search: url.search,
      headers: request.headers,
      body: text === '' ? undefined : (JSON.parse(text) as unknown),
    });
    const { status = 200, body = {} } = respond(url.pathname);
    if (status === 204) return new HttpResponse(null, { status });
    return HttpResponse.json(body, {
      status,
      headers: status >= 400 ? { 'Content-Type': 'application/problem+json' } : {},
    });
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  project = undefined;
  seen.length = 0;
  respond = () => ({ body: {} });
  vi.clearAllMocks();
});
afterAll(() => {
  server.close();
});

const run = async (options: { queryKey: unknown; queryFn: unknown }) =>
  (options.queryFn as (c: { signal: AbortSignal; queryKey: unknown }) => Promise<unknown>)({
    signal: new AbortController().signal,
    queryKey: options.queryKey,
  });
const last = (): Seen => {
  const request = seen.at(-1);
  if (!request) throw new Error('No request was sent');
  return request;
};

describe('Campaigns query keys', () => {
  it('keys the entity by ref under the campaigns scope', () => {
    expect(api.campaignQuery('MC-1').queryKey).toEqual(['campaigns', 'entity', 'MC-1']);
  });

  it('keys the list by collection and parameters', () => {
    expect(api.campaignListQuery().queryKey).toEqual(['campaigns', 'list', 'campaigns', {}]);
    expect(api.campaignListQuery({ q: 'status:live', sort: '-start' }).queryKey).toEqual([
      'campaigns',
      'list',
      'campaigns',
      { q: 'status:live', sort: '-start' },
    ]);
  });

  it('keys each child read by name and campaign key', () => {
    expect(api.templatesQuery().queryKey).toEqual(['campaigns', 'aux', 'templates']);
    for (const [name, query] of [
      ['goals', api.goalsQuery],
      ['links', api.linksQuery],
      ['spend', api.spendQuery],
      ['tasks', api.tasksQuery],
    ] as const) {
      expect(query('MC-2').queryKey).toEqual(['campaigns', 'aux', name, 'MC-2']);
    }
  });

  it('lists the child reads that a write refreshes', () => {
    for (const name of ['goals', 'links', 'spend', 'tasks', 'readouts', 'partners'])
      expect(api.CAMPAIGN_CHILD_AUX).toContain(name);
  });
});

describe('Campaigns reads send the path and query', () => {
  it('reads one campaign', async () => {
    await run(api.campaignQuery('MC-3'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-3' });
  });

  it('lists with the filter text, sort, limit, cursor and total (never a group)', async () => {
    await run(
      api.campaignListQuery({
        q: 'status:live,paused "pilot ads"',
        sort: '-updated_at',
        limit: 25,
        cursor: 'c1',
        include_total: true,
      }),
    );
    expect(last().path).toBe('/api/v1/campaigns');
    expect(Object.fromEntries(new URLSearchParams(last().search))).toEqual({
      q: 'status:live,paused "pilot ads"',
      sort: '-updated_at',
      limit: '25',
      cursor: 'c1',
      include_total: 'true',
    });
    await run(api.campaignListQuery({ q: undefined, sort: '' }));
    expect(last().search).toBe('');
  });

  it('groups through POST /campaigns:query, not a group parameter', async () => {
    const body = {
      filter: { and: [{ field: 'status', op: 'in' as const, value: ['live'] }] },
      sort: [{ field: 'updated_at' as const, dir: 'desc' as const }],
      group_by: { field: 'status' as const, per_group_limit: 200 },
    };
    await run(api.campaignGroupedQuery(body));
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns:query', body });
    expect(last().search).toBe('');
    expect(api.campaignGroupedQuery(body).queryKey.slice(0, 3)).toEqual([
      'campaigns',
      'list',
      'campaigns',
    ]);
  });

  it('reads the templates and the four child lists of a campaign', async () => {
    await run(api.templatesQuery());
    expect(last().path).toBe('/api/v1/campaigns/templates');
    await run(api.goalsQuery('MC-1'));
    expect(last().path).toBe('/api/v1/campaigns/MC-1/goals');
    await run(api.linksQuery('MC-1'));
    expect(last().path).toBe('/api/v1/campaigns/MC-1/links');
    await run(api.spendQuery('MC-1'));
    expect(last().path).toBe('/api/v1/campaigns/MC-1/spend');
    await run(api.tasksQuery('MC-1'));
    expect(last().path).toBe('/api/v1/campaigns/MC-1/tasks');
  });

  it('previews a UTM link through the stateless builder', async () => {
    respond = () => ({ body: { url: 'https://x.example/?utm_source=a', params: {} } });
    const body = { destination_url: 'https://x.example/', slug: 'pilot', source: 'a', medium: 'b' };
    await run(api.utmQuery(body));
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns:utm', body });
  });
});

describe('Campaigns writes', () => {
  const campaign = { key: 'MC-9', version: 4 };

  it('creates a draft with an idempotency key and refreshes the lists', async () => {
    respond = () => ({ status: 201, body: campaign });
    const created = await api.createCampaign({ name: 'Pilot ads', type: 'paid_ads' }, 'k-1');
    expect(created).toMatchObject({ key: 'MC-9' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns',
      body: { name: 'Pilot ads', type: 'paid_ads' },
    });
    expect(last().headers.get('Idempotency-Key')).toBe('k-1');
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it('patches with If-Match as a merge patch', async () => {
    respond = () => ({ body: campaign });
    await api.patchCampaign('MC-9', { name: 'Renamed', end: null }, 4);
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/campaigns/MC-9',
      body: { name: 'Renamed', end: null },
    });
    expect(last().headers.get('If-Match')).toBe('"4"');
    expect(last().headers.get('Content-Type')).toContain('merge-patch');
  });

  it.each([
    ['plan', {}],
    ['launch', {}],
    ['pause', { note: 'Rewriting the copy' }],
    ['resume', {}],
    ['stop', { reason: 'not_performing', note: 'CPL too high', open_tasks: 'cancel' }],
    ['complete', {}],
    ['measure', {}],
    ['reopen', { reason: 'Stopped by mistake' }],
  ] as const)('sends the %s action to its colon path with its body', async (action, body) => {
    respond = () => ({ body: campaign });
    await api.lifecycleAction('MC-9', action, body, 4);
    expect(last()).toMatchObject({
      method: 'POST',
      path: `/api/v1/campaigns/MC-9:${action}`,
      body,
    });
    expect(last().headers.get('If-Match')).toBe('"4"');
    expect(last().headers.get('Idempotency-Key')).toMatch(/\S+/);
  });

  it('recognises a 202 proposal for an agent write', async () => {
    respond = () => ({
      status: 202,
      body: { status: 'proposed', proposal: 'PC-12', review_url: '/inbox/review/PC-12' },
    });
    const result = await api.lifecycleAction('MC-9', 'launch', {});
    expect(api.isProposed(result)).toBe(true);
    expect((result as Proposed).proposal).toBe('PC-12');
    expect(api.isProposed({ key: 'MC-9' } as Campaign)).toBe(false);
  });

  it('sets a goal, creates and archives links, spends and tasks', async () => {
    await api.setGoal('MC-9', {
      metric_key: 'MET-7',
      target: 24,
      due_date: '2026-11-20',
      reason: 'Budget cut',
    });
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns/MC-9/goals' });
    expect(last().body).toMatchObject({ reason: 'Budget cut' });

    respond = () => ({ status: 201, body: { code: 'li-a', warnings: [] } });
    await api.createLink('MC-9', {
      destination_url: 'https://acme.example/pilot',
      utm_source: 'linkedin',
      utm_medium: 'paid',
    });
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns/MC-9/links' });
    expect(last().body).not.toHaveProperty('utm_content');
    await api.archiveLink('MC-9', 'li-a');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-9/links/li-a:archive',
    });

    const amount = { amount_minor: 12500, currency: 'USD' };
    await api.addSpend('MC-9', { date: '2026-10-20', amount, channel: 'LinkedIn' });
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns/MC-9/spend' });
    await api.patchSpend('MC-9', 's-1', { note: 'Corrected' }, 2);
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/campaigns/MC-9/spend/s-1',
      body: { note: 'Corrected' },
    });
    expect(last().headers.get('If-Match')).toBe('"2"');
    respond = () => ({ status: 204 });
    await api.deleteSpend('MC-9', 's-1');
    expect(last()).toMatchObject({ method: 'DELETE', path: '/api/v1/campaigns/MC-9/spend/s-1' });

    respond = () => ({ status: 201, body: { task_key: 'T-901' } });
    const task = await api.addTask('MC-9', { title: 'Write 4 ad variants' });
    expect(task).toEqual({ task_key: 'T-901' });
    expect(last().path).toBe('/api/v1/campaigns/MC-9/tasks');
  });
});

describe('Campaigns partners', () => {
  const partner = { id: 'p-1', version: 3, campaign_key: 'MC-9' };

  it('keys the list by campaign and the detail by campaign and id', () => {
    expect(api.partnersQuery('MC-9').queryKey).toEqual(['campaigns', 'aux', 'partners', 'MC-9']);
    expect(api.partnerQuery('MC-9', 'p-1').queryKey).toEqual([
      'campaigns',
      'aux',
      'partner',
      { campaign: 'MC-9', id: 'p-1' },
    ]);
  });

  it('reads one page of up to 200 partners and one partner with its detail', async () => {
    await run(api.partnersQuery('MC-9'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-9/partners' });
    expect(Object.fromEntries(new URLSearchParams(last().search))).toEqual({ limit: '200' });
    await run(api.partnerQuery('MC-9', 'p-1'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-9/partners/p-1' });
  });

  it('creates a partner with an idempotency key', async () => {
    respond = () => ({ status: 201, body: partner });
    const body = { outlet: 'Stack Notes', new_person: { full_name: 'Omar Haddad' } };
    await api.createPartner('MC-9', body, 'k-2');
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns/MC-9/partners', body });
    expect(last().headers.get('Idempotency-Key')).toBe('k-2');
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it('patches with If-Match as a merge patch', async () => {
    respond = () => ({ body: partner });
    await api.patchPartner('MC-9', 'p-1', { notes: 'Call booked', fee: null }, 3);
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/campaigns/MC-9/partners/p-1',
      body: { notes: 'Call booked', fee: null },
    });
    expect(last().headers.get('If-Match')).toBe('"3"');
    expect(last().headers.get('Content-Type')).toContain('merge-patch');
  });

  it('moves, records access and creates the link on their colon paths', async () => {
    respond = () => ({ body: partner });
    await api.movePartner('MC-9', 'p-1', { stage: 'replied', note: 'She answered' }, 3);
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-9/partners/p-1:move',
      body: { stage: 'replied', note: 'She answered' },
    });
    expect(last().headers.get('If-Match')).toBe('"3"');
    const access = { kind: 'trial' as const, granted_at: '2026-10-05', length_days: 60 };
    await api.recordAccess('MC-9', 'p-1', access, 3);
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-9/partners/p-1:recordAccess',
      body: access,
    });
    respond = () => ({ body: { partner, link: { code: 'cn-rev' }, warnings: [] } });
    await api.createPartnerLink('MC-9', 'p-1', { destination_url: 'https://acme.example/trial' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-9/partners/p-1:createLink',
      body: { destination_url: 'https://acme.example/trial' },
    });
  });

  it('deletes a partner and a feedback quote', async () => {
    respond = () => ({ status: 204 });
    await api.deletePartner('MC-9', 'p-1');
    expect(last()).toMatchObject({
      method: 'DELETE',
      path: '/api/v1/campaigns/MC-9/partners/p-1',
    });
    await api.deleteFeedback('MC-9', 'p-1', 'f-1');
    expect(last()).toMatchObject({
      method: 'DELETE',
      path: '/api/v1/campaigns/MC-9/partners/p-1/feedback/f-1',
    });
  });

  it('adds feedback and routes it to a task or the product space', async () => {
    respond = () => ({ status: 201, body: { id: 'f-1' } });
    await api.addFeedback('MC-9', 'p-1', { quote: 'Too many steps', source: 'Call' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-9/partners/p-1/feedback',
      body: { quote: 'Too many steps', source: 'Call' },
    });
    respond = () => ({ body: { id: 'f-1' } });
    await api.feedbackToTask('MC-9', 'p-1', 'f-1', { title: 'Shorten onboarding' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-9/partners/p-1/feedback/f-1:toTask',
      body: { title: 'Shorten onboarding' },
    });
    await api.feedbackToTask('MC-9', 'p-1', 'f-1');
    expect(last().body).toEqual({});
    await api.feedbackToProduct('MC-9', 'p-1', 'f-1');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-9/partners/p-1/feedback/f-1:sendToProduct',
      body: {},
    });
  });

  it.each([
    [409, 'campaigns.partner_exists'],
    [422, 'campaigns.partner_stage_needs_access'],
    [409, 'campaigns.partner_link_exists'],
    [409, 'campaigns.feedback_space_missing'],
    [403, 'campaigns.agent_unsupported'],
  ])('reads the %s %s module code and still invalidates', async (status, code) => {
    respond = () => ({
      status,
      body: { type: 'x', title: code, status, code: 'conflict', module_code: code },
    });
    const error = await api
      .movePartner('MC-9', 'p-1', { stage: 'access_granted' })
      .catch((e: unknown) => e);
    expect(api.moduleCodeOf(error)).toBe(code);
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });
});

describe('Campaigns error mapping', () => {
  it('throws an ApiError that names the code and the failed guard, and still invalidates', async () => {
    respond = () => ({
      status: 409,
      body: {
        type: 'x',
        title: 'Guard failed',
        status: 409,
        code: 'conflict',
        module_code: 'campaigns.guard_failed',
        guard: 'goal',
      },
    });
    const error = await api.lifecycleAction('MC-4', 'launch', {}).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect((error as ApiError).code).toBe('conflict');
    expect(api.moduleCodeOf(error)).toBe('campaigns.guard_failed');
    expect(api.guardOf(error as ApiError)).toBe('goal');
    expect(api.guardOf(undefined)).toBeUndefined();
    expect(api.moduleCodeOf(undefined)).toBeUndefined();
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it.each([
    [409, 'campaigns.closed'],
    [409, 'campaigns.slug_taken'],
    [409, 'campaigns.slug_locked'],
    [422, 'campaigns.goal_reason_required'],
    [409, 'campaigns.invalid_transition'],
  ])('reads the %s %s module code, the code stays generic', async (status, code) => {
    const generic = status === 422 ? 'validation_failed' : 'conflict';
    respond = () => ({
      status,
      body: { type: 'x', title: code, status, code: generic, module_code: code },
    });
    const error = await api.patchCampaign('MC-1', { name: 'x' }).catch((e: unknown) => e);
    expect((error as ApiError).code).toBe(generic);
    expect(api.moduleCodeOf(error)).toBe(code);
  });
});

describe('invalidateCampaign', () => {
  const matches = async (key: QueryKey): Promise<boolean> => {
    await api.invalidateCampaign('MC-1');
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    return filters.predicate({ queryKey: key });
  };

  it('refreshes the entity, every campaign list and the child reads of that campaign (R2)', async () => {
    expect(await matches(['campaigns', 'entity', 'MC-1'])).toBe(true);
    expect(await matches(['campaigns', 'entity', 'MC-2'])).toBe(false);
    expect(await matches(['campaigns', 'list', 'campaigns', {}])).toBe(true);
    for (const name of ['goals', 'links', 'spend', 'tasks', 'readouts', 'partners']) {
      expect(await matches(['campaigns', 'aux', name, 'MC-1'])).toBe(true);
      expect(await matches(['campaigns', 'aux', name, 'MC-2'])).toBe(false);
    }
  });

  it('refreshes a partner detail of that campaign only', async () => {
    expect(await matches(['campaigns', 'aux', 'partner', { campaign: 'MC-1', id: 'p1' }])).toBe(
      true,
    );
    expect(await matches(['campaigns', 'aux', 'partner', { campaign: 'MC-2', id: 'p1' }])).toBe(
      false,
    );
  });

  it('leaves the templates, the UTM preview and other modules alone', async () => {
    expect(await matches(['campaigns', 'aux', 'templates'])).toBe(false);
    expect(await matches(['campaigns', 'aux', 'utm', { source: 'a' }])).toBe(false);
    expect(await matches(['tasks', 'list', 'tasks', {}])).toBe(false);
    expect(await matches(['tasks', 'entity', 'MC-1'])).toBe(false);
  });

  it('refreshes the comment stream of the campaign only', async () => {
    expect(await matches(['shell', 'list', 'comments', { subject: 'MC-1', after: null }])).toBe(
      true,
    );
    expect(await matches(['shell', 'list', 'comments', { subject: 'MC-2', after: null }])).toBe(
      false,
    );
    expect(await matches(['shell', 'list', 'notifications', { subject: 'MC-1' }])).toBe(false);
  });

  it('refreshes only the lists when a campaign has no key yet', async () => {
    await api.invalidateCampaignLists();
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    expect(filters.predicate({ queryKey: ['campaigns', 'list', 'campaigns', {}] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'entity', 'MC-1'] })).toBe(false);
  });
});

describe('Campaigns measurement reads (CM3b)', () => {
  it('keys the reads by name and campaign; a lead page also by its filters', () => {
    expect(api.measurementQuery('MC-1').queryKey).toEqual([
      'campaigns',
      'aux',
      'measurement',
      'MC-1',
    ]);
    expect(api.funnelQuery('MC-1').queryKey).toEqual(['campaigns', 'aux', 'funnel', 'MC-1']);
    expect(api.headlineQuery('MC-1').queryKey).toEqual(['campaigns', 'aux', 'headline', 'MC-1']);
    expect(api.aliasesQuery('MC-1').queryKey).toEqual(['campaigns', 'aux', 'aliases', 'MC-1']);
    expect(api.readoutsQuery('MC-1').queryKey).toEqual(['campaigns', 'aux', 'readouts', 'MC-1']);
    expect(api.unmappedAnswersQuery().queryKey).toEqual(['campaigns', 'aux', 'unmapped']);
    expect(api.leadsQuery('MC-1').queryKey).toEqual([
      'campaigns',
      'aux',
      'leads',
      { campaign: 'MC-1' },
    ]);
    expect(api.leadsQuery('MC-1', { model: 'influenced', cursor: 'c2' }).queryKey).toEqual([
      'campaigns',
      'aux',
      'leads',
      { campaign: 'MC-1', model: 'influenced', cursor: 'c2' },
    ]);
  });

  it('lists the measurement reads among the child reads a write refreshes', () => {
    for (const name of ['measurement', 'funnel', 'leads', 'aliases', 'headline', 'readouts'])
      expect(api.CAMPAIGN_CHILD_AUX).toContain(name);
  });

  it('reads each path', async () => {
    await run(api.measurementQuery('MC-1'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-1/measurement' });
    await run(api.funnelQuery('MC-1'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-1/funnel' });
    await run(api.headlineQuery('MC-1'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-1:headline' });
    await run(api.aliasesQuery('MC-1'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-1/aliases' });
    await run(api.readoutsQuery('MC-1'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-1/readouts' });
    await run(api.unmappedAnswersQuery());
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/unmapped-answers' });
  });

  it('sends the lead filters and the cursor as the query, dropping the empty ones', async () => {
    await run(
      api.leadsQuery('MC-1', {
        model: 'last_non_direct',
        basis: 'manual',
        include_retracted: true,
        cursor: 'c9',
        limit: 25,
      }),
    );
    expect(last().path).toBe('/api/v1/campaigns/MC-1/leads');
    expect(Object.fromEntries(new URLSearchParams(last().search))).toEqual({
      model: 'last_non_direct',
      basis: 'manual',
      include_retracted: 'true',
      cursor: 'c9',
      limit: '25',
    });
    await run(api.leadsQuery('MC-1', { model: undefined, cursor: '' }));
    expect(last().search).toBe('');
  });
});

describe('Campaigns lead, alias and readout writes (CM3b)', () => {
  it('links a lead by hand and retracts a basis, each with an idempotency key', async () => {
    respond = () => ({ status: 201, body: { person_key: 'P-7' } });
    const body = { person_key: 'P-7', evidence: { text: 'Met at the meetup' } };
    await api.addLead('MC-1', body, 'k-lead');
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns/MC-1/leads', body });
    expect(last().headers.get('Idempotency-Key')).toBe('k-lead');
    respond = () => ({ body: { person_key: 'P-7' } });
    await api.retractLead('MC-1', { person_key: 'P-7', basis: 'manual', reason: 'Wrong person' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-1/leads:retract',
      body: { person_key: 'P-7', basis: 'manual', reason: 'Wrong person' },
    });
    expect(last().headers.get('Idempotency-Key')).toMatch(/\S+/);
  });

  it('adds, removes, maps and dismisses answers', async () => {
    respond = () => ({ status: 201, body: { answer: 'a podcast' } });
    await api.addAlias('MC-1', 'a podcast');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-1/aliases',
      body: { answer: 'a podcast' },
    });
    respond = () => ({ status: 204 });
    await api.removeAlias('MC-1', 'a podcast');
    expect(last()).toMatchObject({
      method: 'DELETE',
      path: '/api/v1/campaigns/MC-1/aliases/a%20podcast',
    });
    respond = () => ({ body: { answer: 'a podcast' } });
    await api.mapUnmappedAnswer({ answer: 'a podcast', campaign: 'MC-1' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/unmapped-answers:map',
      body: { answer: 'a podcast', campaign: 'MC-1' },
    });
    respond = () => ({ status: 204 });
    await api.dismissUnmappedAnswer('spam');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/unmapped-answers:dismiss',
      body: { answer: 'spam' },
    });
  });

  it('refreshes the unmapped queue after a map and after a dismiss, even when they fail', async () => {
    respond = () => ({ body: {} });
    await api.mapUnmappedAnswer({ answer: 'x', campaign: 'MC-1' });
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
    respond = () => ({
      status: 409,
      body: { type: 'x', title: 'c', status: 409, code: 'conflict' },
    });
    await api.dismissUnmappedAnswer('x').catch(() => undefined);
    expect(invalidateQueries).toHaveBeenCalledTimes(2);
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'unmapped'] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'aliases', 'MC-1'] })).toBe(false);
  });

  it('takes a window with optional text and waives one with a reason', async () => {
    respond = () => ({ body: { window: 'launch_30' } });
    await api.takeReadout('MC-1', 'launch_30', { text: { markdown: 'Goal met' } });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-1/readouts/launch_30:take',
      body: { text: { markdown: 'Goal met' } },
    });
    await api.takeReadout('MC-1', 'launch_90');
    expect(last().body).toEqual({});
    await api.waiveReadout('MC-1', 'stop_30', 'Goal met by a wide margin');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-1/readouts/stop_30:waive',
      body: { reason: 'Goal met by a wide margin' },
    });
    expect(last().headers.get('Idempotency-Key')).toMatch(/\S+/);
  });

  it('closes with the verdict, omitting met, and sends If-Match', async () => {
    respond = () => ({ body: { key: 'MC-6', status: 'closed' } });
    const body = {
      verdict: { decision: 'scale' as const, learn: 'Customer-problem posts convert' },
    };
    await api.closeCampaign('MC-6', body, 5);
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns/MC-6:close', body });
    expect(last().body).not.toHaveProperty('verdict.met');
    expect(last().headers.get('If-Match')).toBe('"5"');
  });

  it.each([
    [409, 'campaigns.lead_exists'],
    [422, 'campaigns.evidence_required'],
    [409, 'campaigns.window_not_ready'],
    [403, 'campaigns.agent_unsupported'],
  ])('reads the %s %s module code and still invalidates', async (status, code) => {
    respond = () => ({
      status,
      body: { type: 'x', title: code, status, code: 'conflict', module_code: code },
    });
    const error = await api.takeReadout('MC-1', 'launch_30').catch((e: unknown) => e);
    expect(api.moduleCodeOf(error)).toBe(code);
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });
});

describe('invalidateCampaign and the measurement reads (CM3b)', () => {
  const matches = async (key: QueryKey): Promise<boolean> => {
    await api.invalidateCampaign('MC-1');
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    return filters.predicate({ queryKey: key });
  };

  it('refreshes the measurement reads of that campaign only', async () => {
    for (const name of ['measurement', 'funnel', 'headline', 'aliases']) {
      expect(await matches(['campaigns', 'aux', name, 'MC-1'])).toBe(true);
      expect(await matches(['campaigns', 'aux', name, 'MC-2'])).toBe(false);
    }
  });

  it('refreshes every lead page of that campaign, whatever its filter and cursor', async () => {
    expect(await matches(['campaigns', 'aux', 'leads', { campaign: 'MC-1' }])).toBe(true);
    expect(
      await matches([
        'campaigns',
        'aux',
        'leads',
        { campaign: 'MC-1', model: 'sourced', cursor: 'c' },
      ]),
    ).toBe(true);
    expect(await matches(['campaigns', 'aux', 'leads', { campaign: 'MC-2' }])).toBe(false);
  });

  it('refreshes the shared unmapped-answers queue with any campaign write', async () => {
    expect(await matches(['campaigns', 'aux', 'unmapped'])).toBe(true);
  });

  it('keeps the children-only refresh in step', async () => {
    await api.invalidateCampaignChildren('MC-1');
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'funnel', 'MC-1'] })).toBe(true);
    expect(
      filters.predicate({ queryKey: ['campaigns', 'aux', 'leads', { campaign: 'MC-1' }] }),
    ).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'entity', 'MC-1'] })).toBe(false);
  });
});

describe('Campaigns V1 reads (CM7a)', () => {
  it('keys the currency, calendar, portfolio and experiment reads', () => {
    expect(api.currencyQuery().queryKey).toEqual(['campaigns', 'aux', 'currency']);
    expect(api.calendarQuery({ from: '2026-10-01', to: '2026-12-31' }).queryKey).toEqual([
      'campaigns',
      'aux',
      'calendar',
      { from: '2026-10-01', to: '2026-12-31' },
    ]);
    expect(api.portfolioQuery().queryKey).toEqual(['campaigns', 'aux', 'portfolio', {}]);
    expect(api.experimentQuery('MC-6').queryKey).toEqual([
      'campaigns',
      'aux',
      'experiment',
      'MC-6',
    ]);
  });

  it('reads the currency', async () => {
    await run(api.currencyQuery());
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/currency' });
    expect(last().search).toBe('');
  });

  it('previews a target currency with the currency query, under its own key', async () => {
    await run(api.currencyPreviewQuery('EUR'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/currency' });
    expect(new URLSearchParams(last().search).get('currency')).toBe('EUR');
    expect(api.currencyPreviewQuery('EUR').queryKey).not.toEqual(api.currencyQuery().queryKey);
    expect(api.currencyPreviewQuery('EUR').queryKey).not.toEqual(
      api.currencyPreviewQuery('GBP').queryKey,
    );
  });

  it('sends the range and each filter as a repeated parameter, and leaves empty ones out', async () => {
    await run(
      api.calendarQuery({
        from: '2026-10-01',
        to: '2026-12-31',
        type: ['webinar', 'event'],
        status: [],
        owner: ['u-sofia'],
      }),
    );
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/calendar' });
    const params = new URLSearchParams(last().search);
    expect(params.get('from')).toBe('2026-10-01');
    expect(params.get('to')).toBe('2026-12-31');
    expect(params.getAll('type')).toEqual(['webinar', 'event']);
    expect(params.has('status')).toBe(false);
    expect(params.getAll('owner')).toEqual(['u-sofia']);
  });

  it('reads the portfolio with an optional range and the same filters', async () => {
    await run(api.portfolioQuery({ from: '2026-10-01', status: ['live'] }));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/portfolio' });
    const params = new URLSearchParams(last().search);
    expect(params.get('from')).toBe('2026-10-01');
    expect(params.has('to')).toBe(false);
    expect(params.getAll('status')).toEqual(['live']);
    await run(api.portfolioQuery());
    expect(last().search).toBe('');
  });

  it('puts the filters in the query key, so a new filter is a new read', () => {
    const a = api.portfolioQuery({ type: ['webinar'] }).queryKey;
    const b = api.portfolioQuery({ type: ['event'] }).queryKey;
    expect(a).not.toEqual(b);
  });

  it('reads the experiment of a campaign', async () => {
    await run(api.experimentQuery('MC-6'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/MC-6/experiment' });
  });
});

describe('Campaigns V1 writes (CM7a)', () => {
  it('imports attendees as a JSON body, a dry run first', async () => {
    const body = {
      csv: 'email\nada@acme.example',
      source_label: 'Webinar',
      url: null,
      dry_run: true,
    };
    await api.importAttendees('MC-4', body, 'k-1');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-4/attendees:import',
      body,
    });
    expect(last().headers.get('Content-Type')).toContain('application/json');
    expect(last().headers.get('Idempotency-Key')).toBe('k-1');
  });

  it('sets the experiment with the setExperiment action and the campaign version in If-Match', async () => {
    await api.setExperiment('MC-6', { ab_key: 'AB-13', holdout: null }, 7);
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-6:setExperiment',
      body: { ab_key: 'AB-13', holdout: null },
    });
    expect(last().headers.get('If-Match')).toBe('"7"');
  });

  it('unlinks with both fields null on the same action', async () => {
    await api.setExperiment('MC-6', { ab_key: null, holdout: null }, 8);
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/MC-6:setExperiment',
      body: { ab_key: null, holdout: null },
    });
  });

  it('creates, edits (If-Match) and deletes a template', async () => {
    const input = {
      type: 'webinar' as const,
      label: 'Customer webinar',
      channels: ['Zoom'],
      funnel_emphasis: 'leads' as const,
      goal_suggestion: null,
      milestone_tasks: ['Slides'],
      sections: ['leads'],
    };
    await api.createTemplate(input);
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/templates',
      body: input,
    });
    await api.patchTemplate('tpl-1', { label: 'Renamed' }, 3);
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/campaigns/templates/tpl-1',
      body: { label: 'Renamed' },
    });
    expect(last().headers.get('If-Match')).toBe('"3"');
    respond = () => ({ status: 204 });
    await api.deleteTemplate('tpl-1');
    expect(last()).toMatchObject({ method: 'DELETE', path: '/api/v1/campaigns/templates/tpl-1' });
  });

  it('refreshes the template list after a template write, even when it fails', async () => {
    respond = () => ({ status: 409, body: { type: 'x', title: 'Conflict', status: 409 } });
    await expect(api.deleteTemplate('tpl-1')).rejects.toBeInstanceOf(ApiError);
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'templates'] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'currency'] })).toBe(false);
  });

  it('changes the company currency with the currency:change action', async () => {
    respond = () => ({ body: { currency: 'EUR', other_currency_rows: null } });
    const result = await api.changeCompanyCurrency('EUR', 'k-9');
    expect(result).toMatchObject({ currency: 'EUR' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/currency:change',
      body: { currency: 'EUR' },
    });
    expect(last().headers.get('Idempotency-Key')).toBe('k-9');
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'currency'] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'entity', 'MC-1'] })).toBe(true);
    expect(filters.predicate({ queryKey: ['tasks', 'entity', 'T-1'] })).toBe(false);
  });

  it('a campaign write also refreshes the calendar and the portfolio', async () => {
    await api.invalidateCampaign('MC-1');
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'calendar', {}] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'portfolio', {}] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'experiment', 'MC-1'] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'experiment', 'MC-2'] })).toBe(false);
  });
});

describe('Campaigns requests of the current project (ADR-0112, M8)', () => {
  const params = () => Object.fromEntries(new URLSearchParams(last().search));

  it('sends no project while there is none', async () => {
    await run(api.campaignListQuery({ q: 'status:live' }));
    expect(params()).toEqual({ q: 'status:live' });
    await run(api.currencyQuery());
    expect(last().search).toBe('');
  });

  it('sends project on the lists, templates, calendar, portfolio, unmapped answers and currency', async () => {
    project = 'halcyon';
    await run(api.campaignListQuery({ q: 'status:live' }));
    expect(last().path).toBe('/api/v1/campaigns');
    expect(params()).toEqual({ q: 'status:live', project: 'halcyon' });
    await run(api.templatesQuery());
    expect(last().path).toBe('/api/v1/campaigns/templates');
    expect(params()).toEqual({ project: 'halcyon' });
    await run(api.calendarQuery({ from: '2026-10-01', to: '2026-12-31' }));
    expect(params()).toEqual({ from: '2026-10-01', to: '2026-12-31', project: 'halcyon' });
    await run(api.portfolioQuery());
    expect(params()).toEqual({ project: 'halcyon' });
    await run(api.unmappedAnswersQuery());
    expect(last().path).toBe('/api/v1/campaigns/unmapped-answers');
    expect(params()).toEqual({ project: 'halcyon' });
    await run(api.currencyQuery());
    expect(last().path).toBe('/api/v1/campaigns/currency');
    expect(params()).toEqual({ project: 'halcyon' });
    await run(api.currencyPreviewQuery('EUR'));
    expect(params()).toEqual({ currency: 'EUR', project: 'halcyon' });
  });

  it('sends project on the structured query, the currency change and a created campaign', async () => {
    project = 'halcyon';
    await run(api.campaignGroupedQuery({ group_by: 'status' } as never));
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/campaigns:query' });
    expect(params()).toEqual({ project: 'halcyon' });
    await api.changeCompanyCurrency('EUR');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/currency:change',
      search: '?project=halcyon',
      body: { currency: 'EUR' },
    });
    await api.createCampaign({ name: 'Autumn webinar' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns',
      body: { name: 'Autumn webinar', project: 'halcyon' },
    });
  });

  it('reads the project once, when the query is built (M5)', async () => {
    project = 'halcyon';
    const templates = api.templatesQuery();
    const currency = api.currencyQuery();
    const unmapped = api.unmappedAnswersQuery();
    project = 'meridian';
    await run(templates);
    expect(params()).toEqual({ project: 'halcyon' });
    await run(currency);
    expect(params()).toEqual({ project: 'halcyon' });
    await run(unmapped);
    expect(params()).toEqual({ project: 'halcyon' });
  });

  it('keys the queries by project, so another project never shows cached data', () => {
    const none = api.templatesQuery().queryKey;
    expect(none).toEqual(['campaigns', 'aux', 'templates']);
    project = 'halcyon';
    const halcyon = api.templatesQuery().queryKey;
    expect(halcyon).not.toEqual(none);
    expect(api.currencyQuery().queryKey).not.toEqual(['campaigns', 'aux', 'currency']);
    expect(api.campaignListQuery().queryKey).toEqual([
      'campaigns',
      'list',
      'campaigns',
      { project: 'halcyon' },
    ]);
    project = 'orchard';
    expect(api.templatesQuery().queryKey).not.toEqual(halcyon);
  });
});

describe('Ad import reads and writes (CM6d)', () => {
  const searchOf = (): Record<string, string> =>
    Object.fromEntries(new URLSearchParams(last().search));
  const reads = async (key: QueryKey, spendToo = false): Promise<boolean> => {
    await api.invalidateImport(spendToo);
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    return filters.predicate({ queryKey: key });
  };

  it('keys the reads with the SDK aux form the realtime bridge recognises', () => {
    expect(api.importAccountsQuery().queryKey).toEqual(['campaigns', 'aux', 'import-accounts']);
    expect(api.importUnattributedQuery().queryKey).toEqual([
      'campaigns',
      'aux',
      'import-unattributed',
    ]);
    expect(api.importConnectorsQuery().queryKey).toEqual(['campaigns', 'aux', 'import-connectors']);
    expect(api.importObjectsQuery().queryKey).toEqual([
      'campaigns',
      'aux',
      'import-objects',
      { state: 'queue' },
    ]);
    expect(api.importObjectsQuery({ state: 'all' }).queryKey).toEqual([
      'campaigns',
      'aux',
      'import-objects',
      { state: 'all' },
    ]);
    expect(api.campaignImportQuery('MC-2').queryKey).toEqual([
      'campaigns',
      'aux',
      'import',
      'MC-2',
    ]);
  });

  it('reads the paths, sending the project when there is one', async () => {
    await run(api.importAccountsQuery());
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/campaigns/import/accounts' });
    expect(last().search).toBe('');
    project = 'halcyon';
    await run(api.importAccountsQuery());
    expect(searchOf()).toEqual({ project: 'halcyon' });
    await run(api.importObjectsQuery({ state: 'mapped' }));
    expect(last().path).toBe('/api/v1/campaigns/import/objects');
    expect(searchOf()).toEqual({ state: 'mapped', project: 'halcyon' });
    await run(api.importUnattributedQuery());
    expect(last().path).toBe('/api/v1/campaigns/import/unattributed');
    expect(searchOf()).toEqual({ project: 'halcyon' });
    await run(api.importConnectorsQuery());
    expect(last().path).toBe('/api/v1/campaigns/import/connectors');
    expect(last().search).toBe('');
    await run(api.campaignImportQuery('MC-2'));
    expect(last().path).toBe('/api/v1/campaigns/MC-2/import');
    expect(last().search).toBe('');
  });

  it('keys the project-scoped reads by project', () => {
    const none = api.importAccountsQuery().queryKey;
    project = 'halcyon';
    expect(api.importAccountsQuery().queryKey).not.toEqual(none);
    expect(api.importObjectsQuery().queryKey).toEqual([
      'campaigns',
      'aux',
      'import-objects',
      { state: 'queue', project: 'halcyon' },
    ]);
    expect(api.importConnectorsQuery().queryKey).toEqual(['campaigns', 'aux', 'import-connectors']);
  });

  it('sends the three writes and refreshes the import reads even when they fail', async () => {
    respond = () => ({ body: { id: 'acc-1' } });
    await api.patchImportAccount('acc-1', { status: 'on', backfill_from: '2026-09-01' });
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/campaigns/import/accounts/acc-1',
      body: { status: 'on', backfill_from: '2026-09-01' },
    });
    expect(last().headers.get('Idempotency-Key')).toBeTruthy();
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
    await api.resyncImportAccount('acc-1', { from: '2026-10-01' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/campaigns/import/accounts/acc-1:resync',
      body: { from: '2026-10-01' },
    });
    await api.patchImportObject('obj-1', { campaign: 'MC-2' });
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/campaigns/import/objects/obj-1',
      body: { campaign: 'MC-2' },
    });
    expect(invalidateQueries).toHaveBeenCalledTimes(3);
    respond = () => ({
      status: 409,
      body: {
        type: 'x',
        title: 'closed',
        status: 409,
        code: 'conflict',
        module_code: 'campaigns.closed',
      },
    });
    const error = await api
      .patchImportObject('obj-1', { campaign: 'MC-8' })
      .catch((e: unknown) => e);
    expect(api.moduleCodeOf(error)).toBe('campaigns.closed');
    expect(invalidateQueries).toHaveBeenCalledTimes(4);
  });

  it('refreshes the import reads, and the spend of every campaign after a mapping', async () => {
    for (const name of [
      'import-accounts',
      'import-objects',
      'import-unattributed',
      'import-connectors',
    ])
      expect(await reads(['campaigns', 'aux', name])).toBe(true);
    expect(await reads(['campaigns', 'aux', 'import', 'MC-2'])).toBe(true);
    expect(await reads(['campaigns', 'aux', 'spend', 'MC-2'])).toBe(false);
    expect(await reads(['campaigns', 'list', 'campaigns', {}])).toBe(false);
    expect(await reads(['campaigns', 'aux', 'spend', 'MC-2'], true)).toBe(true);
    expect(await reads(['campaigns', 'aux', 'funnel', 'MC-6'], true)).toBe(true);
    expect(await reads(['campaigns', 'aux', 'portfolio', {}], true)).toBe(true);
    expect(await reads(['campaigns', 'list', 'campaigns', {}], true)).toBe(true);
    expect(await reads(['campaigns', 'aux', 'templates'], true)).toBe(false);
    expect(await reads(['tasks', 'aux', 'import-accounts'], true)).toBe(false);
  });

  it('refreshes the summary of a campaign with its other child reads', async () => {
    await api.invalidateCampaignChildren('MC-2');
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'import', 'MC-2'] })).toBe(true);
    expect(filters.predicate({ queryKey: ['campaigns', 'aux', 'import', 'MC-3'] })).toBe(false);
  });
});
