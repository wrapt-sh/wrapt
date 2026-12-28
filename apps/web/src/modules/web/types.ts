import type { Paths } from '@wrapt/api-client/client';
/** The web analytics DTOs the screens use: the generated OpenAPI types (`@wrapt/api-client/platform`). */
export type {
  BuyingSignalRef,
  CompanyDay,
  CompanyDetail,
  CompanyPageViews,
  CompanyPerson,
  CompanyRef,
  CompanyVisitRow,
  CompanyVisits,
  VisitorSession,
  VisitorTouch,
  VisitorView,
  ConsentMode,
  CreateGoal,
  CreateVirtualEvent,
  EventDefinition,
  Goal,
  GoalDefinition,
  GoalKind,
  HostEntry,
  Live,
  LiveEvent,
  EventRowKind,
  EventsTab,
  EventsTabEvent,
  EventsTabGoal,
  GoalMetricRef,
  MetricUsageRef,
  MatchFilter,
  MatchOp,
  Overview,
  PathDefinition,
  RuleField,
  UpdateGoal,
  UpdateVirtualEvent,
  VirtualEvent,
  VirtualEventBase,
  VirtualEventDefinition,
  VirtualEventRule,
  WebProperty,
} from '@wrapt/api-client/platform';

export const TABS = ['overview', 'companies', 'events'] as const;
export type Tab = (typeof TABS)[number];

/** The `200` JSON body of an operation. */
type Json<Op> = Op extends {
  responses: { 200: { content: { 'application/json': infer T } } };
}
  ? T
  : never;

/** The properties of `GET /api/v1/web/properties`, and whose data the countries of visits are. */
export type WebPropertyList = Json<Paths['/api/v1/web/properties']['get']>;

/** A product annotation (C3/WK, `GET /api/v1/analytics/annotations`), drawn on the Overview chart. */
export type Annotation = Json<Paths['/api/v1/analytics/annotations']['get']>['items'][number];
