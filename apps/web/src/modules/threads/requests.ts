import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { Paths } from '@wrapt/api-client/client';
import { moduleRequest } from '@/shell/sdk';
import type {
  AcceptPooled,
  AddContext,
  AddMember,
  AddPrLink,
  ApprovalView,
  ContextRefView,
  ContinueOnRunner,
  ContinueOnRunnerResult,
  CreateBucket,
  CreateThread,
  EventsPage,
  FinishThread,
  MemberView,
  MessagePosted,
  PoolBucket,
  PooledAcceptance,
  PrLinkView,
  RequestHandover,
  ResolveApproval,
  SendMessage,
  SetCredential,
  SwitchDriver,
  Thread,
  ThreadPatch,
  UpdateBucket,
} from './types';

/*
 * The mutations and the one-off reads of the module (AG6b D4). Every request goes through the
 * SDK's `moduleRequest`, which adds an `Idempotency-Key` to each write (pass one to keep it across
 * retries). The routes that take an `If-Match` (patch, suspend, resume, retry, stop, finish,
 * continueOnRunner, interrupt, switchDriver, bucket update) get it from the version the caller last read: a 412
 * means the thread changed (refetch), a 428 is a bug (always send it).
 */

const ifMatch = (version: number): string => `"${String(version)}"`;
const thread = (key: string) => ({ key });

/** `GET /api/v1/threads/{key}`: the thread as it is now (its version, for a write that follows). */
export async function getThread(key: string): Promise<Thread> {
  return unwrap(
    await moduleRequest<Thread>('GET', '/api/v1/threads/{key}', { pathParams: thread(key) }),
  );
}

