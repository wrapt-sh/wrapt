import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { infiniteListQueryOptions } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import type { SendMessageBody, SendRequest, SendRequestPage, SentFilter } from './types';

/** What one send attempt carries: the minted `Idempotency-Key` and the body (never the key in the body). */
export interface SendAttempt {
  key: string;
  body: SendMessageBody;
}

/** Both endpoints of the mail contract (ADR-0110; the generated `outreach_messages_*` operations). */
const MESSAGES = '/api/v1/outreach/messages';

/** The compose dialog mints one key per attempt; a double click or a retry carries the same one. */
export const newMessageKey = (): string => newIdempotencyKey();

/**
 * `POST /api/v1/outreach/messages`. The key is ONLY the `Idempotency-Key` header (the server's
 * durable claim). A same-session replay of a completed key is the platform's `409 conflict`
 * (`completed_status` 201), never a 200. A `409` (`reason` `mail_not_enabled`, `reconnect_needed`,
 * `in_flight`), a `422` (a validation failure, or `idempotency_key_reused`: the key was used for another message), a `403`, a `503` and a network error throw an
 * `ApiError`; a provider outcome is a 201 with `status: 'failed'`.
 */
export async function sendMessage(
  api: PlatformApi,
  { key, body }: SendAttempt,
): Promise<SendRequest> {
  return unwrap(await api.request<SendRequest>('POST', MESSAGES, { body, idempotencyKey: key }));
}

/**
 * The options of the send mutation. `retry: false` is the point: a send that timed out may have
 * reached Gmail, so only the person's own click repeats it (ADR-0110 section 3, M1).
 */
export function sendMutationOptions(api: PlatformApi) {
  return {
    mutationFn: guardedMutationFn((attempt: SendAttempt) => sendMessage(api, attempt)),
    retry: false as const,
  };
}

/**
 * The closed domain `reason` of a problem (ADR-0004: closed `code` plus a `reason` extension),
 * for example `mail_not_enabled` on a `409 conflict`. Falls back to `code` for a mock or an older
 * server that put the name there.
 */
export function problemReason(error: unknown): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  return error.problem?.reason ?? error.code;
}

/**
 * Whether a send was refused because the person's Google connection lacks `gmail.send`
 * (`mail_not_enabled`) or Google needs reconnecting (`reconnect_needed`): the same reconnect prompt.
 */
export function isMailNotEnabled(error: unknown): boolean {
  const reason = problemReason(error);
  return reason === 'mail_not_enabled' || reason === 'reconnect_needed';
}

/**
 * Whether a `409` means the send may already have gone out: `in_flight`, or the platform's replay
 * refusal of a completed key (a `conflict` that is none of the named reasons, `completed_status`).
 */
export function isSendUncertain409(error: unknown): boolean {
  if (!(error instanceof ApiError) || error.status !== 409) return false;
  const reason = error.problem?.reason;
  return reason === 'in_flight' || (reason === undefined && error.problem?.code === 'conflict');
}

/** Page size of the Sent panel. */
export const SENT_PAGE_SIZE = 10;

/**
 * The caller's own sends, newest first, paged by `next_cursor`, optionally for one source
 * (`source_kind` + `source_ref`). Key: `['shell','list','mail_sent', filter]`.
 */
export function sentQuery(api: PlatformApi, filter: SentFilter = {}, limit = SENT_PAGE_SIZE) {
  return infiniteListQueryOptions({
    module: 'shell',
    collection: 'mail_sent',
    params: filter,
    initialPageParam: null as string | null,
    fetch: (cursor, signal) =>
      api.request<SendRequestPage>('GET', MESSAGES, {
        signal,
        query: {
          limit,
          source_kind: filter.sourceKind,
          source_ref: filter.sourceRef,
          project: filter.project,
          cursor: cursor ?? undefined,
        },
      }),
    getNextPageParam: (page: SendRequestPage) => page.next_cursor ?? undefined,
  });
}
