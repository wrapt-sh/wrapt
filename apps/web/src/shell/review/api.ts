import type { Paths } from '@wrapt/api-client/client';
import { ApiError, parseQueryKey, toApiError, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions } from '@/data/bound-queries';
import { getDataLayer } from '@/data/current';
import type { DataLayer } from '@/data/layer';
import { invalidateInbox } from '@/shell/inbox/api';
import { currentFields } from './model';

type GeneratedProposal =
  Paths['/api/v1/review/proposals/{key}']['get']['responses'][200]['content']['application/json'];
/** The generated proposal; an `outbound_action` diff carries `sender`, `subject` and `cc` (ADR-0110). */
export type DiffDoc = NonNullable<GeneratedProposal['diff']>;
export type Proposal = GeneratedProposal;
export type ProposalPage =
  Paths['/api/v1/review/proposals']['get']['responses'][200]['content']['application/json'];
export type ProposalState = Proposal['state'];
export type ProposalClass = Proposal['class'];
export type RejectReason = NonNullable<NonNullable<Proposal['decision']>['reason_code']>;
export type ApproveBody =
  Paths['/api/v1/review/proposals/{key}:approve']['post']['requestBody']['content']['application/json'];
export type RejectBody =
  Paths['/api/v1/review/proposals/{key}:reject']['post']['requestBody']['content']['application/json'];
export type RetryBody =
  Paths['/api/v1/review/proposals/{key}:retry']['post']['requestBody']['content']['application/json'];
export type RevertBody =
  Paths['/api/v1/review/proposals/{key}:revert']['post']['requestBody']['content']['application/json'];
export type ProposalAction = 'approve' | 'reject' | 'retry' | 'revert';

export interface ReviewFilters {
  scope: 'mine' | 'all';
  state: 'pending' | 'any' | ProposalState;
  kind?: string;
  target?: string;
  source?: string;
  loop?: string;
}

/** Whitelist URL filters: the Inbox never requests test proposals (D11a). */
export function listParams(filters: ReviewFilters): Record<string, string> {
  return {
    ...(filters.scope === 'mine' ? { reviewer: 'me' } : {}),
    ...(filters.state === 'any' ? {} : { state: filters.state }),
    ...(filters.kind ? { kind: filters.kind } : {}),
    ...(filters.target ? { target: filters.target } : {}),
    ...(filters.source ? { source: filters.source } : {}),
  };
}

export function proposalListQuery(api: PlatformApi, filters: ReviewFilters, limit = 50) {
  const params = listParams(filters);
  return {
    ...infiniteListQueryOptions({
      module: 'shell',
      collection: 'proposals',
      params,
      initialPageParam: null as string | null,
      fetch: (cursor, signal) =>
        api.request<ProposalPage>('GET', '/api/v1/review/proposals', {
          signal,
          query: { ...params, limit, cursor: cursor ?? undefined },
        }),
      getNextPageParam: (page: ProposalPage) => page.next_cursor ?? undefined,
    }),
    gcTime: 0,
  };
}

/** D3: a detail must not share the entity ledger with incomplete list rows. */
export function proposalQuery(api: PlatformApi, key: string) {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'proposal',
      params: { key },
      fetch: (signal) =>
        api.request<Proposal>('GET', '/api/v1/review/proposals/{key}', {
          signal,
          pathParams: { key },
        }),
    }),
    gcTime: 0,
  };
}

export function proposalRefetchInterval(proposal: Proposal): 3000 | false {
  return proposal.op != null || proposal.state === 'approved' ? 3000 : false;
}

function etagVersion(response: Response): number | undefined {
  const tag = response.headers.get('ETag');
  if (tag === null || !/^"\d+"$/.test(tag)) return undefined;
  const version = Number(tag.slice(1, -1));
  return Number.isSafeInteger(version) ? version : undefined;
}

