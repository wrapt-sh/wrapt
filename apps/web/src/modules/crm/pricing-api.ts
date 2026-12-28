import type { Paths } from '@wrapt/api-client/client';
import { newIdempotencyKey, toApiError, unwrap } from '@wrapt/api-client/query';
import type { FetchResultLike } from '@wrapt/api-client/query';
import {
  auxQueryOptions,
  currentProjectSlug,
  guardedMutationFn,
  moduleRequest,
  type HttpMethod,
  type PlatformPath,
} from '@/shell/sdk';
import { defaultPipelineSlug, ifMatch, invalidateCrm, keyOf, patchDeal, scopeOf } from './api';
import { type Deal, type DealPatch, type Pipeline } from './types';

/*
 * The data layer of CRM pricing from Stripe (CP2 T1, ADR-0111 amendments 2026-11-11 and
 * 2026-11-12): the catalog reads of Revenue (CP0), the pipeline's rule and its preview, linking
 * existing deals, the history hints (CP1) and the deal's price and quantity. Types come from the
 * generated contract; nothing is mirrored by hand. The web computes no value: every figure is the
 * server's (`billed_cents`, `computed_*`, `value_*`, the preview and the board totals).
 *
 * Errors the screens tell apart (see `catalogFailure`, `pricingProblem`): `409 revenue.no_source`
 * (connect Stripe in Revenue), `503 unavailable` (prices unavailable, the board still works),
 * `422 crm.pricing_invalid` and `422 crm.price_not_offered` (inline messages), `412` (someone else
 * changed the rule: never resubmit automatically).
 */

// ---- types, from the contract --------------------------------------------------------------

type Json200<T> = T extends { responses: { 200: { content: { 'application/json': infer R } } } }
  ? R
  : never;

export type PricingRule = NonNullable<Pipeline['pricing']>;
export type PricingOffer = NonNullable<PricingRule['offer']>[number];
export type CountedField = NonNullable<PricingRule['counted_field']>;
export type DealPriceView = NonNullable<Deal['price']>;
export type CatalogPage = Json200<Paths['/api/v1/revenue/catalog/prices']['get']>;
export type CatalogPrice = Json200<Paths['/api/v1/revenue/catalog/prices/{price_id}']['get']>;
export type CatalogProduct = Json200<
  Paths['/api/v1/revenue/catalog/products']['get']
>['items'][number];
/** Why a catalog price cannot be offered (`CatalogPrice.not_offered`). */
export type NotOffered = NonNullable<CatalogPrice['not_offered']>;
export type PricingPreview = Json200<Paths['/api/v1/crm/pipelines/{slug}:previewPricing']['post']>;
export type StageHints = Json200<Paths['/api/v1/crm/pipelines/{slug}/stage-hints']['get']>;
export type StageHint = StageHints['items'][number];
export type LinkDealsBody = NonNullable<
  Paths['/api/v1/crm/pipelines/{slug}:linkDeals']['post']['requestBody']
>['content']['application/json'];
export type LinkDealsResult = Json200<Paths['/api/v1/crm/pipelines/{slug}:linkDeals']['post']>;

/** The most deal keys one `:linkDeals` call takes (the backend refuses more). */
export const LINK_BATCH = 500;

// ---- reads ---------------------------------------------------------------------------------

export interface CatalogPricesParams {
  /** The currency to price in; absent is the project's currency. */
  currency?: string | undefined;
  product?: string | undefined;
  /** Also archived prices, each with its `not_offered` reason (the admin screen's "cannot be offered" list). */
  include_inactive?: boolean | undefined;
  include_one_time?: boolean | undefined;
  q?: string | undefined;
}

const clean = (params: object): Record<string, string | number> =>
  Object.fromEntries(
    Object.entries(params).flatMap(([k, v]) =>
      v === undefined || v === ''
        ? []
        : [[k, typeof v === 'boolean' ? String(v) : (v as string | number)]],
    ),
  );

/** Catalog pages read at most this many times: a catalog is tens of prices, not thousands. */
const MAX_PAGES = 10;

/**
 * The Stripe prices of the project, all pages in one list (ordered by price id). `409
 * revenue.no_source` and `503 unavailable` fail the query; read them with `catalogFailure`.
 */
