import type { Paths } from '@wrapt/api-client/client';

/* The A/B DTOs the mocks need, read off the generated `Paths`. Mocks must not import from modules (the boundary rule), so this mirrors the names in `modules/ab/types.ts`. */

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

export type ExperimentResults = Ok<Paths['/api/v1/ab/{key}/results']['get']>;
export type ResultSnapshot = ExperimentResults['snapshots'][number];
export type Checklist = Ok<Paths['/api/v1/ab/{key}/checklist']['get']>;
export type FlagPage = Ok<Paths['/api/v1/ab/flags']['get']>;
export type Flag = Ok<Paths['/api/v1/ab/flags/{key}']['get']>;
export type FlagEnvironment = Flag['environments'][number];
export type FlagChange = Ok<Paths['/api/v1/ab/flags/{key}/changes']['get']>[number];
type Body<Op> = Op extends { requestBody: { content: { 'application/json': infer B } } }
  ? B
  : never;
export type ManualBody = Body<Paths['/api/v1/ab/{key}/manual-results']['patch']>;
export type ManualMetric = ManualBody['metrics'][number];