/** `POST /api/v1/threads`: starts a thread, or queues it. */
export async function createThread(
  body: CreateThread,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Thread> {
  return unwrap(await moduleRequest<Thread>('POST', '/api/v1/threads', { body, idempotencyKey }));
}

/** `PATCH /api/v1/threads/{key}` for `useOptimisticPatch` (merge-patch with `If-Match`). */
export const patchThread = (
  key: string,
  body: ThreadPatch,
  idempotencyKey: string,
  version: number,
) =>
  moduleRequest<Thread>('PATCH', '/api/v1/threads/{key}', {
    pathParams: thread(key),
    body,
    idempotencyKey,
    ifMatch: ifMatch(version),
  });

type VersionedVerb = ':suspend' | ':resume' | ':retry' | ':stop';

const versionedVerb =
  (verb: VersionedVerb) =>
  async (
    key: string,
    version: number,
    idempotencyKey: string = newIdempotencyKey(),
  ): Promise<Thread> =>
    unwrap(
      await moduleRequest<Thread>('POST', `/api/v1/threads/{key}${verb}`, {
        pathParams: thread(key),
        idempotencyKey,
        ifMatch: ifMatch(version),
      }),
    );

/** `POST /api/v1/threads/{key}:suspend` */
export const suspendThread = versionedVerb(':suspend');
/** `POST /api/v1/threads/{key}:resume`; the thread may come back queued. */
export const resumeThread = versionedVerb(':resume');
/** `POST /api/v1/threads/{key}:retry` (a failed thread). */
export const retryThread = versionedVerb(':retry');
/** `POST /api/v1/threads/{key}:stop`: the kill switch. */
export const stopThread = versionedVerb(':stop');
/** `POST /api/v1/threads/{key}:interrupt`: stops the running turn without sending (D7); 204. */
export async function interruptThread(
  key: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('POST', '/api/v1/threads/{key}:interrupt', {
      pathParams: thread(key),
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/{key}:finish`; `409 uncommitted_changes` is retried with `force: true`. */
export async function finishThread(
  key: string,
  version: number,
  body: FinishThread,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Thread> {
  return unwrap(
    await moduleRequest<Thread>('POST', '/api/v1/threads/{key}:finish', {
      pathParams: thread(key),
      body,
      idempotencyKey,
      ifMatch: ifMatch(version),
    }),
  );
}

/**
 * `POST /api/v1/threads/{key}:continueOnRunner` (OV4e): the owner of a thread that waits for its
 * runner picks another. `moved` is the same thread (version bumped); `continued` is a NEW thread.
 */
export async function continueOnRunner(
  key: string,
  runner: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<ContinueOnRunnerResult> {
  const body: ContinueOnRunner = { runner };
  return unwrap(
    await moduleRequest<ContinueOnRunnerResult>('POST', '/api/v1/threads/{key}:continueOnRunner', {
      pathParams: thread(key),
      body,
      idempotencyKey,
      ifMatch: ifMatch(version),
    }),
  );
}

/** `POST /api/v1/threads/{key}:switchDriver` (D8): 204; the `driver` field changes later. */
export async function switchDriver(
  key: string,
  body: SwitchDriver,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('POST', '/api/v1/threads/{key}:switchDriver', {
      pathParams: thread(key),
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/{key}:handover`: asks another person to take the thread over. */
export async function requestHandover(
  key: string,
  body: RequestHandover,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Thread> {
  return unwrap(
    await moduleRequest<Thread>('POST', '/api/v1/threads/{key}:handover', {
      pathParams: thread(key),
      body,
      idempotencyKey,
    }),
  );
}

const handoverVerb =
  (verb: ':handoverAccept' | ':handoverDecline') =>
  async (key: string, idempotencyKey: string = newIdempotencyKey()): Promise<Thread> =>
    unwrap(
      await moduleRequest<Thread>('POST', `/api/v1/threads/{key}${verb}`, {
        pathParams: thread(key),
        idempotencyKey,
      }),
    );

/** `POST /api/v1/threads/{key}:handoverAccept`; `409 no_eligible_seat` if the new owner has no seat. */
export const acceptHandover = handoverVerb(':handoverAccept');
/** `POST /api/v1/threads/{key}:handoverDecline`; the owner uses it to withdraw. */
export const declineHandover = handoverVerb(':handoverDecline');

/** `POST /api/v1/threads/{key}/messages`: 201 with the event's `seq` and whether the console holds the agent. */
export async function sendMessage(
  key: string,
  body: SendMessage,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MessagePosted> {
  return unwrap(
    await moduleRequest<MessagePosted>('POST', '/api/v1/threads/{key}/messages', {
      pathParams: thread(key),
      body,
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/threads/{key}/messages/{seq}:resend`: sends a message again that may not have
 * reached the agent (`message.undelivered`); resumes a suspended thread.
 */
export async function resendMessage(
  key: string,
  seq: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MessagePosted> {
  return unwrap(
    await moduleRequest<MessagePosted>('POST', '/api/v1/threads/{key}/messages/{seq}:resend', {
      pathParams: { key, seq: String(seq) },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/{key}:presence`: at most once a minute (THR-FR-101). */
export async function presence(key: string): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('POST', '/api/v1/threads/{key}:presence', {
      pathParams: thread(key),
      body: { kind: 'input' },
    }),
  );
}

/** `POST /api/v1/threads/{key}/members`: answers with the member list. */
export async function addMember(
  key: string,
  body: AddMember,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<MemberView[]> {
  return unwrap(
    await moduleRequest<MemberView[]>('POST', '/api/v1/threads/{key}/members', {
      pathParams: thread(key),
      body,
      idempotencyKey,
    }),
  );
}

/** `DELETE /api/v1/threads/{key}/members/{user_id}` */
export async function removeMember(
  key: string,
  userId: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/threads/{key}/members/{user_id}', {
      pathParams: { key, user_id: userId },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/{key}/context` */
export async function addContext(
  key: string,
  body: AddContext,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<ContextRefView> {
  return unwrap(
    await moduleRequest<ContextRefView>('POST', '/api/v1/threads/{key}/context', {
      pathParams: thread(key),
      body,
      idempotencyKey,
    }),
  );
}

/** `DELETE /api/v1/threads/{key}/context/{id}` */
export async function removeContext(
  key: string,
  id: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/threads/{key}/context/{id}', {
      pathParams: { key, id },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/{key}/approvals/{id}:resolve` */
export async function resolveApproval(
  key: string,
  id: string,
  body: ResolveApproval,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<ApprovalView> {
  return unwrap(
    await moduleRequest<ApprovalView>('POST', '/api/v1/threads/{key}/approvals/{id}:resolve', {
      pathParams: { key, id },
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/{key}/prs` */
export async function addPrLink(
  key: string,
  body: AddPrLink,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<PrLinkView> {
  return unwrap(
    await moduleRequest<PrLinkView>('POST', '/api/v1/threads/{key}/prs', {
      pathParams: thread(key),
      body,
      idempotencyKey,
    }),
  );
}

/**
 * `GET /api/v1/threads/{key}/events?from=&after=&limit=&subagent=`: one page of the chat history
 * (`after` wins over `from`). `subagent` (a tool-use id) narrows it to that subagent's events and
 * the two events of its own call.
 */
export async function fetchEvents(
  key: string,
  params: { from?: number; after?: number; limit?: number; subagent?: string },
  signal?: AbortSignal,
): Promise<EventsPage> {
  return unwrap(
    await moduleRequest<EventsPage>('GET', '/api/v1/threads/{key}/events', {
      pathParams: thread(key),
      query: {
        from: params.from,
        after: params.after,
        limit: params.limit,
        subagent: params.subagent,
      },
      signal,
    }),
  );
}

/**
 * `GET /api/v1/threads/{key}/blobs/{id}`: the raw text of an `output_ref` or `diff_ref`. The
 * shell's transport parses JSON only, so this one read uses `fetch` directly (same origin, no
 * body, so no CSRF header) and maps an error response the way `unwrap` does.
 */
export async function fetchBlob(key: string, id: string, signal?: AbortSignal): Promise<string> {
  const path = `/api/v1/threads/${encodeURIComponent(key)}/blobs/${encodeURIComponent(id)}`;
  const response = await fetch(path, {
    credentials: 'same-origin',
    headers: { Accept: 'text/plain, application/problem+json', 'Harness-Client': 'web/threads' },
    ...(signal ? { signal } : {}),
  });
  if (response.ok) return response.text();
  const error = (await response.json().catch(() => ({}))) as object;
  return unwrap<string>({ error, response });
}

/* Pool administration (THR-FR-120, 122). */

/** `POST /api/v1/threads/pool/buckets` */
export async function createBucket(
  body: CreateBucket,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<PoolBucket> {
  return unwrap(
    await moduleRequest<PoolBucket>('POST', '/api/v1/threads/pool/buckets', {
      body,
      idempotencyKey,
    }),
  );
}

/** `PATCH /api/v1/threads/pool/buckets/{id}` with `If-Match` from the bucket's `version`. */
export async function updateBucket(
  id: string,
  version: number,
  body: UpdateBucket,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<PoolBucket> {
  return unwrap(
    await moduleRequest<PoolBucket>('PATCH', '/api/v1/threads/pool/buckets/{id}', {
      pathParams: { id },
      body,
      idempotencyKey,
      ifMatch: ifMatch(version),
    }),
  );
}

/**
 * `POST /api/v1/threads/pool/buckets/{id}/credential`: write-only; the secret is never echoed.
 * The server answers 200 with the PoolBucket and its ETag, as the OpenAPI says. The client still
 * takes either 200 or 204, with or without a body, as success. A 200 body carries
 * `account_warning` when the credential belongs to another account than the one on file.
 */
export async function setBucketCredential(
  id: string,
  body: SetCredential,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<PoolBucket | undefined> {
  return unwrap(
    await moduleRequest<PoolBucket>('POST', '/api/v1/threads/pool/buckets/{id}/credential', {
      pathParams: { id },
      body,
      idempotencyKey,
    }),
  );
}

export type BucketVerb = 'disable' | 'enable' | 'drain' | 'check';

/** `POST /api/v1/threads/pool/buckets/{id}:disable|enable|drain|check` */
export async function bucketAction(
  id: string,
  verb: BucketVerb,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<PoolBucket> {
  return unwrap(
    await moduleRequest<PoolBucket>('POST', `/api/v1/threads/pool/buckets/{id}:${verb}`, {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/pool/pooled-acceptance`; answers `403 step_up_required` without step-up. */
export async function acceptPooled(
  body: AcceptPooled,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<PooledAcceptance> {
  return unwrap(
    await moduleRequest<PooledAcceptance>('POST', '/api/v1/threads/pool/pooled-acceptance', {
      body,
      idempotencyKey,
    }),
  );
}

/** `GET /api/v1/threads/branches`: the composer's branch names (the generated `ThreadBranches`). */
export type ThreadBranches =
  Paths['/api/v1/threads/branches']['get']['responses'][200]['content']['application/json'];

/**
 * `GET /api/v1/threads/branches?project=&q=`: each repo's base branch of the project and the
 * branches of its threads the caller can read (at most 50 together), filtered by `q`.
 */
export const fetchBranches = (project: string | undefined, q: string, signal?: AbortSignal) =>
  moduleRequest<ThreadBranches>('GET', '/api/v1/threads/branches', {
    query: { ...(project === undefined ? {} : { project }), ...(q === '' ? {} : { q }) },
    ...(signal === undefined ? {} : { signal }),
  });
