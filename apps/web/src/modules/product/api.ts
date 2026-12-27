import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { type Command, entityQueryOptions, guardedMutationFn } from '@/shell/sdk';
import {
  invalidateProduct,
  invalidateProductAnnotations,
  invalidateProductEvents,
  invalidateProductInsights,
  invalidateProductMetrics,
} from './invalidation';
import { auxQueryOptions, moduleRequest } from './project-scope';
import type {
  AdHocQuery,
  AdHocResult,
  Annotation,
  AnnotationList,
  DashboardList,
  DimensionList,
  ImpactQuery,
  ImpactResponse,
  InsightList,
  CreateMetric,
  MetricList,
  MetricQuery,
  MetricQueryResponse,
  MetricUsages,
  MetricVersionList,
  MetricView,
  NewAnnotation,
  SavedInsight,
  SeenEvent,
  AnalyticsPropertyList,
  CatalogEvent,
  EventDefinition,
  IngestHealth,
  UpdateEventDefinition,
  WorkspaceDetail,
  WorkspaceList,
} from './types';

/*
 * The data layer of the Product analytics screens (DT6a E2): auxiliary queries over the generated
 * client. Nothing here is a prefixed platform entity except the metrics (`MET-n`), which the
 * catalog reads serve as plain documents; the screens key them by the metric key.
 */

export const propertiesQuery = () =>
  auxQueryOptions<AnalyticsPropertyList>({
    module: 'product',
    name: 'properties',
    params: {},
    fetch: (signal) =>
      moduleRequest<AnalyticsPropertyList>('GET', '/api/v1/analytics/properties', { signal }),
  });

export interface CatalogFilters {
  q?: string | undefined;
  status?: string | undefined;
  source?: string | undefined;
  tag?: string | undefined;
  namespace?: string | undefined;
}

export const catalogMetricsQuery = (filters: CatalogFilters = {}) =>
  auxQueryOptions<MetricList>({
    module: 'product',
    name: 'catalog-metrics',
    params: { ...filters },
    fetch: (signal) =>
      moduleRequest<MetricList>('GET', '/api/v1/analytics/catalog/metrics', {
        signal,
        query: { ...filters, limit: 100 },
      }),
  });

export const metricUsagesQuery = (key: string) =>
  auxQueryOptions<MetricUsages>({
    module: 'product',
    name: 'metric-usages',
    params: { key },
    fetch: (signal) =>
      moduleRequest<MetricUsages>('GET', '/api/v1/analytics/catalog/metrics/{key}/usages', {
        pathParams: { key },
        signal,
      }),
  });

export const metricVersionsQuery = (key: string) =>
  auxQueryOptions<MetricVersionList>({
    module: 'product',
    name: 'metric-versions',
    params: { key },
    fetch: (signal) =>
      moduleRequest<MetricVersionList>('GET', '/api/v1/analytics/catalog/metrics/{key}/versions', {
        pathParams: { key },
        signal,
      }),
  });

/** `POST /analytics/catalog/metrics/{key}:certify` or `:deprecate`, guarded by the version read. */
export async function changeMetricStatus(
  metric: Pick<MetricView, 'key' | 'version'>,
  action: 'certify' | 'deprecate',
): Promise<MetricView> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<MetricView>(
        'POST',
        action === 'certify'
          ? '/api/v1/analytics/catalog/metrics/{key}:certify'
          : '/api/v1/analytics/catalog/metrics/{key}:deprecate',
        {
          pathParams: { key: metric.key },
          ifMatch: ifMatch(metric.version),
          idempotencyKey: newIdempotencyKey(),
        },
      ),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductMetrics(metric.key);
  }
}

/** `POST /analytics/catalog/metrics`: a new metric, a draft at version 1. */
export async function createMetric(body: CreateMetric): Promise<MetricView> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<MetricView>('POST', '/api/v1/analytics/catalog/metrics', {
        body,
        idempotencyKey: newIdempotencyKey(),
      }),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductMetrics();
  }
}

/**
 * `['product', 'entity', ref]`: `GET /api/v1/analytics/catalog/metrics/{key}`, the query the
 * manifest names for the `MET` ref, so chips and links show the metric's name.
 */
export const metricEntityQuery = (ref: string) =>
  entityQueryOptions<'product', MetricView>({
    module: 'product',
    ref,
    fetch: (signal) =>
      moduleRequest<MetricView>('GET', '/api/v1/analytics/catalog/metrics/{key}', {
        pathParams: { key: ref },
        signal,
      }),
  });

export const catalogMetricQuery = (key: string) =>
  auxQueryOptions<MetricView>({
    module: 'product',
    name: 'catalog-metric',
    params: { key },
    fetch: (signal) =>
      moduleRequest<MetricView>('GET', '/api/v1/analytics/catalog/metrics/{key}', {
        pathParams: { key },
        signal,
      }),
  });

export const catalogDimensionsQuery = () =>
  auxQueryOptions<DimensionList>({
    module: 'product',
    name: 'catalog-dimensions',
    params: {},
    fetch: (signal) =>
      moduleRequest<DimensionList>('GET', '/api/v1/analytics/catalog/dimensions', { signal }),
  });

