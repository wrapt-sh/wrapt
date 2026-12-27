import type { Paths } from '@wrapt/api-client/client';
import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { auxQueryOptions, listQueryOptions, moduleRequest } from '@/shell/sdk';

/*
 * SV8b's review API as the Agent edits tab uses it (WK2b D11): the pending `notes.edit` proposals
 * of one page (a list without `diff`), each proposal's detail (with it) and the three decisions.
 * Decisions carry the detail's `version` as `If-Match` (ADR-0090 part 2).
 */

export type ProposalDetail =
  Paths['/api/v1/review/proposals/{key}']['get']['responses'][200]['content']['application/json'];
type ProposalPage =
  Paths['/api/v1/review/proposals']['get']['responses'][200]['content']['application/json'];
export type ProposalListItem = ProposalPage['items'][number];

/** SV8b's closed `RejectReason`, in the order the form offers them. */
export const REJECT_REASONS = [
  { value: 'wrong', label: 'Wrong' },
  { value: 'low_quality', label: 'Low quality' },
  { value: 'not_needed', label: 'Not needed' },
  { value: 'duplicate', label: 'Duplicate' },
  { value: 'other', label: 'Other' },
] as const;
export type RejectReasonCode = (typeof REJECT_REASONS)[number]['value'];

/** At most this many pending proposals of one page are shown. */
const PENDING_LIMIT = 50;

/** `['shell', 'list', 'proposals', {target, kind, state}]`: the page's pending note edits. */
export const pendingProposalsQuery = (ref: string) =>
  listQueryOptions<ProposalPage>({
    module: 'shell',
    collection: 'proposals',
    params: { target: ref, kind: 'notes.edit', state: 'pending' },
    fetch: (signal) =>
      moduleRequest<ProposalPage>('GET', '/api/v1/review/proposals', {
        query: { target: ref, kind: 'notes.edit', state: 'pending', limit: PENDING_LIMIT },
        signal,
      }),
  });

/** `['shell', 'aux', 'proposal', key]`: one proposal with its diff. */
export const proposalQuery = (key: string) =>
  auxQueryOptions<ProposalDetail>({
    module: 'shell',
    name: 'proposal',
    params: key,
    fetch: (signal) =>
      moduleRequest<ProposalDetail>('GET', '/api/v1/review/proposals/{key}', {
        pathParams: { key },
        signal,
      }),
  });

const ifMatch = (version: number): string => `"${String(version)}"`;

export interface DecisionVars {
  key: string;
  /** The detail's `version`. */
  version: number;
  idempotencyKey: string;
}

/** `PC-n:approve` against the target version the proposal was made for (SV8b `ApproveBody`). */
export async function approveProposal(
  vars: DecisionVars & { targetVersion: number | null },
): Promise<ProposalDetail> {
  return unwrap(
    await moduleRequest<ProposalDetail>('POST', '/api/v1/review/proposals/{key}:approve', {
      pathParams: { key: vars.key },
      ifMatch: ifMatch(vars.version),
      body: vars.targetVersion === null ? {} : { target_version: vars.targetVersion },
      idempotencyKey: vars.idempotencyKey,
    }),
  );
}

/** `PC-n:reject` (SV8b `RejectBody`). */
export async function rejectProposal(
  vars: DecisionVars & { reason: RejectReasonCode; note: string },
): Promise<ProposalDetail> {
  return unwrap(
    await moduleRequest<ProposalDetail>('POST', '/api/v1/review/proposals/{key}:reject', {
      pathParams: { key: vars.key },
      ifMatch: ifMatch(vars.version),
      body: { reason_code: vars.reason, ...(vars.note === '' ? {} : { note: vars.note }) },
      idempotencyKey: vars.idempotencyKey,
    }),
  );
}

/** `PC-n:revert`: all or nothing; `409 revert_conflict` names the blocks edited since. */
export async function revertProposal(vars: DecisionVars): Promise<ProposalDetail> {
  return unwrap(
    await moduleRequest<ProposalDetail>('POST', '/api/v1/review/proposals/{key}:revert', {
      pathParams: { key: vars.key },
      ifMatch: ifMatch(vars.version),
      body: {},
      idempotencyKey: vars.idempotencyKey,
    }),
  );
}

export const newDecisionKey = newIdempotencyKey;