/** Preserve the HTTP problem and the recovery version, which a stale approval increments. */
export class DecisionError extends ApiError {
  readonly etagVersion: number | undefined;
  constructor(error: ApiError, version?: number) {
    super({
      kind: error.kind,
      status: error.status,
      message: error.message,
      cause: error,
      ...(error.code === undefined ? {} : { code: error.code }),
      ...(error.problem === undefined ? {} : { problem: error.problem }),
      ...(error.retryAfterMs === undefined ? {} : { retryAfterMs: error.retryAfterMs }),
    });
    this.name = 'DecisionError';
    this.etagVersion = version;
  }
}

/** A response acknowledges the decision; the caller invalidates reads instead of caching it. */
export async function decide(
  api: PlatformApi,
  key: string,
  action: ProposalAction,
  options: {
    body: ApproveBody | RejectBody | RetryBody | RevertBody;
    version: number;
    idempotencyKey: string;
  },
): Promise<{ proposal: Proposal; etag: number | undefined }> {
  let version: number | undefined;
  try {
    const result = await api.request<Proposal>('POST', `/api/v1/review/proposals/{key}:${action}`, {
      pathParams: { key },
      body: options.body,
      ifMatch: `"${String(options.version)}"`,
      idempotencyKey: options.idempotencyKey,
    });
    version = etagVersion(result.response);
    return { proposal: unwrap(result), etag: version };
  } catch (error) {
    throw new DecisionError(toApiError(error), version);
  }
}

export type DecisionFailure =
  | {
      kind: 'stale';
      current: unknown;
      currentFields?: Record<string, unknown>;
      currentVersion?: number;
      recoveryVersion?: number;
    }
  | { kind: 'revert_conflict'; current: unknown; currentFields?: Record<string, unknown> }
  | { kind: 'version_conflict' | 'conflict' | 'forbidden' | 'not_found' | 'retryable' | 'blocked' }
  /** `409 conflict`, `reason: mail_not_enabled` or `reconnect_needed` (ADR-0110): the proposal stays pending; the person reconnects Google. */
  | { kind: 'mail_not_enabled' }
  /** `409 conflict`, `reason: retry_refused`: a send with an unknown outcome is never retried. */
  | { kind: 'retry_refused' }
  | { kind: 'validation'; detail?: string };

export function classifyDecisionError(error: unknown): DecisionFailure {
  const e = toApiError(error);
  if (e.kind === 'offline' || e.kind === 'maintenance') return { kind: 'blocked' };
  const current = e.problem?.current,
    snapshot = currentFields(current);
  if (e.code === 'proposal_stale' || e.kind === 'proposal_stale') {
    return {
      kind: 'stale',
      current,
      ...(snapshot ? { currentFields: snapshot.fields, currentVersion: snapshot.version } : {}),
      ...(e instanceof DecisionError && e.etagVersion !== undefined
        ? { recoveryVersion: e.etagVersion }
        : {}),
    };
  }
  const reason = e.problem?.reason;
  if (
    reason === 'mail_not_enabled' ||
    reason === 'reconnect_needed' ||
    e.code === 'mail_not_enabled'
  )
    return { kind: 'mail_not_enabled' };
  if (reason === 'retry_refused') return { kind: 'retry_refused' };
  if (e.code === 'revert_conflict')
    return {
      kind: 'revert_conflict',
      current,
      ...(snapshot ? { currentFields: snapshot.fields } : {}),
    };
  if (
    e.kind === 'version_conflict' ||
    e.kind === 'conflict' ||
    e.kind === 'forbidden' ||
    e.kind === 'not_found'
  )
    return { kind: e.kind };
  if (e.retryable) return { kind: 'retryable' };
  return {
    kind: 'validation',
    ...(e.problem?.detail === undefined ? {} : { detail: e.problem.detail }),
  };
}

export async function invalidateReview(layer: DataLayer = getDataLayer()): Promise<void> {
  await Promise.all([
    layer.readEpochs.invalidate({
      predicate: ({ queryKey }) => {
        const key = parseQueryKey(queryKey);
        return (
          key?.module === 'shell' &&
          ((key.kind === 'list' && key.collection === 'proposals') ||
            (key.kind === 'aux' && key.name === 'proposal'))
        );
      },
    }),
    invalidateInbox(layer),
  ]);
}