export const catalogEventsQuery = (property?: string) =>
  auxQueryOptions<SeenEvent[]>({
    module: 'product',
    name: 'catalog-events',
    params: { property: property ?? null },
    fetch: (signal) =>
      moduleRequest<SeenEvent[]>('GET', '/api/v1/analytics/catalog/events', {
        signal,
        query: { property },
      }),
  });

/** The event registry rows of the Catalog (`CatalogEvent`: status, owner, volume, first and last seen). */
export const registryEventsQuery = () =>
  auxQueryOptions<CatalogEvent[]>({
    module: 'product',
    name: 'registry-events',
    params: {},
    fetch: (signal) =>
      moduleRequest<CatalogEvent[]>('GET', '/api/v1/analytics/catalog/events', { signal }),
  });

/** One definition with its properties and dependent metrics. */
export const eventDefinitionQuery = (namespace: string, name: string) =>
  auxQueryOptions<EventDefinition>({
    module: 'product',
    name: 'event-definition',
    params: { namespace, name },
    fetch: (signal) =>
      moduleRequest<EventDefinition>('GET', '/api/v1/analytics/catalog/events/{namespace}/{name}', {
        pathParams: { namespace, name },
        signal,
      }),
  });

/** `PATCH …/events/{namespace}/{name}`: the fields sent replace the stored ones (approve is `status: active`). */
export async function updateEventDefinition(
  def: Pick<EventDefinition, 'namespace' | 'name' | 'version'>,
  body: UpdateEventDefinition,
): Promise<EventDefinition> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<EventDefinition>(
        'PATCH',
        '/api/v1/analytics/catalog/events/{namespace}/{name}',
        {
          pathParams: { namespace: def.namespace, name: def.name },
          body,
          ifMatch: ifMatch(def.version),
          idempotencyKey: newIdempotencyKey(),
        },
      ),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductEvents();
  }
}

/** `POST …/events/{namespace}/{name}:deprecate`. */
export async function deprecateEventDefinition(
  def: Pick<EventDefinition, 'namespace' | 'name' | 'version'>,
): Promise<EventDefinition> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<EventDefinition>(
        'POST',
        '/api/v1/analytics/catalog/events/{namespace}/{name}:deprecate',
        {
          pathParams: { namespace: def.namespace, name: def.name },
          body: {},
          ifMatch: ifMatch(def.version),
          idempotencyKey: newIdempotencyKey(),
        },
      ),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductEvents();
  }
}

/** `GET /analytics/health` (administrators): the ingestion health of one namespace. */
export const ingestHealthQuery = (namespace: string, hours: number) =>
  auxQueryOptions<IngestHealth>({
    module: 'product',
    name: 'ingest-health',
    params: { namespace, hours },
    fetch: (signal) =>
      moduleRequest<IngestHealth>('GET', '/api/v1/analytics/health', {
        signal,
        query: { namespace, hours },
      }),
  });

export interface WorkspaceFilters {
  q?: string | undefined;
}

/** One page of `GET /product/workspaces`: the first, or the one after `cursor`. */
export const workspacesPageQuery = (filters: WorkspaceFilters, cursor: string | undefined) =>
  auxQueryOptions<WorkspaceList>({
    module: 'product',
    name: 'workspaces',
    params: { ...filters, cursor: cursor ?? null },
    fetch: (signal) =>
      moduleRequest<WorkspaceList>('GET', '/api/v1/product/workspaces', {
        signal,
        query: {
          ...(filters.q ? { q: filters.q } : {}),
          ...(cursor === undefined ? {} : { cursor }),
          limit: WORKSPACES_PAGE,
        },
      }),
  });

export const WORKSPACES_PAGE = 50;

/** `GET /product/workspaces/{namespace}/{account_id}`: the account drawer. */
export const workspaceQuery = (namespace: string, accountId: string) =>
  auxQueryOptions<WorkspaceDetail>({
    module: 'product',
    name: 'workspace',
    params: { namespace, accountId },
    fetch: (signal) =>
      moduleRequest<WorkspaceDetail>('GET', '/api/v1/product/workspaces/{namespace}/{account_id}', {
        pathParams: { namespace, account_id: accountId },
        signal,
      }),
  });

/** How often the Live events panel asks for what came since (PRD-07 PA-FR-39). */
export const LIVE_REFRESH_MS = 5_000;

export const metricSeriesQuery = (key: string, body: MetricQuery) =>
  auxQueryOptions<MetricQueryResponse>({
    module: 'product',
    name: 'metric-series',
    params: { key, body },
    fetch: (signal) =>
      moduleRequest<MetricQueryResponse>('POST', '/api/v1/analytics/metrics/{key}:query', {
        pathParams: { key },
        body,
        signal,
      }),
  });

export const adHocQuery = (body: AdHocQuery) =>
  auxQueryOptions<AdHocResult>({
    module: 'product',
    name: 'ad-hoc',
    params: { body },
    fetch: (signal) =>
      moduleRequest<AdHocResult>('POST', '/api/v1/analytics:query', { body, signal }),
  });

