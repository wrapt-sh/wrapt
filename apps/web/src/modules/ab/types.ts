import type { Paths } from '@wrapt/api-client/client';

/*
 * The A/B Tests DTOs are the generated OpenAPI types (DT10a), read off `Paths` the way the other
 * modules do it: this file names each one once. Nothing is hand-mirrored from the Rust code.
 */

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;
type Ok<Op> = Op extends { responses: { 200: infer R } } ? Json<R> : never;

/** `GET /ab`: a page of registry rows (also the per-task summary). */
type WirePage = Ok<Paths['/api/v1/ab']['get']>;
type WireSummary = WirePage['items'][number];
export type DecisionOutcome = NonNullable<WireSummary['decision']>;
/**
 * A registry row. The wire row's `decision` is the outcome string, while the full experiment's
 * `decision` is an object; both land in one entity cache entry, so the row's field is renamed to
 * `decision_outcome` on the way in (requests.ts) and never overwrites the full decision.
 */
export type ExperimentSummary = Omit<WireSummary, 'decision'> & {
  decision_outcome?: DecisionOutcome | null;
};
export type ExperimentPage = Omit<WirePage, 'items'> & { items: ExperimentSummary[] };
export type ExperimentStatus = ExperimentSummary['status'];
export type PrimarySummary = NonNullable<ExperimentSummary['primary_result']>;

/** `GET /ab/{key}`: the experiment with variants, metrics, links and decision. */
export type Experiment = Ok<Paths['/api/v1/ab/{key}']['get']>;
export type Variant = Experiment['variants'][number];
export type ExperimentMetric = Experiment['metrics'][number];
export type ExperimentLink = Experiment['links'][number];
export type ExperimentDecision = NonNullable<Experiment['decision']>;

/** `GET /ab/{key}/results`: health, alerts, exposure series and snapshots. */
export type ExperimentResults = Ok<Paths['/api/v1/ab/{key}/results']['get']>;
export type ExperimentHealth = NonNullable<ExperimentResults['health']>;
export type ResultSnapshot = ExperimentResults['snapshots'][number];
export type MetricResult = ResultSnapshot['stats']['metrics'][number];
export type ComparisonResult = MetricResult['comparisons'][number];
export type ExposureSeries = ExperimentResults['series'][number];
export type ExperimentAlert = ExperimentResults['alerts'][number];

/** `GET /ab/{key}/checklist`: the launch checklist of a draft. */
export type Checklist = Ok<Paths['/api/v1/ab/{key}/checklist']['get']>;
export type ChecklistItem = Checklist['items'][number];

/** `GET /ab/flags` and `GET /ab/flags/{key}`. */
export type FlagPage = Ok<Paths['/api/v1/ab/flags']['get']>;
export type FlagSummary = FlagPage['items'][number];
export type Flag = Ok<Paths['/api/v1/ab/flags/{key}']['get']>;
export type FlagEnvironment = Flag['environments'][number];
export type FlagRule = FlagEnvironment['rules'][number];
export type FlagChange = Ok<Paths['/api/v1/ab/flags/{key}/changes']['get']>[number];

type Body<Op> = Op extends { requestBody: { content: { 'application/json': infer B } } }
  ? B
  : never;

/** The request bodies of the writes (DT10b B4). */
export type CreateBody = Body<Paths['/api/v1/ab']['post']>;
export type UpdateBody = Body<Paths['/api/v1/ab/{key}']['patch']>;
export type PlanBody = Body<Paths['/api/v1/ab:plan']['post']>;
export type PlanResult = Ok<Paths['/api/v1/ab:plan']['post']>;
export type DecideBody = Body<Paths['/api/v1/ab/{key}:decide']['post']>;
export type DecideResult = Ok<Paths['/api/v1/ab/{key}:decide']['post']>;
export type IterateBody = Body<Paths['/api/v1/ab/{key}:iterate']['post']>;
export type ExtendBody = Body<Paths['/api/v1/ab/{key}:extend']['post']>;
export type ReplanBody = Body<Paths['/api/v1/ab/{key}:replan']['post']>;
export type StopBody = Body<Paths['/api/v1/ab/{key}:stop']['post']>;
export type StopReason = StopBody['reason'];
export type RejectBody = Body<Paths['/api/v1/ab/{key}:reject']['post']>;
export type QaBody = Body<Paths['/api/v1/ab/{key}:qa']['post']>;
export type ManualBody = Body<Paths['/api/v1/ab/{key}/manual-results']['patch']>;
export type ManualMetric = ManualBody['metrics'][number];
export type ManualArm = ManualMetric['arms'][number];
export type NewMetric = NonNullable<UpdateBody['metrics']>[number];
export type NewVariant = NonNullable<UpdateBody['variants']>[number];
export type RulesBody = Body<Paths['/api/v1/ab/flags/{key}/rules/{environment}']['patch']>;
export type NewFlagRule = RulesBody['rules'][number];
export type KillBody = Body<Paths['/api/v1/ab/flags/{key}:kill']['post']>;
export type RestoreBody = Body<Paths['/api/v1/ab/flags/{key}:restore']['post']>;
export type PropertyAa = Ok<Paths['/api/v1/ab/properties/{property}/aa']['get']>;
export type SetAaBody = Body<Paths['/api/v1/ab/properties/{property}/aa']['patch']>;

/** The pickers of the editors: catalog metrics (C3), analytics properties, tasks, audiences. */
export type CatalogMetricPage = Ok<Paths['/api/v1/analytics/catalog/metrics']['get']>;
export type CatalogMetric = CatalogMetricPage['items'][number];
export type PropertyPage = Ok<Paths['/api/v1/analytics/properties']['get']>;
export type AnalyticsProperty = PropertyPage['items'][number];
export type TaskPage = Extract<Ok<Paths['/api/v1/tasks']['get']>, { items: unknown[] }>;
export type TaskRow = TaskPage['items'][number];
export type AudiencePage = Ok<Paths['/api/v1/ab/audiences']['get']>;

/** The list's tabs (mockup `expFilter`; the API's `view` parameter). */
export const TABS = ['running', 'drafts', 'past', 'all'] as const;
export type Tab = (typeof TABS)[number];
