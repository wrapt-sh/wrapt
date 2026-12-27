import type { FetchResultLike } from '@wrapt/api-client/query';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';
import { projectKey, projectScope } from '../api';
import { linkDealsBatched, type CatalogPrice } from '../pricing-api';
import type { DealCard } from '../types';

/*
 * Link existing deals (CP2 T2, plan decision D6): the screen finds, for each price the pipeline
 * offers, the deals whose value that price gives exactly, by asking the server with `dry_run`. The
 * candidates are the pipeline's deals read from `GET /deals` in pages (closed deals and deals with a
 * typed value included; only a deal that already has a price is left out). The web never decides a
 * match; `:linkDeals` does, and what it skips is shown with its reason.
 */

interface DealPage {
  items: DealCard[];
  next_cursor?: string | null;
}

/** Deal pages read at most this many times (200 a page): a pipeline is hundreds of deals. */
const MAX_PAGES = 50;

/** Every readable deal of the pipeline, all pages. */
export const dealsToLinkQuery = () => ({
  ...auxQueryOptions<DealCard[]>({
    module: 'crm',
    name: 'link-candidates',
    params: projectKey(undefined),
    fetch: async (signal): Promise<FetchResultLike<DealCard[]>> => {
      const items: DealCard[] = [];
      let cursor: string | undefined;
      for (let page = 0; page < MAX_PAGES; page += 1) {
        const result = await moduleRequest<DealPage>('GET', '/api/v1/deals', {
          query: {
            ...projectScope(),
            limit: 200,
            ...(cursor === undefined ? {} : { cursor }),
          },
          signal,
        });
        if (result.error !== undefined || !result.response.ok || !result.data)
          return { error: result.error, response: result.response };
        items.push(...result.data.items);
        cursor = result.data.next_cursor ?? undefined;
        if (cursor === undefined) return { data: items, response: result.response };
      }
      throw new Error('The pipeline has more deals than the screen reads');
    },
  }),
  staleTime: 30_000,
});

/** The deals that could be linked: no price yet and a monthly value to keep. */
export const linkCandidates = (deals: readonly DealCard[]): DealCard[] =>
  deals.filter(
    (d) =>
      d.status !== 'merged' &&
      (d.price === null || d.price === undefined) &&
      d.value_cents !== null &&
      d.value_cents !== undefined,
  );

/** One price and the deals it would be linked to. */
export interface LinkGroup {
  price: CatalogPrice;
  /** Deal keys. */
  deals: string[];
}

/**
 * Which deals each price would take, by dry runs in the order of `prices`: a deal goes to the first
 * price that gives its value, so a deal is never listed twice. Batches of at most 500 keys.
 */
export const linkSuggestionsQuery = (
  prices: readonly CatalogPrice[],
  candidates: readonly string[],
  pipeline?: string,
) => ({
  ...auxQueryOptions<LinkGroup[]>({
    module: 'crm',
    name: 'link-suggestions',
    params: {
      prices: prices.map((p) => p.price_id),
      deals: candidates,
      pipeline: pipeline ?? null,
      ...projectScope(),
    },
    fetch: async (): Promise<FetchResultLike<LinkGroup[]>> => {
      const groups: LinkGroup[] = [];
      let left = [...candidates];
      for (const price of prices) {
        if (left.length === 0) break;
        const result = await linkDealsBatched(price.price_id, left, true, pipeline);
        if (result.linked.length === 0) continue;
        const taken = new Set(result.linked);
        groups.push({ price, deals: result.linked });
        left = left.filter((key) => !taken.has(key));
      }
      return { data: groups, response: new Response(null, { status: 200 }) };
    },
  }),
  staleTime: 0,
});
