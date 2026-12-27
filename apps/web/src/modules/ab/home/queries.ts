import { useQuery } from '@tanstack/react-query';
import { listQueryOptions, moduleRequest } from '../project-scope';
import type { ExperimentSummary } from '../types';

/** `YYYY-MM-DD` of `iso` in `timeZone`, the person's local date. */
export function localDate(iso: string, timeZone: string): string {
  return new Intl.DateTimeFormat('en-CA', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).format(new Date(iso));
}

interface Page {
  items: ExperimentSummary[];
  /** The number of rows the query matches, when it was asked for (`include_total`). */
  total?: number | null;
}

/**
 * `['ab', 'list', 'experiments', {view: 'running', ...}]`: the running tests, optionally only the
 * person's (`owner=@me`) and at most `limit` of them. In collection `experiments`, so a change of a
 * test refetches it; it throws when it cannot be read, so the shell drops the source.
 */
export function useRunningTests(
  scope: { mine: true } | { limit: number },
): ExperimentSummary[] | undefined {
  const mine = 'mine' in scope;
  const limit = 'limit' in scope ? scope.limit : 200;
  return useQuery({
    ...listQueryOptions<Page>({
      module: 'ab',
      collection: 'experiments',
      partialRows: true,
      params: { view: 'running', ...(mine ? { owner: '@me' } : { limit }) },
      fetch: (signal) =>
        moduleRequest<Page & { next_cursor: string | null }>('GET', '/api/v1/ab', {
          query: { view: 'running', limit, ...(mine ? { owner: '@me' } : {}) },
          signal,
        }),
    }),
    throwOnError: true,
  }).data?.items;
}

/**
 * `['ab', 'list', 'experiments', {view: 'running', limit, total: true}]`: the first `limit` running
 * tests and the server's total of them (`include_total`), for Live now (SHL-FR-146: its word counts
 * every running test, not only the rows it names). Throws when it cannot be read.
 */
export function useRunningTestsPage(
  limit: number,
): { items: ExperimentSummary[]; total: number } | undefined {
  const data = useQuery({
    ...listQueryOptions<Page>({
      module: 'ab',
      collection: 'experiments',
      partialRows: true,
      params: { view: 'running', limit, total: true },
      fetch: (signal) =>
        moduleRequest<Page & { next_cursor: string | null }>('GET', '/api/v1/ab', {
          query: { view: 'running', limit, include_total: 'true' },
          signal,
        }),
    }),
    throwOnError: true,
  }).data;
  return data === undefined
    ? undefined
    : { items: data.items, total: data.total ?? data.items.length };
}
