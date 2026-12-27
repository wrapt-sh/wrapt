import type { Paths } from '@wrapt/api-client/client';
import { toApiError } from '@wrapt/api-client/query';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';

/*
 * The shell's review API as the *Waiting for review* section uses it (AG7b D8): one proposal read
 * and the two decisions. A module may not reach into the shell's review screens, so this is the
 * same small client Notes has (`modules/notes/proposals.ts`); the decide handler is ADR-0090's.
 * Decisions carry the proposal's `version` as `If-Match`.
 */

export type Proposal =
  Paths['/api/v1/review/proposals/{key}']['get']['responses'][200]['content']['application/json'];
export type DiffDoc = NonNullable<Proposal['diff']>;
export type PatchRow = Extract<DiffDoc, { class: 'entity_patch' }>['rows'][number];

/** The closed rejection reasons, in the order the picker offers them (FR-36). */
export const REJECT_REASONS = [
  { value: 'wrong', label: 'Wrong' },
  { value: 'low_quality', label: 'Low quality' },
  { value: 'not_needed', label: 'Not needed' },
  { value: 'duplicate', label: 'Duplicate' },
  { value: 'other', label: 'Other' },
] as const;
export type RejectReasonCode = (typeof REJECT_REASONS)[number]['value'];

/** `['shell', 'aux', 'proposal', {key}]`: one proposal with its diff (the shell's own key). */
export const proposalQuery = (key: string) => ({
  ...auxQueryOptions<Proposal>({
    module: 'shell',
    name: 'proposal',
    params: { key },
    fetch: (signal) =>
      moduleRequest<Proposal>('GET', '/api/v1/review/proposals/{key}', {
        pathParams: { key },
        signal,
      }),
  }),
  // A decided proposal must not linger: the section drops it as soon as its state says so.
  gcTime: 0,
});

/** What the target holds now, as a `409 proposal_stale` reports it. */
export interface CurrentTarget {
  version: number;
  fields: Record<string, unknown>;
}

export type DecisionFailure =
  /** The target changed: show it against the proposal; approving again names its version. */
  | { kind: 'stale'; current: CurrentTarget | undefined; proposalVersion: number | undefined }
  /** `412`: the proposal itself changed; read it again and keep what was typed. */
  | { kind: 'changed' }
  /** `409`: it is no longer pending (someone decided it first). */
  | { kind: 'decided' }
  | { kind: 'forbidden' | 'not_found' | 'blocked' | 'failed'; message: string };

export type DecisionResult =
  { ok: true; proposal: Proposal } | { ok: false; failure: DecisionFailure };

export interface DecisionVars {
  key: string;
  /** The proposal's `version`: `If-Match`. */
  version: number;
  idempotencyKey: string;
}

const ifMatch = (version: number): string => `"${String(version)}"`;

function currentOf(problem: unknown): CurrentTarget | undefined {
  const current = (problem as { current?: unknown } | undefined)?.current;
  if (typeof current !== 'object' || current === null || Array.isArray(current)) return undefined;
  const c = current as { version?: unknown; fields?: unknown };
  if (
    typeof c.version !== 'number' ||
    !Number.isSafeInteger(c.version) ||
    c.version <= 0 ||
    typeof c.fields !== 'object' ||
    c.fields === null ||
    Array.isArray(c.fields)
  ) {
    return undefined;
  }
  return { version: c.version, fields: c.fields as Record<string, unknown> };
}

function etagVersion(response: Response): number | undefined {
  const tag = response.headers.get('ETag');
  if (tag === null || !/^"\d+"$/.test(tag)) return undefined;
  const version = Number(tag.slice(1, -1));
  return Number.isSafeInteger(version) ? version : undefined;
}

async function decide(
  action: 'approve' | 'reject',
  vars: DecisionVars,
  body: object,
): Promise<DecisionResult> {
  const result = await moduleRequest<Proposal>(
    'POST',
    action === 'approve'
      ? '/api/v1/review/proposals/{key}:approve'
      : '/api/v1/review/proposals/{key}:reject',
    {
      pathParams: { key: vars.key },
      body,
      ifMatch: ifMatch(vars.version),
      idempotencyKey: vars.idempotencyKey,
    },
  );
  if (result.error === undefined && result.response.ok && result.data !== undefined) {
    return { ok: true, proposal: result.data };
  }
  const error = toApiError(result);
  switch (error.kind) {
    case 'proposal_stale':
      return {
        ok: false,
        failure: {
          kind: 'stale',
          current: currentOf(error.problem),
          proposalVersion: etagVersion(result.response),
        },
      };
    case 'version_conflict':
      return { ok: false, failure: { kind: 'changed' } };
    case 'conflict':
      return { ok: false, failure: { kind: 'decided' } };
    case 'forbidden':
    case 'not_found':
      return { ok: false, failure: { kind: error.kind, message: error.message } };
    default:
      return { ok: false, failure: { kind: 'failed', message: error.message } };
  }
}

/** `PC-n:approve`; `edits` is `{field: value}` of a reviewer's change, `targetVersion` rebases. */
export function approveProposal(
  vars: DecisionVars & {
    edits?: Record<string, unknown> | undefined;
    targetVersion?: number | undefined;
  },
): Promise<DecisionResult> {
  return decide('approve', vars, {
    ...(vars.edits === undefined ? {} : { edits: vars.edits }),
    ...(vars.targetVersion === undefined ? {} : { target_version: vars.targetVersion }),
  });
}

/** `PC-n:reject` with the closed reason and an optional note. */
export function rejectProposal(
  vars: DecisionVars & { reason: RejectReasonCode; note: string },
): Promise<DecisionResult> {
  return decide('reject', vars, {
    reason_code: vars.reason,
    ...(vars.note === '' ? {} : { note: vars.note }),
  });
}
