import type { Paths } from '@wrapt/api-client/client';
import { useQuery } from '@tanstack/react-query';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';

type LinksPage =
  Paths['/api/v1/refs/{ref}/links']['get']['responses'][200]['content']['application/json'];
export type BacklinkItem = LinksPage['groups'][number]['items'][number];
interface IncomingLinks {
  groups: LinksPage['groups'];
  truncated: boolean;
}

const PAGE = 200;
const MAX_PAGES = 4;

/**
 * The page's incoming links. This is the shell's one links query of a subject (key
 * `['shell', 'aux', 'links', ref]`, the value shape of its `Backlinks`), so the realtime
 * refetches and revocations that serve every other view serve this one too (ADR-0021).
 */
export const backlinksQuery = (subject: string) =>
  auxQueryOptions<IncomingLinks>({
    module: 'shell',
    name: 'links',
    params: subject,
    fetch: async (signal) => {
      const groups: LinksPage['groups'] = [];
      let cursor: string | undefined;
      for (let page = 0; ; page++) {
        const result = await moduleRequest<LinksPage>('GET', '/api/v1/refs/{ref}/links', {
          pathParams: { ref: subject },
          query: { direction: 'in', limit: PAGE, cursor },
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
        if (page + 1 >= MAX_PAGES) {
          return { data: { groups, truncated: true }, response: result.response };
        }
        cursor = next;
      }
    },
  });

const KIND_ORDER = ['attached', 'mentions'];
const rank = (kind: string): number => {
  const i = KIND_ORDER.indexOf(kind);
  return i === -1 ? KIND_ORDER.length : i;
};

/** The backlinks in display order (attached first, then mentions, then the rest). */
export function useBacklinks(noteKey: string): readonly BacklinkItem[] {
  const query = useQuery(backlinksQuery(noteKey));
  const groups = [...(query.data?.groups ?? [])].sort((a, b) => rank(a.kind) - rank(b.kind));
  return groups.flatMap((group) => group.items);
}
