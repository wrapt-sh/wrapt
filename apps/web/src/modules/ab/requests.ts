import type { FetchResultLike } from '@wrapt/api-client/query';
import type { QueryFunctionContext } from '@tanstack/react-query';
import { auxQueryOptions, listQueryOptions, moduleRequest } from './project-scope';
import type {
  AudiencePage,
  CatalogMetricPage,
  Checklist,
  DecisionOutcome,
  ExperimentPage,
  ExperimentSummary,
  ExperimentResults,
  FlagChange,
  FlagPage,
  PropertyAa,
  PropertyPage,
  TaskPage,
  Tab,
} from './types';

/*
 * Every request goes through the SDK's `moduleRequest` (the shell's transport: `Harness-Client`,
 * the CSRF header, an `Idempotency-Key` on writes, the shared 401 handling). The lists and the
 * detail are entity-ledger queries, so a change frame for `experiments` refetches them; the
 * results and the checklist are auxiliary reads keyed by the experiment's version, so a change
 * of the experiment reads them again.
 */

export { experimentQuery, flagQuery } from './api';

type WireRow = Omit<ExperimentSummary, 'decision_outcome'> & { decision?: DecisionOutcome | null };
type WirePage = Omit<ExperimentPage, 'items'> & { items: WireRow[] };

/** Rename the row's `decision` (see ExperimentSummary) so it cannot replace the full decision. */
export async function readPage(
  request: Promise<FetchResultLike<WirePage>>,
): Promise<FetchResultLike<ExperimentPage>> {
  const result = await request;
  const page = result.data;
  if (page === undefined) return { ...result, data: undefined };
  return {
    ...result,
    data: {
      ...page,
      items: page.items.map(({ decision, ...row }) => ({
        ...row,
        ...(decision === undefined ? {} : { decision_outcome: decision }),
      })),
    },
  };
}

/** How many rows one page of a tab holds ("Load more" reads the next page by cursor). */
export const AB_PAGE_SIZE = 50;

/**
 * `['ab', 'list', 'experiments', {view}]`: `GET /api/v1/ab?view=`, one cursor page at a time. The
 * server cuts the tab (`view`: running, drafts with review, past, all), so a page is never
 * filtered again here and a long list loses nothing.
 */
export function experimentListQuery(view: Tab) {
  // The pages go through `listQueryOptions` (as Tasks' group chains do), so the rows are
  // summaries merged over the full entities and the read guards apply.
  const page = (cursor: string | null) =>
    listQueryOptions<ExperimentPage>({
      module: 'ab',
      collection: 'experiments',
      partialRows: true,
      params: { view },
      fetch: (signal) =>
        readPage(
          moduleRequest<WirePage>('GET', '/api/v1/ab', {
            query: { view, limit: AB_PAGE_SIZE, ...(cursor === null ? {} : { cursor }) },
            signal,
          }),
        ),
    });
  return {
    queryKey: page(null).queryKey,
    initialPageParam: null as string | null,
    queryFn: (context: QueryFunctionContext<readonly unknown[], string | null>) =>
      page(context.pageParam).queryFn(context),
    getNextPageParam: (last: ExperimentPage) => last.next_cursor ?? undefined,
  };
}

/**
 * `['ab', 'list', 'experiments', {view, count}]`: the number after a tab's label, the server's
 * `total` of a one-row read, so it does not depend on how many pages are loaded.
 */
export const experimentCountQuery = (view: Tab) =>
  listQueryOptions<ExperimentPage>({
    module: 'ab',
    collection: 'experiments',
    partialRows: true,
    params: { view, count: true },
    fetch: (signal) =>
      readPage(
        moduleRequest<WirePage>('GET', '/api/v1/ab', {
          query: { view, limit: 1, include_total: 'true' },
          signal,
        }),
      ),
  });

/** `['ab', 'list', 'experiments', {origin_task}]`: the experiments of one task (C2). */
export const taskExperimentsQuery = (taskKey: string) =>
  listQueryOptions<ExperimentPage>({
    module: 'ab',
    collection: 'experiments',
    partialRows: true,
    params: { origin_task: taskKey },
    fetch: (signal) =>
      readPage(
        moduleRequest<WirePage>('GET', '/api/v1/ab', {
          query: { origin_task: taskKey, limit: 20 },
          signal,
        }),
      ),
  });

