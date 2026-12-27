import type { Paths } from '@wrapt/api-client/client';
import { listKey, unwrap } from '@wrapt/api-client/query';
import type { QueryClient, QueryKey } from '@tanstack/react-query';
import type { PlatformApi } from '@/data/api';
import { listQueryOptions } from '@/data/bound-queries';
import { getDataLayer } from '@/data/current';
import { CommentScheduler, type PageAfter } from './scheduler';

export type Page_CommentDto =
  Paths['/api/v1/comments']['get']['responses'][200]['content']['application/json'];
export type CommentDto = Page_CommentDto['items'][number];
export type CreateCommentBody =
  Paths['/api/v1/comments']['post']['requestBody']['content']['application/json'];
/**
 * A comment anchor on the wire is always a JSON object: an item as `{ item: <id> }`, or a point
 * `{ x, y }` (a board, for example). Defined here rather than taken from the generated client.
 */
export type CommentAnchor = { item: string } | { x: number; y: number };
/** The body of `POST /comments`, with the anchor typed as the wire sends it. */
export type CreateCommentInput = Omit<CreateCommentBody, 'anchor'> & { anchor?: CommentAnchor };

const ITEM_ID = /^[A-Za-z0-9_-]{1,32}$/;

/**
 * The anchor of a comment as sent by the server: `{ item }` with an id of 1 to 32 characters of
 * `[A-Za-z0-9_-]`, or a point with finite `x` and `y`; null for none or anything else (strings
 * included). The response schema leaves the anchor free-form, so every read of a comment's anchor
 * goes through here rather than trusting the generated type.
 */
export function parseCommentAnchor(value: unknown): CommentAnchor | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return null;
  const { item, x, y } = value as { item?: unknown; x?: unknown; y?: unknown };
  if (typeof item === 'string') return ITEM_ID.test(item) ? { item } : null;
  return typeof x === 'number' && typeof y === 'number' && Number.isFinite(x) && Number.isFinite(y)
    ? { x, y }
    : null;
}

export type UpdateCommentBody =
  Paths['/api/v1/comments/{id}']['patch']['requestBody']['content']['application/merge-patch+json'];

export const commentsPageKey = (subject: string, after: PageAfter) =>
  listKey('shell', 'comments', { subject, after });
export function isCommentsKey(key: QueryKey, subject: string): boolean {
  return (
    key[0] === 'shell' &&
    key[1] === 'list' &&
    key[2] === 'comments' &&
    (key[3] as { subject?: unknown } | undefined)?.subject === subject
  );
}

/** Follow only the current chain; a changed cursor immediately excludes obsolete later pages. */
export function commentPageAfters(client: QueryClient, subject: string): PageAfter[] {
  const afters: PageAfter[] = [null],
    seen = new Set<PageAfter>(afters);
  for (let i = 0; i < afters.length; i++) {
    const page = client.getQueryData<Page_CommentDto>(commentsPageKey(subject, afters[i] ?? null));
    const next = page?.next_cursor;
    if (next == null || seen.has(next)) break;
    seen.add(next);
    afters.push(next);
  }
  return afters;
}

const schedulers = new WeakMap<QueryClient, CommentScheduler>();
export function commentScheduler(client: QueryClient): CommentScheduler {
  let scheduler = schedulers.get(client);
  if (!scheduler) {
    scheduler = new CommentScheduler();
    schedulers.set(client, scheduler);
  }
  return scheduler;
}

export function commentsPageQuery(
  api: Pick<PlatformApi, 'request'>,
  subject: string,
  after: PageAfter,
) {
  return {
    ...listQueryOptions({
      module: 'shell',
      collection: 'comments',
      params: { subject, after },
      fetch: (signal) => {
        const client = getDataLayer().queryClient,
          scheduler = commentScheduler(client);
        scheduler.setPages(subject, commentPageAfters(client, subject));
        return scheduler.fetch(subject, after, signal, () =>
          api.request<Page_CommentDto>('GET', '/api/v1/comments', {
            signal,
            query: { subject, limit: 200, cursor: after ?? undefined },
          }),
        );
      },
    }),
    gcTime: 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  };
}

export function invalidateComments(subject: string): Promise<void> {
  return getDataLayer().readEpochs.invalidate({
    predicate: (query) => isCommentsKey(query.queryKey, subject),
  });
}
/** The submit owns the key so TanStack retries send the exact same body and key. */
export async function createComment(
  api: Pick<PlatformApi, 'request'>,
  body: CreateCommentInput,
  idempotencyKey: string,
): Promise<CommentDto> {
  return unwrap(
    await api.request<CommentDto>('POST', '/api/v1/comments', { body, idempotencyKey }),
  );
}
export async function editComment(
  api: Pick<PlatformApi, 'request'>,
  comment: Pick<CommentDto, 'id' | 'version'>,
  body: UpdateCommentBody,
  idempotencyKey: string,
): Promise<CommentDto> {
  return unwrap(
    await api.request<CommentDto>('PATCH', '/api/v1/comments/{id}', {
      pathParams: { id: comment.id },
      body,
      ifMatch: `"${String(comment.version)}"`,
      idempotencyKey,
    }),
  );
}
export async function deleteComment(
  api: Pick<PlatformApi, 'request'>,
  comment: Pick<CommentDto, 'id' | 'version'>,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.request<undefined>('DELETE', '/api/v1/comments/{id}', {
      pathParams: { id: comment.id },
      ifMatch: `"${String(comment.version)}"`,
      idempotencyKey,
    }),
  );
}
/** Closes (resolves) a thread by its root comment; idempotent. */
export async function closeComment(
  api: Pick<PlatformApi, 'request'>,
  id: string,
  idempotencyKey: string,
): Promise<CommentDto> {
  return unwrap(
    await api.request<CommentDto>('POST', '/api/v1/comments/{id}:close', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}
/** Reopens a closed thread by its root comment; idempotent. */
export async function reopenComment(
  api: Pick<PlatformApi, 'request'>,
  id: string,
  idempotencyKey: string,
): Promise<CommentDto> {
  return unwrap(
    await api.request<CommentDto>('POST', '/api/v1/comments/{id}:reopen', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}