export const catalogPricesQuery = (
  params: CatalogPricesParams = {},
  /**
   * `quiet`: a `409 revenue.no_source` is an empty catalog, not a failure, and is not asked again
   * for a few minutes. The deal drawer reads it so that opening a deal with no Stripe source
   * connected stays quiet; the admin screen needs the failure to say "Connect Stripe".
   */
  options: { quiet?: boolean } = {},
) => {
  // Two projects may each have a Stripe account, so the read names the project.
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<CatalogPrice[]>({
      module: 'crm',
      name: 'catalog-prices',
      params: keyOf(options.quiet === true ? { ...params, quiet: true } : params, project),
      fetch: async (signal): Promise<FetchResultLike<CatalogPrice[]>> => {
        const items: CatalogPrice[] = [];
        let cursor: string | undefined;
        for (let page = 0; page < MAX_PAGES; page += 1) {
          const result = await moduleRequest<CatalogPage>('GET', '/api/v1/revenue/catalog/prices', {
            query: {
              ...clean(params),
              ...scopeOf(project),
              limit: 200,
              ...(cursor === undefined ? {} : { cursor }),
            },
            signal,
          });
          if (
            options.quiet === true &&
            result.error !== undefined &&
            catalogFailure(result) === 'no_source'
          )
            return { data: [], response: new Response(null, { status: 200 }) };
          if (result.error !== undefined || !result.response.ok || !result.data)
            return { error: result.error, response: result.response };
          items.push(...result.data.items);
          cursor = result.data.next_cursor ?? undefined;
          if (cursor === undefined) return { data: items, response: result.response };
        }
        throw new Error('The price catalog has more pages than the screen reads');
      },
    }),
    staleTime: options.quiet === true ? 5 * 60_000 : 30_000,
  };
};

export const catalogProductsQuery = (params: { q?: string | undefined } = {}) => ({
  ...auxQueryOptions<CatalogProduct[]>({
    module: 'crm',
    name: 'catalog-products',
    params,
    fetch: async (signal): Promise<FetchResultLike<CatalogProduct[]>> => {
      const result = await moduleRequest<{ items: CatalogProduct[] }>(
        'GET',
        '/api/v1/revenue/catalog/products',
        { query: clean(params), signal },
      );
      return result.error !== undefined || !result.response.ok || !result.data
        ? { error: result.error, response: result.response }
        : { data: result.data.items, response: result.response };
    },
  }),
  staleTime: 30_000,
});

/** One price in the asked currency (a deal's own price when the list no longer carries it). */
export const catalogPriceQuery = (priceId: string, currency?: string) =>
  auxQueryOptions<CatalogPrice>({
    module: 'crm',
    name: 'catalog-price',
    params: { priceId, currency },
    fetch: (signal) =>
      moduleRequest<CatalogPrice>('GET', '/api/v1/revenue/catalog/prices/{price_id}', {
        pathParams: { price_id: priceId },
        ...(currency === undefined ? {} : { query: { currency } }),
        signal,
      }),
  });

/** What the pipeline's closed deals suggest as each open stage's win probability (counts only). */
export const stageHintsQuery = (slug?: string) => {
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<StageHints>({
      module: 'crm',
      name: 'stage-hints',
      params: keyOf(slug ?? null, project),
      fetch: async (signal) =>
        moduleRequest<StageHints>('GET', '/api/v1/crm/pipelines/{slug}/stage-hints', {
          pathParams: { slug: slug ?? (await defaultPipelineSlug(signal, project)) },
          query: clean(scopeOf(project)),
          signal,
        }),
    }),
    staleTime: 60_000,
  };
};

// ---- writes --------------------------------------------------------------------------------

interface Send {
  pathParams?: Record<string, string>;
  query?: Record<string, string | number>;
  body?: unknown;
  version?: number | undefined;
  key?: string | undefined;
}

function send<T>(
  method: HttpMethod,
  path: PlatformPath,
  o: Send = {},
): Promise<FetchResultLike<T>> {
  return guardedMutationFn(() =>
    moduleRequest<T>(method, path, {
      ...(o.pathParams === undefined ? {} : { pathParams: o.pathParams }),
      ...(o.query === undefined ? {} : { query: o.query }),
      ...(o.body === undefined ? {} : { body: o.body }),
      ...(o.version === undefined ? {} : { ifMatch: ifMatch(o.version) }),
      idempotencyKey: o.key ?? newIdempotencyKey(),
    }),
  )(undefined);
}

/**
 * What saving the draft rule would change (admin; nothing is written). The admin screen calls it,
 * debounced, with the draft; a `422 crm.pricing_invalid` carries the field errors.
 */
export async function previewPricing(rule: PricingRule, slug?: string): Promise<PricingPreview> {
  const project = currentProjectSlug();
  return unwrap(
    await send<PricingPreview>('POST', '/api/v1/crm/pipelines/{slug}:previewPricing', {
      pathParams: { slug: slug ?? (await defaultPipelineSlug(undefined, project)) },
      query: clean(scopeOf(project)),
      body: { pricing: rule },
    }),
  );
}

/**
 * Saves the whole rule (a replacement object) with `If-Match` of the version the draft was seeded
 * from. A `412` means someone else saved first: the caller keeps the draft and offers "Reload their
 * version"; this never retries by itself. The board, the pipeline and the deals refresh after it.
 */