export interface AnnotationFilters {
  namespace?: string | undefined;
  from?: string | undefined;
  to?: string | undefined;
  kind?: string;
  ref?: string;
}

export const annotationsQuery = (filters: AnnotationFilters = {}) =>
  auxQueryOptions<AnnotationList>({
    module: 'product',
    name: 'annotations',
    params: { ...filters },
    fetch: (signal) =>
      moduleRequest<AnnotationList>('GET', '/api/v1/analytics/annotations', {
        signal,
        query: { ...filters, limit: 200 },
      }),
  });

/**
 * One page of the Changes table, newest first (`order=desc`): the first page, or the one after
 * `cursor`.
 */
export const annotationsPageQuery = (filters: AnnotationFilters, cursor: string | undefined) =>
  auxQueryOptions<AnnotationList>({
    module: 'product',
    name: 'annotations-page',
    params: { ...filters, cursor: cursor ?? null },
    fetch: (signal) =>
      moduleRequest<AnnotationList>('GET', '/api/v1/analytics/annotations', {
        signal,
        query: {
          ...filters,
          order: 'desc',
          ...(cursor === undefined ? {} : { cursor }),
          limit: PAGE_SIZE,
        },
      }),
  });

export const PAGE_SIZE = 200;

/** One annotation, for the drawer opened by `?annotation=` (it may not be in a loaded page). */
export const annotationQuery = (id: string) =>
  auxQueryOptions<Annotation>({
    module: 'product',
    name: 'annotation',
    params: { id },
    fetch: (signal) =>
      moduleRequest<Annotation>('GET', '/api/v1/analytics/annotations/{id}', {
        pathParams: { id },
        signal,
      }),
  });

/** `POST /api/v1/analytics/annotations`: a manual annotation (members). */
export async function createAnnotation(body: NewAnnotation): Promise<Annotation> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<Annotation>('POST', '/api/v1/analytics/annotations', {
        body,
        idempotencyKey: newIdempotencyKey(),
      }),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductAnnotations();
  }
}

/** `POST /api/v1/analytics/annotations/{id}:archive`: its creator or an admin. */
export async function archiveAnnotation(id: string): Promise<Annotation> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<Annotation>('POST', '/api/v1/analytics/annotations/{id}:archive', {
        pathParams: { id },
        idempotencyKey: newIdempotencyKey(),
      }),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductAnnotations();
  }
}

/** `POST /api/v1/analytics/impact:query`: readouts of one annotation, or "what moved". */
export const impactQuery = (body: ImpactQuery) =>
  auxQueryOptions<ImpactResponse>({
    module: 'product',
    name: 'impact',
    params: { body },
    fetch: (signal) =>
      moduleRequest<ImpactResponse>('POST', '/api/v1/analytics/impact:query', { body, signal }),
  });

export const dashboardsQuery = () =>
  auxQueryOptions<DashboardList>({
    module: 'product',
    name: 'dashboards',
    params: {},
    fetch: (signal) =>
      moduleRequest<DashboardList>('GET', '/api/v1/product/dashboards', { signal }),
  });

export const insightsQuery = () =>
  auxQueryOptions<InsightList>({
    module: 'product',
    name: 'insights',
    params: {},
    fetch: (signal) => moduleRequest<InsightList>('GET', '/api/v1/product/insights', { signal }),
  });

export { invalidateProduct };

/** `"<version>"`: the precondition the backend reads from `If-Match` (ADR-0004). */
export const ifMatch = (version: number): string => `"${String(version)}"`;

export interface InsightWrite {
  name?: string;
  query: Record<string, unknown>;
}

/** `PATCH /api/v1/product/insights/{id}`: a merge patch of the saved insight, guarded by its version. */
export async function updateInsight(
  insight: Pick<SavedInsight, 'id' | 'version'>,
  body: InsightWrite,
): Promise<SavedInsight> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<SavedInsight>('PATCH', '/api/v1/product/insights/{id}', {
        pathParams: { id: insight.id },
        body,
        ifMatch: ifMatch(insight.version),
        idempotencyKey: newIdempotencyKey(),
      }),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductInsights();
  }
}

/** `POST /api/v1/product/insights`: a new saved insight owned by the caller. */
export async function createInsight(
  body: { kind: SavedInsight['kind']; name: string; namespace: string } & Pick<
    InsightWrite,
    'query'
  >,
): Promise<SavedInsight> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<SavedInsight>('POST', '/api/v1/product/insights', {
        body,
        idempotencyKey: newIdempotencyKey(),
      }),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateProductInsights();
  }
}

/**
 * The ⌘K page "Find metric": the catalog's first 100 metrics as commands that open the metric's
 * page; the palette filters them by name, key, slug and tag as the user types.
 */
export async function findMetricCommands(signal: AbortSignal): Promise<Command[]> {
  const list = unwrap(
    await moduleRequest<MetricList>('GET', '/api/v1/analytics/catalog/metrics', {
      signal,
      query: { limit: 100 },
    }),
  );
  return list.items.map((m) => ({
    id: `product.metric-${m.key}`,
    title: m.name,
    keywords: [m.key, m.slug, ...m.tags],
    href: `/product/metrics/${m.key}` as const,
  }));
}