/** `GET /api/v1/ab/{key}/results`, read again when the experiment's `version` moves. */
export const resultsQuery = (key: string, version: number) =>
  auxQueryOptions<ExperimentResults>({
    module: 'ab',
    name: 'results',
    params: { key, version },
    fetch: (signal) =>
      moduleRequest<ExperimentResults>('GET', '/api/v1/ab/{key}/results', {
        pathParams: { key },
        signal,
      }),
  });

/** `GET /api/v1/ab/{key}/checklist`: the launch checklist of a draft. */
export const checklistQuery = (key: string, version: number) =>
  auxQueryOptions<Checklist>({
    module: 'ab',
    name: 'checklist',
    params: { key, version },
    fetch: (signal) =>
      moduleRequest<Checklist>('GET', '/api/v1/ab/{key}/checklist', {
        pathParams: { key },
        signal,
      }),
  });

/** Catalog metrics (C3) for the metric pickers: `GET /api/v1/analytics/catalog/metrics`. */
export const catalogMetricsQuery = () =>
  auxQueryOptions<CatalogMetricPage>({
    module: 'ab',
    name: 'catalog-metrics',
    params: {},
    fetch: (signal) =>
      moduleRequest<CatalogMetricPage>('GET', '/api/v1/analytics/catalog/metrics', {
        query: { limit: 100 },
        signal,
      }),
  });

/** Analytics properties for the "Where" pickers: `GET /api/v1/analytics/properties`. */
export const propertiesQuery = () =>
  auxQueryOptions<PropertyPage>({
    module: 'ab',
    name: 'properties',
    params: {},
    fetch: (signal) =>
      moduleRequest<PropertyPage>('GET', '/api/v1/analytics/properties', { signal }),
  });

/** The A/B-type tasks the New A/B test modal offers as an origin. */
export const abTasksQuery = () =>
  auxQueryOptions<TaskPage>({
    module: 'ab',
    name: 'ab-tasks',
    params: {},
    fetch: (signal) =>
      moduleRequest<TaskPage>('GET', '/api/v1/tasks', {
        query: { q: 'type:ab', limit: 100 },
        signal,
      }),
  });

/** Flags to bind to a draft: `GET /api/v1/ab/flags`. */
export const flagsQuery = () =>
  auxQueryOptions<FlagPage>({
    module: 'ab',
    name: 'flags',
    params: {},
    fetch: (signal) => moduleRequest<FlagPage>('GET', '/api/v1/ab/flags', { signal }),
  });

/** Saved audiences of a property: `GET /api/v1/ab/audiences?property=`. */
export const audiencesQuery = (property: string) =>
  auxQueryOptions<AudiencePage>({
    module: 'ab',
    name: 'audiences',
    params: { property },
    fetch: (signal) =>
      moduleRequest<AudiencePage>('GET', '/api/v1/ab/audiences', { query: { property }, signal }),
  });

/** The A/A state of a property: `GET /api/v1/ab/properties/{property}/aa`. */
export const propertyAaQuery = (property: string) =>
  auxQueryOptions<PropertyAa>({
    module: 'ab',
    name: 'property-aa',
    params: { property },
    fetch: (signal) =>
      moduleRequest<PropertyAa>('GET', '/api/v1/ab/properties/{property}/aa', {
        pathParams: { property },
        signal,
      }),
  });

/** `['ab', 'list', 'flags', {}]`: `GET /api/v1/ab/flags`, active and archived (the screen groups them). */
export const flagListQuery = () =>
  listQueryOptions<FlagPage>({
    module: 'ab',
    collection: 'flags',
    partialRows: false,
    params: {},
    fetch: (signal) => moduleRequest<FlagPage>('GET', '/api/v1/ab/flags', { signal }),
  });

/** `GET /api/v1/ab/flags/{key}/changes`: the audit trail, newest first, read again when the flag's `version` moves. */
export const flagChangesQuery = (key: string, version: number) =>
  auxQueryOptions<FlagChange[]>({
    module: 'ab',
    name: 'flag-changes',
    params: { key, version },
    fetch: (signal) =>
      moduleRequest<FlagChange[]>('GET', '/api/v1/ab/flags/{key}/changes', {
        pathParams: { key },
        signal,
      }),
  });