export async function savePricing(
  rule: PricingRule,
  baseVersion: number,
  slug?: string,
  key?: string,
): Promise<Pipeline> {
  const project = currentProjectSlug();
  try {
    return unwrap(
      await send<Pipeline>('PATCH', '/api/v1/crm/pipelines/{slug}', {
        pathParams: { slug: slug ?? (await defaultPipelineSlug(undefined, project)) },
        query: clean(scopeOf(project)),
        body: { pricing: rule },
        version: baseVersion,
        key,
      }),
    );
  } finally {
    await invalidateCrm();
  }
}

/**
 * Links deals to an offered price without changing any value (admin). With `dry_run` it only reports
 * which deals would be linked and which are skipped (`not_found`, `already_priced`, `no_quantity`,
 * `value_differs`). Send at most `LINK_BATCH` keys per call; use `linkDealsBatched` for more.
 */
export async function linkDeals(
  body: LinkDealsBody,
  slug?: string,
  key?: string,
  ...given: [project?: string | undefined]
): Promise<LinkDealsResult> {
  const project = given.length === 0 ? currentProjectSlug() : given[0];
  const result = unwrap(
    await send<LinkDealsResult>('POST', '/api/v1/crm/pipelines/{slug}:linkDeals', {
      pathParams: { slug: slug ?? (await defaultPipelineSlug(undefined, project)) },
      query: clean(scopeOf(project)),
      body,
      key,
    }),
  );
  if (body.dry_run !== true && result.linked.length > 0) await invalidateCrm(result.linked);
  return result;
}

/** `:linkDeals` over any number of deal keys, in batches of at most `LINK_BATCH`; the results are merged. */
export async function linkDealsBatched(
  priceId: string,
  deals: readonly string[],
  dryRun: boolean,
  slug?: string,
): Promise<LinkDealsResult> {
  const out: LinkDealsResult = { linked: [], skipped: [] };
  const project = currentProjectSlug();
  const pipeline = slug ?? (await defaultPipelineSlug(undefined, project));
  for (let i = 0; i < deals.length; i += LINK_BATCH) {
    const part = await linkDeals(
      { price_id: priceId, deals: deals.slice(i, i + LINK_BATCH), dry_run: dryRun },
      pipeline,
      undefined,
      project,
    );
    out.linked.push(...part.linked);
    out.skipped.push(...part.skipped);
  }
  return out;
}

/** Picks a Stripe price on a deal, with its quantity when one is typed (`422 crm.price_not_offered`). */
export const pickPrice = (deal: string, priceId: string | null, version?: number, key?: string) =>
  patchDeal(deal, { price_id: priceId }, version, key);

/** Types a quantity on a deal; `null` goes back to the counted field ("Use the field"). */
export const setQuantity = (
  deal: string,
  quantity: number | null,
  version?: number,
  key?: string,
) => patchDeal(deal, { quantity }, version, key);

/** "Reset to computed": drops the override (or the typed value), so the price's value shows again. */
export const resetValue = (deal: string, version?: number, key?: string) =>
  patchDeal(deal, { value_cents: null } satisfies DealPatch, version, key);

// ---- reading errors ------------------------------------------------------------------------

/** What a failed catalog read means for the screens. */
export type CatalogFailure = 'no_source' | 'unavailable' | 'other';

export function catalogFailure(error: unknown): CatalogFailure {
  const failure = toApiError(error);
  if (failure.status === 409 && failure.code === 'revenue.no_source') return 'no_source';
  if (failure.status === 503) return 'unavailable';
  return 'other';
}

export interface PricingProblem {
  /** `invalid` (`crm.pricing_invalid`), `not_offered` (`crm.price_not_offered`), `conflict` (412) or `other`. */
  kind: 'invalid' | 'not_offered' | 'conflict' | 'other';
  /** The messages to show inline, one per field error, else the problem's own text. */
  messages: string[];
}

/** Reads a failed pricing write: the inline messages and which kind of failure it was. */
export function pricingProblem(error: unknown): PricingProblem {
  const failure = toApiError(error);
  const messages = (failure.problem?.errors ?? [])
    .map((e) => e.message)
    .filter((m): m is string => typeof m === 'string' && m !== '');
  const text = messages.length > 0 ? messages : [failure.message];
  if (failure.kind === 'version_conflict' || failure.status === 412)
    return { kind: 'conflict', messages: text };
  if (failure.code === 'crm.pricing_invalid') return { kind: 'invalid', messages: text };
  if (failure.code === 'crm.price_not_offered') return { kind: 'not_offered', messages: text };
  return { kind: 'other', messages: text };
}
