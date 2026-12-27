import type { Paths } from '@wrapt/api-client/client';

/*
 * The Product analytics DTOs (DT6a E2). The analytics catalog, query and annotation types are not
 * re-exported by `@wrapt/api-client/platform` yet, so they are read off the generated `paths`
 * here: nothing is mirrored by hand, and a schema change breaks the build.
 */

type Json<Op> = Op extends {
  responses: { 200: { content: { 'application/json': infer T } } };
}
  ? T
  : never;
type JsonBody<Op> = Op extends { requestBody: { content: { 'application/json': infer T } } }
  ? T
  : never;

export type {
  Dashboard,
  IngestHealth,
  IngestReasonCount,
  IngestSdkVersion,
  Workspace,
  WorkspaceColumn,
  WorkspaceDetail,
  WorkspaceList,
  DashboardCard,
  DashboardList,
  InsightKind,
  InsightList,
  SavedInsight,
} from '@wrapt/api-client/platform';

export type AnnotationList = Json<Paths['/api/v1/analytics/annotations']['get']>;
export type Annotation = AnnotationList['items'][number];
export type NewAnnotation = JsonBody<Paths['/api/v1/analytics/annotations']['post']>;
export type MetricList = Json<Paths['/api/v1/analytics/catalog/metrics']['get']>;
export type MetricSummary = MetricList['items'][number];
export type MetricView = Json<Paths['/api/v1/analytics/catalog/metrics/{key}']['get']>;
export type MetricWarning = NonNullable<MetricView['warnings']>[number];
export type MetricQuery = JsonBody<Paths['/api/v1/analytics/metrics/{key}:query']['post']>;
export type MetricQueryResponse = Json<Paths['/api/v1/analytics/metrics/{key}:query']['post']>;
export type Series = MetricQueryResponse['series'][number];
export type Point = Series['points'][number];
export type AdHocQuery = JsonBody<Paths['/api/v1/analytics:query']['post']>;
export type AdHocResult = Json<Paths['/api/v1/analytics:query']['post']>;
export type DimensionList = Json<Paths['/api/v1/analytics/catalog/dimensions']['get']>;
export type Dimension = DimensionList['items'][number];
export type SeenEvent = Json<Paths['/api/v1/analytics/catalog/events']['get']>[number];
/** A catalog row: the registry's view of an event and what the last seven days show (DT6b I2). */
export type CatalogEvent = SeenEvent;
export type EventDefinition = Json<
  Paths['/api/v1/analytics/catalog/events/{namespace}/{name}']['get']
>;
export type EventStatus = EventDefinition['status'];
export type EventPropertyDef = EventDefinition['properties'][number];
export type UpdateEventDefinition = JsonBody<
  Paths['/api/v1/analytics/catalog/events/{namespace}/{name}']['patch']
>;
export type LiveResult = Extract<AdHocResult, { kind: 'live' }>;
export type LiveEvent = LiveResult['events'][number];
export type AnalyticsPropertyList = Json<Paths['/api/v1/analytics/properties']['get']>;
export type AnalyticsProperty = AnalyticsPropertyList['items'][number];
export type MetricFormat = NonNullable<MetricView['spec']['format']>;
export type Grain = NonNullable<MetricQuery['grain']>;

export type ImpactQuery = JsonBody<Paths['/api/v1/analytics/impact:query']['post']>;
export type ImpactResponse = Json<Paths['/api/v1/analytics/impact:query']['post']>;
export type ImpactReadout = ImpactResponse['items'][number];
export type ImpactStatus = ImpactReadout['status'];
export type ImpactWindow = NonNullable<ImpactReadout['pre']>;
export type Confounder = ImpactReadout['confounders'][number];
export type RestrictedChange = NonNullable<ImpactResponse['restricted']>[number];

/** The metric tab ranges in weeks (view bar control, PA-FR-26). */
export const RANGES = [4, 12, 26, 52] as const;
export type Range = (typeof RANGES)[number];

export type FunnelQuery = Extract<AdHocQuery, { kind: 'funnel' }>;
export type RetentionQuery = Extract<AdHocQuery, { kind: 'retention' }>;
export type EventSelector = FunnelQuery['steps'][number]['event'];
export type TimeRange = FunnelQuery['range'];
export type ReturnEvent = RetentionQuery['return'];
export type QueryFilter = NonNullable<FunnelQuery['filters']>[number];
export type FunnelResultRow = Extract<AdHocResult, { kind: 'funnel' }>['funnels'][number];
export type CohortResultRow = Extract<AdHocResult, { kind: 'retention' }>['cohorts'][number];

export type MetricUsages = Json<Paths['/api/v1/analytics/catalog/metrics/{key}/usages']['get']>;
export type MetricUsage = MetricUsages['items'][number];
export type MetricVersionList = Json<
  Paths['/api/v1/analytics/catalog/metrics/{key}/versions']['get']
>;
export type MetricVersion = MetricVersionList[number];
export type MetricStatus = MetricView['status'];
export type MetricSource = MetricView['source'];
export type MetricSpec = MetricView['spec'];
export type CreateMetric = JsonBody<Paths['/api/v1/analytics/catalog/metrics']['post']>;

export type TrendQuery = Extract<AdHocQuery, { kind: 'trend' }>;
export type BreakdownQuery = Extract<AdHocQuery, { kind: 'breakdown' }>;
export type SeriesDef = TrendQuery['series'][number];
export type TrendResult = Extract<AdHocResult, { kind: 'trend' }>;
export type BreakdownResult = Extract<AdHocResult, { kind: 'breakdown' }>;

export type Dropoff = NonNullable<Extract<AdHocResult, { kind: 'funnel' }>['dropoff']>;
