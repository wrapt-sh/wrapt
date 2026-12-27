import { newIdempotencyKey, parseQueryKey, unwrap } from '@wrapt/api-client/query';
import { guardedMutationFn, invalidateQueries } from '@/shell/sdk';
import { moduleRequest } from './project-scope';
import type { HttpMethod, PlatformPath } from '@/shell/sdk';
import type {
  CreateBody,
  DecideBody,
  DecideResult,
  Experiment,
  ExtendBody,
  IterateBody,
  Flag,
  KillBody,
  ManualBody,
  PlanBody,
  PlanResult,
  PropertyAa,
  QaBody,
  RejectBody,
  RestoreBody,
  RulesBody,
  ReplanBody,
  ResultSnapshot,
  SetAaBody,
  StopBody,
  UpdateBody,
} from './types';

/*
 * The writes of the A/B screens (DT10b B4). Each one is a guarded request (offline and maintenance
 * stop it before the network), the result unwrapped, and every A/B read refreshed afterwards, also
 * when the write failed (a `412` or `409` then shows the fresh state). The version of the
 * experiment goes as `If-Match`, so a stale pane gets a conflict, not an overwrite.
 */

/** Refreshes every A/B entity, list and auxiliary read (results, checklist, pickers). */
export function invalidateAb(): Promise<void> {
  return invalidateQueries({
    predicate: (query) => parseQueryKey(query.queryKey)?.module === 'ab',
  });
}

interface Send {
  pathParams?: Record<string, string>;
  body?: unknown;
  version?: number | undefined;
}

async function command<T>(method: HttpMethod, path: PlatformPath, o: Send = {}): Promise<T> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<T>(method, path, {
        ...(o.pathParams === undefined ? {} : { pathParams: o.pathParams }),
        ...(o.body === undefined ? {} : { body: o.body }),
        ...(o.version === undefined ? {} : { ifMatch: `"${String(o.version)}"` }),
        idempotencyKey: newIdempotencyKey(),
      }),
    )(undefined);
    return unwrap(result);
  } finally {
    await invalidateAb();
  }
}

/** `POST /api/v1/ab`: a new draft. */
export const createExperiment = (body: CreateBody) =>
  command<Experiment>('POST', '/api/v1/ab', { body });

/** `PATCH /api/v1/ab/{key}`: a merge patch of the draft's fields. */
export const patchExperiment = (key: string, body: UpdateBody, version: number) =>
  command<Experiment>('PATCH', '/api/v1/ab/{key}', { pathParams: { key }, body, version });

/** `POST /api/v1/ab:plan`: the power calculator; with `experiment` it writes the plan to that draft. */
export const planSample = (body: PlanBody) =>
  command<PlanResult>('POST', '/api/v1/ab:plan', { body });

const verb = (
  path: '/api/v1/ab/{key}:submit' | '/api/v1/ab/{key}:approve' | '/api/v1/ab/{key}:start',
  key: string,
  version: number,
) => command<Experiment>('POST', path, { pathParams: { key }, version });

export const submitExperiment = (key: string, version: number) =>
  verb('/api/v1/ab/{key}:submit', key, version);
export const approveExperiment = (key: string, version: number) =>
  verb('/api/v1/ab/{key}:approve', key, version);
export const startExperiment = (key: string, version: number) =>
  verb('/api/v1/ab/{key}:start', key, version);

export const rejectExperiment = (key: string, body: RejectBody, version: number) =>
  command<Experiment>('POST', '/api/v1/ab/{key}:reject', { pathParams: { key }, body, version });

export const stopExperiment = (key: string, body: StopBody, version: number) =>
  command<Experiment>('POST', '/api/v1/ab/{key}:stop', { pathParams: { key }, body, version });

export const qaCheck = (key: string, body: QaBody, version: number) =>
  command<Experiment>('POST', '/api/v1/ab/{key}:qa', { pathParams: { key }, body, version });

export const decideExperiment = (key: string, body: DecideBody, version: number) =>
  command<DecideResult>('POST', '/api/v1/ab/{key}:decide', { pathParams: { key }, body, version });

/** `POST /api/v1/ab/{key}:iterate`: the draft prefilled from a decided test (origin and `iterates` link). */
export const iterateExperiment = (key: string, body: IterateBody = {}) =>
  command<Experiment>('POST', '/api/v1/ab/{key}:iterate', { pathParams: { key }, body });

export const extendExperiment = (key: string, body: ExtendBody, version: number) =>
  command<Experiment>('POST', '/api/v1/ab/{key}:extend', { pathParams: { key }, body, version });

export const replanExperiment = (key: string, body: ReplanBody, version: number) =>
  command<Experiment>('POST', '/api/v1/ab/{key}:replan', { pathParams: { key }, body, version });

/** `PATCH /api/v1/ab/{key}/manual-results`: the entered numbers; answers the computed snapshot. */
export const putManualResults = (key: string, body: ManualBody) =>
  command<ResultSnapshot>('PATCH', '/api/v1/ab/{key}/manual-results', {
    pathParams: { key },
    body,
  });

/** `PATCH /api/v1/ab/properties/{property}/aa`: record or waive the property's A/A test. */
export const setPropertyAa = (property: string, body: SetAaBody) =>
  command<PropertyAa>('PATCH', '/api/v1/ab/properties/{property}/aa', {
    pathParams: { property },
    body,
  });

/** `PATCH /api/v1/ab/flags/{key}/rules/{environment}`: replaces the hand-written rules of one environment. */
export const setFlagRules = (key: string, environment: string, body: RulesBody, version: number) =>
  command<Flag>('PATCH', '/api/v1/ab/flags/{key}/rules/{environment}', {
    pathParams: { key, environment },
    body,
    version,
  });

/** `POST /api/v1/ab/flags/{key}:kill`: the kill switch of one environment (reviewers and admins). */
export const killFlag = (key: string, body: KillBody, version: number) =>
  command<Flag>('POST', '/api/v1/ab/flags/{key}:kill', { pathParams: { key }, body, version });

/** `POST /api/v1/ab/flags/{key}:restore`: clears the kill switch of one environment. */
export const restoreFlag = (key: string, body: RestoreBody, version: number) =>
  command<Flag>('POST', '/api/v1/ab/flags/{key}:restore', { pathParams: { key }, body, version });

/** `POST /api/v1/ab/flags/{key}:archive`: archives a flag no running test uses. */
export const archiveFlag = (key: string, version: number) =>
  command<Flag>('POST', '/api/v1/ab/flags/{key}:archive', { pathParams: { key }, version });
