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
import { dealsWatchQuery } from './hooks/useCrmLive';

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
      module: 'crm';
      ref: string;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(entityKey(args.module, args.ref), args.fetch),
    listQueryOptions: <T>(args: {
      module: 'crm';
      collection: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(listKey(args.module, args.collection, args.params), args.fetch),
    auxQueryOptions: <T>(args: {
      module: 'crm';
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
    return HttpResponse.json(body, {
      status,
      headers: status === 409 ? { 'Content-Type': 'application/problem+json' } : {},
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

describe('CRM query keys (S1)', () => {
  it('keys entities by ref under the crm scope', () => {
    expect(api.companyQuery('C-1').queryKey).toEqual(['crm', 'entity', 'C-1']);
    expect(api.dealQuery('D-1').queryKey).toEqual(['crm', 'entity', 'D-1']);
    expect(api.personQuery('P-1').queryKey).toEqual(['crm', 'entity', 'P-1']);
  });

  it('keys the lists by collection and parameters', () => {
    expect(api.companyListQuery().queryKey).toEqual(['crm', 'list', 'companies', {}]);
    expect(api.companyListQuery({ view: 'all', q: 'owner:@me' }).queryKey).toEqual([
      'crm',
      'list',
      'companies',
      { view: 'all', q: 'owner:@me' },
    ]);
    expect(api.personListQuery({ q: 'ana' }).queryKey).toEqual([
      'crm',
      'list',
      'people',
      { q: 'ana' },
    ]);
  });

  it('keys the auxiliary reads by name and parameters', () => {
    expect(api.boardQuery({}, 'sales').queryKey).toEqual([
      'crm',
      'aux',
      'board',
      { slug: 'sales' },
    ]);
    expect(api.boardQuery({ q: 'owner:@me' }).queryKey).toEqual([
      'crm',
      'aux',
      'board',
      { q: 'owner:@me' },
    ]);
    expect(api.boardColumnQuery('demo', { cursor: 'c1' }, 'sales').queryKey).toEqual([
      'crm',
      'aux',
      'board-column',
      { slug: 'sales', stage: 'demo', cursor: 'c1' },
    ]);
    expect(api.timelineQuery('C-1', { kinds: ['crm', 'task'] }).queryKey).toEqual([
      'crm',
      'aux',
      'timeline',
      { company: 'C-1', kinds: ['crm', 'task'] },
    ]);
    expect(api.fieldsQuery().queryKey).toEqual(['crm', 'aux', 'fields', 'all']);
    expect(api.fieldsQuery('deal').queryKey).toEqual(['crm', 'aux', 'fields', 'deal']);
    expect(api.suggestionsQuery().queryKey).toEqual(['crm', 'aux', 'suggestions']);
    expect(api.resolveQuery('kestrel.example').queryKey).toEqual([
      'crm',
      'aux',
      'resolve',
      'kestrel.example',
    ]);
  });

  it('puts every auxiliary read the live hook refreshes in CRM_AUX', () => {
    for (const name of [
      'board',
      'board-column',
      'timeline',
      'suggestions',
      'pipeline',
      'signals',
      'signal-count',
      'revenue',
      'accounts',
    ])
      expect(api.CRM_AUX).toContain(name);
  });

  it('watches the deals and companies collections', () => {
    expect(dealsWatchQuery().queryKey).toEqual(['crm', 'list', 'deals', { watch: true }]);
  });
});

describe('CRM reads send the path and query', () => {
  it('reads the company, deal and person', async () => {
    await run(api.companyQuery('C-1'));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/companies/C-1' });
    await run(api.dealQuery('D-2'));
    expect(last().path).toBe('/api/v1/deals/D-2');
    await run(api.personQuery('P-3'));
    expect(last().path).toBe('/api/v1/people/P-3');
  });

  it('lists with the view, text, sort, limit and total', async () => {
    await run(
      api.companyListQuery({
        view: 'hidden',
        q: 'stage:demo',
        sort: '-name',
        limit: 5,
        include_total: true,
      }),
    );
    const params = new URLSearchParams(last().search);
    expect(Object.fromEntries(params)).toEqual({
      view: 'hidden',
      q: 'stage:demo',
      sort: '-name',
      limit: '5',
      include_total: 'true',
    });
    await run(api.personListQuery({ q: undefined }));
    expect(last().search).toBe('');
  });

  it('reads the board and a column continuation', async () => {
    await run(api.boardQuery({ q: 'owner:@me', limit_per_stage: 20 }, 'sales'));
    expect(last().path).toBe('/api/v1/crm/pipelines/sales/board');
    expect(Object.fromEntries(new URLSearchParams(last().search))).toEqual({
      q: 'owner:@me',
      limit_per_stage: '20',
    });
    await run(api.boardColumnQuery('inbound', { cursor: 'abc', q: 'x', limit: 10 }, 'sales'));
    expect(last().path).toBe('/api/v1/crm/pipelines/sales/board/stages/inbound');
    expect(Object.fromEntries(new URLSearchParams(last().search))).toEqual({
      cursor: 'abc',
      q: 'x',
      limit: '10',
    });
  });

  it('reads the timeline with the kinds joined', async () => {
    await run(api.timelineQuery('C-4', { kinds: ['crm', 'meeting'], cursor: 'k', limit: 25 }));
    expect(last().path).toBe('/api/v1/companies/C-4/timeline');
    expect(Object.fromEntries(new URLSearchParams(last().search))).toEqual({
      kinds: 'crm,meeting',
      cursor: 'k',
      limit: '25',
    });
    await run(api.timelineQuery('C-4'));
    expect(last().search).toBe('');
  });

  it('reads fields, suggestions and the domain resolution', async () => {
    await run(api.fieldsQuery('company'));
    expect(last()).toMatchObject({ path: '/api/v1/crm/fields', search: '?entity=company' });
    await run(api.suggestionsQuery());
    expect(last().path).toBe('/api/v1/crm/suggestions');
    await run(api.resolveQuery('kestrel-robotics.example'));
    expect(last()).toMatchObject({
      path: '/api/v1/crm/resolve',
      search: '?domain=kestrel-robotics.example',
    });
  });
});

describe('CRM writes', () => {
  it('moves a deal with anchors and If-Match, then invalidates', async () => {
    respond = () => ({ body: { key: 'D-5', version: 3 } });
    const deal = await api.moveDeal('D-5', { stage: 'demo', after: 'D-6' }, 2, 'k-1');
    expect(deal).toMatchObject({ key: 'D-5' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/deals/D-5:move',
      body: { stage: 'demo', after: 'D-6' },
    });
    expect(last().headers.get('If-Match')).toBe('"2"');
    expect(last().headers.get('Idempotency-Key')).toBe('k-1');
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it('closes and reopens', async () => {
    await api.closeDeal('D-5', { outcome: 'lost', reason: 'No budget' }, 4);
    expect(last()).toMatchObject({
      path: '/api/v1/deals/D-5:close',
      body: { outcome: 'lost', reason: 'No budget' },
    });
    expect(last().headers.get('If-Match')).toBe('"4"');
    await api.reopenDeal('D-5', { stage: 'contacted' });
    expect(last()).toMatchObject({
      path: '/api/v1/deals/D-5:reopen',
      body: { stage: 'contacted' },
    });
    expect(last().headers.get('If-Match')).toBeNull();
    expect(last().headers.get('Idempotency-Key')).toMatch(/\S+/);
  });

  it('names the other open deal on a reopen 409 and still invalidates', async () => {
    respond = () => ({
      status: 409,
      body: { code: 'conflict', status: 409, title: 'Conflict', type: 'x', existing: 'D-13' },
    });
    const error = await api.reopenDeal('D-12', { stage: 'demo' }).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect(api.existingOf(error as ApiError)).toBe('D-13');
    expect(api.existingOf(undefined)).toBeUndefined();
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it('patches deals, companies and contacts, creates a company, renames a stage', async () => {
    await api.patchDeal('D-1', { stage: 'demo' }, 1);
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/deals/D-1',
      body: { stage: 'demo' },
    });
    await api.patchCompany('C-1', { owner_id: null }, 3);
    expect(last()).toMatchObject({ path: '/api/v1/companies/C-1', body: { owner_id: null } });
    expect(last().headers.get('If-Match')).toBe('"3"');
    await api.patchContact('C-1', 'P-1', { title: 'CTO' });
    expect(last()).toMatchObject({
      path: '/api/v1/companies/C-1/contacts/P-1',
      body: { title: 'CTO' },
    });
    await api.createCompany({
      name: 'Alder',
      website: 'alder.example',
      deal: { stage: 'inbound' },
    });
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/companies' });
    await api.renameStage('demo', 'Product demo', 'sales');
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/crm/pipelines/sales/stages/demo',
      body: { name: 'Product demo' },
    });
    await api.addContact('C-1', { person: 'P-2', title: 'CPO' });
    expect(last().path).toBe('/api/v1/companies/C-1/contacts');
  });

  it('sets and completes the next action', async () => {
    await api.setNextAction('D-1', { kind: 'follow_up', due: '2026-10-28', request_id: 'r-1' });
    expect(last()).toMatchObject({
      path: '/api/v1/deals/D-1:setNextAction',
      body: { kind: 'follow_up', due: '2026-10-28', request_id: 'r-1' },
    });
    await api.completeNextAction('T-301', 'D-1');
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/tasks/T-301',
      body: { status: 'done' },
    });
  });

  it('adds and ignores a suggestion', async () => {
    await api.addSuggestion('cobaltworks.example', { create_deal: true });
    expect(last()).toMatchObject({
      path: '/api/v1/crm/suggestions/cobaltworks.example:add',
      body: { create_deal: true },
    });
    await api.ignoreSuggestion('lumen-labs.example');
    expect(last().path).toBe('/api/v1/crm/suggestions/lumen-labs.example:ignore');
  });
});

describe('invalidateCrm', () => {
  const matches = async (refs: string[], key: QueryKey): Promise<boolean> => {
    await api.invalidateCrm(refs);
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    return filters.predicate({ queryKey: key });
  };

  it('refreshes the named entities, every list and the auxiliary reads of the CRM', async () => {
    expect(await matches(['C-1'], ['crm', 'entity', 'C-1'])).toBe(true);
    expect(await matches(['C-1'], ['crm', 'entity', 'C-2'])).toBe(false);
    expect(await matches([], ['crm', 'list', 'companies', {}])).toBe(true);
    expect(await matches([], ['crm', 'aux', 'board', { slug: 'sales' }])).toBe(true);
    expect(await matches([], ['crm', 'aux', 'resolve', 'a.example'])).toBe(false);
    expect(await matches([], ['tasks', 'list', 'tasks', {}])).toBe(false);
  });

  it('leaves the realtime watch lists alone, so the live hook cannot loop', async () => {
    expect(await matches([], ['crm', 'list', 'deals', { watch: true }])).toBe(false);
  });
});

describe('invalidateCrmLive', () => {
  const matches = async (changed: readonly ('deals' | 'companies')[], key: QueryKey) => {
    await api.invalidateCrmLive(changed);
    const filters = vi.mocked(invalidateQueries).mock.calls.at(-1)?.[0] as {
      predicate: (q: { queryKey: QueryKey }) => boolean;
    };
    return filters.predicate({ queryKey: key });
  };

  it('refreshes the auxiliary reads and the lists the frame did not reach', async () => {
    expect(await matches(['deals'], ['crm', 'aux', 'board', { slug: 'sales' }])).toBe(true);
    expect(await matches(['deals'], ['crm', 'aux', 'company-rows', {}])).toBe(true);
    expect(await matches(['deals'], ['crm', 'list', 'people', {}])).toBe(true);
    expect(await matches(['deals'], api.companyListQuery({ view: 'relevant' }).queryKey)).toBe(
      true,
    );
    expect(await matches(['companies'], ['crm', 'list', 'deals', {}])).toBe(true);
  });

  it('leaves the lists of the changed collection, the watch lists and entities alone', async () => {
    expect(await matches(['deals'], ['crm', 'list', 'deals', {}])).toBe(false);
    expect(await matches(['companies'], ['crm', 'list', 'companies', {}])).toBe(false);
    expect(await matches(['deals', 'companies'], ['crm', 'list', 'companies', {}])).toBe(false);
    expect(await matches([], ['crm', 'list', 'deals', { watch: true }])).toBe(false);
    expect(await matches(['deals'], ['crm', 'entity', 'D-1'])).toBe(false);
    expect(await matches(['deals'], ['crm', 'aux', 'resolve', 'a.example'])).toBe(false);
    expect(await matches(['deals'], ['tasks', 'list', 'people', {}])).toBe(false);
  });
});

describe('CRM signals, revenue and accounts (CC5b P1)', () => {
  it('keys the reads by name and parameters', () => {
    expect(api.signalsQuery().queryKey).toEqual(['crm', 'aux', 'signals', {}]);
    expect(api.signalsQuery({ state: 'all', source: 'web' }).queryKey).toEqual([
      'crm',
      'aux',
      'signals',
      { state: 'all', source: 'web' },
    ]);
    expect(api.signalCountQuery().queryKey).toEqual(['crm', 'aux', 'signal-count', 'new']);
    expect(api.companyRevenueQuery('C-11').queryKey).toEqual(['crm', 'aux', 'revenue', 'C-11']);
    expect(api.companyAccountsQuery('C-8').queryKey).toEqual(['crm', 'aux', 'accounts', 'C-8']);
  });

  it('reads the signals with the filters, the count and the company panels', async () => {
    await run(api.signalsQuery({ state: 'all', company: 'C-1', source: 'ab', limit: 20 }));
    expect(last()).toMatchObject({ method: 'GET', path: '/api/v1/crm/signals' });
    expect(new URLSearchParams(last().search).get('state')).toBe('all');
    expect(new URLSearchParams(last().search).get('company')).toBe('C-1');
    expect(new URLSearchParams(last().search).get('source')).toBe('ab');
    expect(new URLSearchParams(last().search).get('limit')).toBe('20');
    await run(api.signalCountQuery());
    expect(last().path).toBe('/api/v1/crm/signals:count');
    expect(new URLSearchParams(last().search).get('state')).toBe('new');
    await run(api.companyRevenueQuery('C-11'));
    expect(last().path).toBe('/api/v1/companies/C-11/revenue');
    await run(api.companyAccountsQuery('C-8'));
    expect(last().path).toBe('/api/v1/companies/C-8/accounts');
  });

  it('acknowledges a signal and invalidates the CRM reads', async () => {
    respond = () => ({ body: { id: 's-1' } });
    await api.acknowledgeSignal('s-1', 'C-1', 'k-9');
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/crm/signals/s-1:acknowledge' });
    expect(last().headers.get('Idempotency-Key')).toBe('k-9');
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it('follows up: the signal on success, the typed no_open_deal outcome on a 409', async () => {
    respond = () => ({ body: { id: 's-1' } });
    const done = await api.followUpSignal('s-1', 'C-1', {
      kind: 'follow_up',
      due: '2026-11-03',
      request_id: 'r-1',
    });
    expect(done).toEqual({ ok: true, signal: { id: 's-1' } });
    expect(last()).toMatchObject({
      path: '/api/v1/crm/signals/s-1:followUp',
      body: { kind: 'follow_up', due: '2026-11-03', request_id: 'r-1' },
    });
    respond = () => ({
      status: 409,
      body: { code: 'conflict', status: 409, title: 'Conflict', reason: 'no_open_deal' },
    });
    const refused = await api.followUpSignal('s-1', 'C-1', {
      kind: 'follow_up',
      due: '2026-11-03',
      request_id: 'r-2',
    });
    expect(refused).toEqual({ ok: false, reason: 'no_open_deal' });
    // Another 409 is not that outcome: it throws.
    respond = () => ({ status: 409, body: { code: 'conflict', status: 409, title: 'Conflict' } });
    await expect(
      api.followUpSignal('s-1', 'C-1', { kind: 'meeting', due: '2026-11-03', request_id: 'r-3' }),
    ).rejects.toBeInstanceOf(ApiError);
    expect(invalidateQueries).toHaveBeenCalledTimes(3);
  });

  it('links and unlinks an account', async () => {
    await api.linkAccount('C-8', 'workspace:northwind');
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/companies/C-8/accounts',
      body: { account_ref: 'workspace:northwind' },
    });
    await api.unlinkAccount('C-8', 'workspace:northwind');
    expect(last()).toMatchObject({ method: 'DELETE' });
    expect(decodeURIComponent(last().path)).toBe(
      '/api/v1/companies/C-8/accounts/workspace:northwind',
    );
    expect(invalidateQueries).toHaveBeenCalledTimes(2);
  });
});

describe('CRM requests of the current project (ADR-0112, M8)', () => {
  const params = () => Object.fromEntries(new URLSearchParams(last().search));

  it('sends no project while there is none', async () => {
    await run(api.companyListQuery({ q: 'x' }));
    expect(params()).toEqual({ q: 'x' });
    await run(api.fieldsQuery());
    expect(last().search).toBe('');
  });

  it('sends project on the lists, the aux reads and the signals', async () => {
    project = 'halcyon';
    await run(api.companyListQuery({ q: 'x' }));
    expect(params()).toEqual({ q: 'x', project: 'halcyon' });
    await run(api.personListQuery());
    expect(last().path).toBe('/api/v1/people');
    expect(params()).toEqual({ project: 'halcyon' });
    await run(api.companyRowsQuery());
    expect(params()).toEqual({ project: 'halcyon' });
    await run(api.fieldsQuery('deal'));
    expect(params()).toEqual({ entity: 'deal', project: 'halcyon' });
    await run(api.resolveQuery('alder.example'));
    expect(params()).toEqual({ domain: 'alder.example', project: 'halcyon' });
    await run(api.signalsQuery({ state: 'all' }));
    expect(params()).toEqual({ state: 'all', project: 'halcyon' });
    await run(api.signalCountQuery());
    expect(last().path).toBe('/api/v1/crm/signals:count');
    expect(params()).toEqual({ state: 'new', project: 'halcyon' });
    await run(api.boardQuery({ q: 'a' }, 'sales'));
    expect(params()).toEqual({ q: 'a', project: 'halcyon' });
    await run(api.pipelineQuery('sales'));
    expect(last().path).toBe('/api/v1/crm/pipelines/sales');
    expect(params()).toEqual({ project: 'halcyon' });
  });

  it('sends the current project with a new person, and none while there is none', async () => {
    await api.createPerson({ full_name: 'Mara Example' });
    expect(last()).toMatchObject({ method: 'POST', path: '/api/v1/people' });
    expect(last().body).toEqual({ full_name: 'Mara Example' });
    project = 'halcyon';
    await api.createPerson({ full_name: 'Mara Example' });
    expect(last().body).toEqual({ full_name: 'Mara Example', project: 'halcyon' });
  });

  it('reads the pipelines of the project and takes the first one for the default pipeline', async () => {
    project = 'halcyon';
    respond = (path) =>
      path === '/api/v1/crm/pipelines'
        ? { body: [{ slug: 'halcyon-sales' }, { slug: 'halcyon-renewals' }] }
        : { body: {} };
    await run(api.boardQuery());
    expect(seen.map((s) => `${s.path}${s.search}`)).toEqual([
      '/api/v1/crm/pipelines?project=halcyon',
      '/api/v1/crm/pipelines/halcyon-sales/board?project=halcyon',
    ]);
    expect(await run(api.pipelineQuery())).toEqual({ slug: 'halcyon-sales' });
    expect(await run(api.pipelinesQuery())).toHaveLength(2);
  });

  it('fails the default pipeline of a project that has none', async () => {
    respond = () => ({ body: [] });
    await expect(run(api.boardQuery())).rejects.toThrow('no pipeline');
  });

  it('reads the project once: the key and every request of a query agree (M5)', async () => {
    project = 'halcyon';
    const board = api.boardQuery({ q: 'a' });
    const column = api.boardColumnQuery('lead');
    const pipeline = api.pipelineQuery();
    const fields = api.fieldsQuery();
    const signals = api.signalCountQuery();
    project = 'meridian';
    respond = (path) =>
      path === '/api/v1/crm/pipelines' ? { body: [{ slug: 'sales-halcyon' }] } : { body: {} };
    await run(board);
    expect(seen.map((s) => `${s.path}${s.search}`)).toEqual([
      '/api/v1/crm/pipelines?project=halcyon',
      '/api/v1/crm/pipelines/sales-halcyon/board?q=a&project=halcyon',
    ]);
    seen.length = 0;
    await run(column);
    expect(seen.map((s) => new URLSearchParams(s.search).get('project'))).toEqual([
      'halcyon',
      'halcyon',
    ]);
    await run(pipeline);
    expect(params()).toEqual({ project: 'halcyon' });
    await run(fields);
    expect(params()).toEqual({ project: 'halcyon' });
    await run(signals);
    expect(params()).toEqual({ state: 'new', project: 'halcyon' });
  });

  it('sends no project for a query built without one, even when one is chosen later', async () => {
    const fields = api.fieldsQuery();
    project = 'meridian';
    await run(fields);
    expect(last().search).toBe('');
  });

  it('sends the project with an added suggestion', async () => {
    project = 'halcyon';
    await api.addSuggestion('cobaltworks.example', { create_deal: true });
    expect(last()).toMatchObject({
      path: '/api/v1/crm/suggestions/cobaltworks.example:add',
      search: '?project=halcyon',
      body: { create_deal: true },
    });
  });

  it('puts the project into the body of a created company', async () => {
    project = 'halcyon';
    await api.createCompany({ name: 'Alder', website: 'alder.example' });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/companies',
      body: { name: 'Alder', website: 'alder.example', project: 'halcyon' },
    });
  });

  it('keys the queries by project, so another project never shows cached data', () => {
    expect(api.companyListQuery().queryKey).toEqual(['crm', 'list', 'companies', {}]);
    expect(api.fieldsQuery().queryKey).toEqual(['crm', 'aux', 'fields', 'all']);
    project = 'halcyon';
    expect(api.companyListQuery().queryKey).toEqual([
      'crm',
      'list',
      'companies',
      { project: 'halcyon' },
    ]);
    expect(api.fieldsQuery().queryKey).not.toEqual(['crm', 'aux', 'fields', 'all']);
    expect(api.pipelinesQuery().queryKey).toEqual([
      'crm',
      'aux',
      'pipelines',
      { project: 'halcyon' },
    ]);
    const first = api.boardQuery({}, 'p').queryKey;
    project = 'orchard';
    expect(api.boardQuery({}, 'p').queryKey).not.toEqual(first);
  });
});
