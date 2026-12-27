import { useQuery } from '@tanstack/react-query';
import { useMemo } from 'react';
import { listQueryOptions, moduleRequest, useCurrentUser, useProjectSlug } from '@/shell/sdk';
import type { ThreadPage, ThreadSummary } from '../types';

/** The finished threads per page Home reads (the server's most). */
const FINISHED_PAGE = 200;
/** A bound on the pages followed, so a list that never ends cannot hold Home. */
const MAX_PAGES = 25;

/**
 * `['threads', 'list', 'threads', {group: 'finished', owner, scope: 'home', project}]`: every
 * finished thread of the person, all pages. The list is newest-created first, so a thread started
 * long ago that failed today can sit on any page. In collection `threads`, so
 * a thread that finishes refetches it; the rows are summaries (`partialRows`), as the Threads list
 * holds them.
 */
const finishedQuery = (owner: string, project: string | undefined) => {
  const params = {
    group: 'finished',
    owner,
    scope: 'home',
    ...(project === undefined ? {} : { project }),
  };
  return listQueryOptions<ThreadPage>({
    module: 'threads',
    collection: 'threads',
    partialRows: true,
    params,
    fetch: async (signal) => {
      const query = {
        group: 'finished',
        owner,
        limit: FINISHED_PAGE,
        ...(project === undefined ? {} : { project }),
      };
      let result = await moduleRequest<ThreadPage>('GET', '/api/v1/threads', { query, signal });
      const items = [...(result.data?.items ?? [])];
      let cursor = result.data?.next_cursor ?? null;
      for (let page = 1; cursor !== null && page < MAX_PAGES; page++) {
        result = await moduleRequest<ThreadPage>('GET', '/api/v1/threads', {
          query: { ...query, cursor },
          signal,
        });
        if (result.data === undefined) return result;
        items.push(...result.data.items);
        cursor = result.data.next_cursor ?? null;
      }
      return result.data === undefined
        ? result
        : { ...result, data: { ...result.data, items, next_cursor: null } };
    },
  });
};

/** `YYYY-MM-DD` of `iso` in `timeZone`, the person's local date. */
export function localDate(iso: string, timeZone: string): string {
  return new Intl.DateTimeFormat('en-CA', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).format(new Date(iso));
}

/**
 * The person's threads that failed on `today` (their local date): `GET /threads?group=finished&owner=`,
 * every page, read once by both of Threads' Home sources. `undefined` until it is in; it throws
 * when it cannot be read, so the shell drops the source. It refetches on `collection:threads`.
 */
export function useFailedToday(today: string, timeZone: string): ThreadSummary[] | undefined {
  const user = useCurrentUser();
  const project = useProjectSlug();
  const page = useQuery({ ...finishedQuery(user.id, project), throwOnError: true }).data;
  // Memoized, so a source reports only when the list changes and not on every render.
  return useMemo(
    () =>
      page?.items.filter(
        (t) =>
          t.status === 'failed' &&
          t.finished_at != null &&
          localDate(t.finished_at, timeZone) === today,
      ),
    [page, today, timeZone],
  );
}
