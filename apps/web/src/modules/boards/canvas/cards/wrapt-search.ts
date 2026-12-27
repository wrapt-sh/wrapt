import type { SearchResultsDto } from '@wrapt/api-client/platform';
import { unwrap } from '@wrapt/api-client/query';
import { moduleRequest } from '@/shell/sdk';
import { parsePastedRef } from './paste-ref';

export interface WraptHit {
  ref: string;
  title: string;
  kind: string;
}

/** Results per search; the picker is a short list, not a results page. */
export const WRAPT_SEARCH_LIMIT = 8;

/**
 * Searches the company's work through the shell search (`GET /api/v1/search`, ADR-0011), which
 * already returns only what the viewer can read, and keeps the entities a Wrapt card can show.
 */
export async function searchWrapt(query: string, signal?: AbortSignal): Promise<WraptHit[]> {
  const q = query.trim();
  if (q === '') return [];
  const data = unwrap(
    await moduleRequest<SearchResultsDto>('GET', '/api/v1/search', {
      query: { q, group: 'kind', limit: WRAPT_SEARCH_LIMIT },
      signal,
    }),
  );
  const hits: WraptHit[] = [];
  for (const group of data.groups) {
    for (const item of group.items) {
      if (parsePastedRef(item.ref) === item.ref) {
        hits.push({ ref: item.ref, title: item.title, kind: item.kind });
      }
    }
  }
  return hits;
}
