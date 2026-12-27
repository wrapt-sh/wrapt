import type { SearchResultsDto } from '@wrapt/api-client/platform';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import type { HighlightRange, ProjectSearchItem, SearchGroup, SearchProvider } from './types';

/** `project_id` joins the hit with PJ1b; the generated client lacks it until then. */
type HitDto = SearchResultsDto['groups'][number]['items'][number] & {
  project_id?: string | null;
};

const ranges = (raw: readonly (readonly number[])[] | undefined): HighlightRange[] =>
  (raw ?? []).flatMap((r): HighlightRange[] =>
    r[0] !== undefined && r[1] !== undefined ? [[r[0], r[1]]] : [],
  );

/** The server's hit in the SPA's type: `null` markers of absent members become absent fields. */
function toItem(hit: HitDto): ProjectSearchItem {
  return {
    ref: hit.ref,
    kind: hit.kind,
    title: hit.title,
    ...(hit.subtitle ? { subtitle: hit.subtitle } : {}),
    ...(hit.snippet ? { snippet: hit.snippet } : {}),
    ...(hit.anchor ? { anchor: hit.anchor } : {}),
    highlights: { title: ranges(hit.highlights.title), snippet: ranges(hit.highlights.snippet) },
    chip: { status: hit.chip.status ?? null },
    ...(hit.project_id ? { project_id: hit.project_id } : {}),
  };
}

/**
 * The real search provider (plan D16): `GET /api/v1/search?group=kind` through the app's API.
 * An empty `kinds` list asks nothing (the server would read a missing `kinds` as "all"). A failure
 * is an `ApiError` and an abort stays an abort, for the palette's own error and cancel paths.
 */
export function createHttpSearchProvider(api: Pick<PlatformApi, 'request'>): SearchProvider {
  return {
    async search(query, options) {
      if (options?.kinds?.length === 0) return { groups: [] };
      const result = await api.request<SearchResultsDto>('GET', '/api/v1/search', {
        query: {
          q: query,
          kinds: options?.kinds?.join(','),
          limit: options?.limit,
          group: 'kind',
          project: options?.project,
        },
        signal: options?.signal,
      });
      const data = unwrap(result);
      const groups: SearchGroup[] = [];
      for (const g of data.groups) {
        if (!g.kind) continue;
        groups.push({ kind: g.kind, total_estimate: g.total_estimate, items: g.items.map(toItem) });
      }
      return { groups };
    },
  };
}
