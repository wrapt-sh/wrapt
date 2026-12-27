import type { Paths } from '@wrapt/api-client/client';
import type { FetchResultLike } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';

export type LinksPage =
  Paths['/api/v1/refs/{ref}/links']['get']['responses'][200]['content']['application/json'];
export type LinkGroup = LinksPage['groups'][number];
export type LinkItem = LinkGroup['items'][number];

/** The subject's incoming links: the value of the canonical `auxKey('shell', 'links', ref)` query. */
export interface IncomingLinks {
  groups: LinkGroup[];
  /** A fifth page would have been needed: only the first 800 links are here. */
  truncated: boolean;
}

export const LINKS_PAGE_SIZE = 200;
export const LINKS_MAX_PAGES = 4;
export const LINKS_MAX = LINKS_PAGE_SIZE * LINKS_MAX_PAGES;

/**
 * `GET /api/v1/refs/{ref}/links?direction=in&limit=200`, following `next_cursor` for up to four
 * pages. The first page that fails is the result, so the query fails as a whole.
 */
export async function fetchIncomingLinks(
  api: Pick<PlatformApi, 'request'>,
  subject: string,
  signal: AbortSignal,
): Promise<FetchResultLike<IncomingLinks>> {
  const groups: LinkGroup[] = [];
  let cursor: string | undefined;
  for (let page = 0; ; page++) {
    const result = await api.request<LinksPage>('GET', '/api/v1/refs/{ref}/links', {
      pathParams: { ref: subject },
      query: { direction: 'in', limit: LINKS_PAGE_SIZE, cursor },
      signal,
    });
    if (result.error !== undefined || !result.response.ok || !result.data) {
      return { data: undefined, error: result.error, response: result.response };
    }
    groups.push(...result.data.groups);
    const next = result.data.next_cursor;
    if (next == null || next === '') {
      return { data: { groups, truncated: false }, response: result.response };
    }
    if (page + 1 >= LINKS_MAX_PAGES) {
      return { data: { groups, truncated: true }, response: result.response };
    }
    cursor = next;
  }
}

/** The one links query of a subject; every `Backlinks` of the subject shares it (ADR-0021). */
export function linksQuery(api: Pick<PlatformApi, 'request'>, subject: string) {
  return auxQueryOptions<IncomingLinks>({
    module: 'shell',
    name: 'links',
    params: subject,
    fetch: (signal) => fetchIncomingLinks(api, subject, signal),
  });
}
