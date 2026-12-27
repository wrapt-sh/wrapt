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
import * as pricing from './pricing-api';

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
let respond: (request: Seen) => { status?: number; body?: JsonBodyType } = () => ({ body: {} });
const server = setupServer(
  http.all('/api/v1/*', async ({ request }) => {
    const text = await request.text();
    const url = new URL(request.url);
    const entry: Seen = {
      method: request.method,
      path: url.pathname,
      search: url.search,
      headers: request.headers,
      body: text === '' ? undefined : (JSON.parse(text) as unknown),
    };
    seen.push(entry);
    const { status = 200, body = {} } = respond(entry);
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
const problem = (status: number, code: string, extra: Record<string, unknown> = {}) => ({
  status,
  body: { type: 'about:blank', title: code, status, code, ...extra },
});
const failure = async (call: () => Promise<unknown>): Promise<unknown> => {
  try {
    await call();
  } catch (error) {
    return error;
  }
  throw new Error('The call did not fail');
};

const RULE: pricing.PricingRule = {
  mode: 'stripe',
  counted_field: { entity: 'company', key: 'seats' },
  include_one_time: false,
  offer: [{ product_id: 'prod_seats', quantity_one: false }],
  stage_probabilities: { inbound: 10 },
  unit_label: 'seat',
  unit_label_plural: 'seats',
};

describe('CRM pricing keys', () => {
  it('keys the catalog and hint reads by name and parameters under the crm scope', () => {
    expect(pricing.catalogPricesQuery({ include_inactive: true }).queryKey).toEqual(
      auxKey('crm', 'catalog-prices', { include_inactive: true }),
    );
    // The currency is part of the key, so a change of pipeline currency never reads the old list.
    expect(pricing.catalogPricesQuery({ currency: 'EUR' }).queryKey).not.toEqual(
      pricing.catalogPricesQuery({ currency: 'USD' }).queryKey,
    );
    expect(pricing.catalogPricesQuery({ currency: 'EUR' }).queryKey).toEqual(
      auxKey('crm', 'catalog-prices', { currency: 'EUR' }),
    );
    expect(pricing.catalogProductsQuery().queryKey).toEqual(auxKey('crm', 'catalog-products', {}));
    expect(pricing.catalogPriceQuery('price_x', 'EUR').queryKey).toEqual(
      auxKey('crm', 'catalog-price', { priceId: 'price_x', currency: 'EUR' }),
    );
    expect(pricing.stageHintsQuery('sales').queryKey).toEqual(
      auxKey('crm', 'stage-hints', 'sales'),
    );
  });
});

describe('CRM pricing reads', () => {
  it('reads every catalog page into one list and sends the filters', async () => {
    respond = (request) =>
      request.search.includes('cursor=c2')
        ? { body: { items: [{ price_id: 'price_b' }], next_cursor: null } }
        : { body: { items: [{ price_id: 'price_a' }], next_cursor: 'c2' } };
    const prices = await run(
      pricing.catalogPricesQuery({ include_inactive: true, include_one_time: false }),
    );
    expect(prices).toEqual([{ price_id: 'price_a' }, { price_id: 'price_b' }]);
    expect(seen).toHaveLength(2);
    expect(seen[0]).toMatchObject({ method: 'GET', path: '/api/v1/revenue/catalog/prices' });
    const first = new URLSearchParams(seen[0]?.search);
    expect(first.get('include_inactive')).toBe('true');
    expect(first.get('include_one_time')).toBe('false');
    expect(first.get('limit')).toBe('200');
    expect(first.has('cursor')).toBe(false);
    expect(new URLSearchParams(seen[1]?.search).get('cursor')).toBe('c2');
  });

  it('reads the products, one price in a currency and the stage hints', async () => {
    respond = () => ({ body: { items: [{ product_id: 'prod_seats' }] } });
    expect(await run(pricing.catalogProductsQuery())).toEqual([{ product_id: 'prod_seats' }]);
    expect(last().path).toBe('/api/v1/revenue/catalog/products');
    respond = () => ({ body: { price_id: 'price_x' } });
    await run(pricing.catalogPriceQuery('price_x', 'EUR'));
    expect(last()).toMatchObject({
      path: '/api/v1/revenue/catalog/prices/price_x',
      search: '?currency=EUR',
    });
    respond = () => ({ body: { pipeline: 'sales', items: [] } });
    await run(pricing.stageHintsQuery('sales'));
    expect(last().path).toBe('/api/v1/crm/pipelines/sales/stage-hints');
  });

  it('tells a missing Stripe source from an unavailable catalog', async () => {
    respond = () => problem(409, 'revenue.no_source');
    const none = await failure(() => run(pricing.catalogPricesQuery()));
    expect(none).toBeInstanceOf(ApiError);
    expect(pricing.catalogFailure(none)).toBe('no_source');
    respond = () => problem(503, 'unavailable');
    expect(pricing.catalogFailure(await failure(() => run(pricing.catalogPricesQuery())))).toBe(
      'unavailable',
    );
    respond = () => problem(500, 'internal');
    expect(pricing.catalogFailure(await failure(() => run(pricing.catalogPricesQuery())))).toBe(
      'other',
    );
  });
});

describe('the quiet catalog read of the deal drawer', () => {
  it('takes a missing Stripe source as an empty catalog and keeps it for minutes', async () => {
    respond = () => problem(409, 'revenue.no_source');
    const quiet = pricing.catalogPricesQuery({}, { quiet: true });
    expect(await run(quiet)).toEqual([]);
    expect(quiet.staleTime).toBeGreaterThanOrEqual(60_000);
    respond = () => problem(503, 'unavailable');
    expect(
      pricing.catalogFailure(
        await failure(() => run(pricing.catalogPricesQuery({}, { quiet: true }))),
      ),
    ).toBe('unavailable');
  });
});

describe('CRM pricing writes', () => {
  it('previews a draft rule without invalidating anything', async () => {
    respond = () => ({ body: { open: 9, changed: 2 } });
    const preview = await pricing.previewPricing(RULE, 'sales');
    expect(preview).toMatchObject({ open: 9, changed: 2 });
    expect(last()).toMatchObject({
      method: 'POST',
      path: '/api/v1/crm/pipelines/sales:previewPricing',
      body: { pricing: RULE },
    });
    expect(invalidateQueries).not.toHaveBeenCalled();
  });

  it('saves the whole rule with If-Match of the base version and an Idempotency-Key, then invalidates', async () => {
    respond = () => ({ body: { slug: 'sales', version: 4 } });
    const pipeline = await pricing.savePricing(RULE, 3, 'sales', 'k-save');
    expect(pipeline).toMatchObject({ version: 4 });
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/crm/pipelines/sales',
      body: { pricing: RULE },
    });
    expect(last().headers.get('If-Match')).toBe('"3"');
    expect(last().headers.get('Idempotency-Key')).toBe('k-save');
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it('reads a 412 as a concurrent edit, a 422 as inline messages, and never retries', async () => {
    respond = () => problem(412, 'version_conflict', { current_version: 5 });
    const stale = await failure(() => pricing.savePricing(RULE, 3, 'sales'));
    expect(pricing.pricingProblem(stale).kind).toBe('conflict');
    expect(seen).toHaveLength(1);
    respond = () =>
      problem(422, 'crm.pricing_invalid', {
        errors: [
          {
            pointer: '/pricing/offer',
            code: 'invalid',
            message: 'Offer at least one Stripe price.',
          },
        ],
      });
    const invalid = pricing.pricingProblem(
      await failure(() => pricing.savePricing(RULE, 3, 'sales')),
    );
    expect(invalid).toEqual({ kind: 'invalid', messages: ['Offer at least one Stripe price.'] });
    respond = () => problem(422, 'crm.price_not_offered');
    expect(
      pricing.pricingProblem(await failure(() => pricing.pickPrice('D-1', 'price_x'))).kind,
    ).toBe('not_offered');
  });

  it('links in batches of at most 500 keys and merges the results', async () => {
    const keys = Array.from({ length: 1200 }, (_, i) => `D-${String(i + 1)}`);
    respond = (request) => {
      const body = request.body as { deals: string[] };
      return {
        body: {
          linked: body.deals.slice(0, 1),
          skipped: body.deals.slice(1, 2).map((deal) => ({ deal, reason: 'value_differs' })),
        },
      };
    };
    const result = await pricing.linkDealsBatched('price_seat_month', keys, true, 'sales');
    expect(seen.map((s) => (s.body as { deals: string[] }).deals.length)).toEqual([500, 500, 200]);
    expect(seen.every((s) => (s.body as { dry_run: boolean }).dry_run)).toBe(true);
    expect(seen.every((s) => s.path === '/api/v1/crm/pipelines/sales:linkDeals')).toBe(true);
    expect(result.linked).toEqual(['D-1', 'D-501', 'D-1001']);
    expect(result.skipped.map((s) => s.reason)).toEqual([
      'value_differs',
      'value_differs',
      'value_differs',
    ]);
    // A dry run changes nothing, so nothing is refreshed.
    expect(invalidateQueries).not.toHaveBeenCalled();
  });

  it('refreshes the linked deals after a real link', async () => {
    respond = () => ({ body: { linked: ['D-1', 'D-2'], skipped: [] } });
    await pricing.linkDeals(
      { price_id: 'price_seat_month', deals: ['D-1', 'D-2'] },
      'sales',
      'k-link',
    );
    expect(last().headers.get('Idempotency-Key')).toBe('k-link');
    expect(invalidateQueries).toHaveBeenCalledTimes(1);
  });

  it('picks a price, types a quantity and resets the value through the deal patch', async () => {
    respond = () => ({ body: { key: 'D-4', version: 2 } });
    await pricing.pickPrice('D-4', 'price_seat_volume', 1);
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/deals/D-4',
      body: { price_id: 'price_seat_volume' },
    });
    expect(last().headers.get('If-Match')).toBe('"1"');
    await pricing.pickPrice('D-4', null);
    expect(last().body).toEqual({ price_id: null });
    await pricing.setQuantity('D-4', 85);
    expect(last().body).toEqual({ quantity: 85 });
    await pricing.setQuantity('D-4', null);
    expect(last().body).toEqual({ quantity: null });
    await pricing.resetValue('D-4');
    expect(last().body).toEqual({ value_cents: null });
  });
});

describe('CRM pricing requests of the current project (ADR-0112, M8)', () => {
  it('sends project on the pipeline reads and writes and keys the hints by it', async () => {
    project = 'halcyon';
    respond = () => ({ body: { pipeline: 'halcyon-sales', items: [] } });
    await run(pricing.stageHintsQuery('halcyon-sales'));
    expect(last()).toMatchObject({
      path: '/api/v1/crm/pipelines/halcyon-sales/stage-hints',
      search: '?project=halcyon',
    });
    expect(pricing.stageHintsQuery('halcyon-sales').queryKey).not.toEqual(
      auxKey('crm', 'stage-hints', 'halcyon-sales'),
    );
    respond = () => ({ body: { open: 1, changed: 0 } });
    await pricing.previewPricing(RULE, 'halcyon-sales');
    expect(last()).toMatchObject({
      path: '/api/v1/crm/pipelines/halcyon-sales:previewPricing',
      search: '?project=halcyon',
    });
    respond = () => ({ body: { slug: 'halcyon-sales', version: 2 } });
    await pricing.savePricing(RULE, 1, 'halcyon-sales');
    expect(last()).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/crm/pipelines/halcyon-sales',
      search: '?project=halcyon',
    });
    respond = () => ({ body: { linked: [], skipped: [] } });
    await pricing.linkDeals({ price_id: 'price_x', deals: ['D-1'] }, 'halcyon-sales');
    expect(last()).toMatchObject({
      path: '/api/v1/crm/pipelines/halcyon-sales:linkDeals',
      search: '?project=halcyon',
    });
  });

  it('acts on the first pipeline of the project when no slug is given', async () => {
    project = 'halcyon';
    respond = (request) =>
      request.path === '/api/v1/crm/pipelines'
        ? { body: [{ slug: 'halcyon-sales' }] }
        : { body: { open: 1, changed: 0 } };
    await pricing.previewPricing(RULE);
    expect(seen.map((s) => s.path)).toEqual([
      '/api/v1/crm/pipelines',
      '/api/v1/crm/pipelines/halcyon-sales:previewPricing',
    ]);
  });
});
