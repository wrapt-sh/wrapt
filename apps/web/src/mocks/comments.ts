import type { Paths } from '@wrapt/api-client/client';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  expectedVersion,
  idempotencyStore,
  jsonBody,
  listParams,
  object,
  pageLimit,
  problem,
  roleOf,
  versionConflict,
} from './http';
import { raiseMockItem } from './inbox';
import { resolveMockRef } from './refs';
import { emitNotify } from './realtime';

type Dto =
  Paths['/api/v1/comments']['get']['responses'][200]['content']['application/json']['items'][number];
/** OpenAPI describes opaque JSON as Record<string, never>; the server actually sends an actor. */
export type MockComment = Omit<Dto, 'author_via'> & { author_via?: Record<string, unknown> | null };
export interface CommentRequestLog {
  method: string;
  path: string;
  query: URLSearchParams;
  body: unknown;
  idempotencyKey: string | null;
  ifMatch: string | null;
  startedAt: number;
  endedAt?: number;
}
export const mockComments = {
  items: new Map<string, Map<string, MockComment>>(),
  failNext: undefined as number | undefined,
  /** A page cursor is available in query, so tests can delay history independently of the tail. */
  delayMs: 0 as number | ((query: URLSearchParams) => number),
  requests: [] as CommentRequestLog[],
  /** Tests can record client cancellation even while a simulated server delay is still running. */
  recordAbortEnd: false,
};
const replay = idempotencyStore();
let sequence = 0;
function build(subject: string, partial: Partial<MockComment> = {}): MockComment {
  sequence++;
  return {
    id: `0198f0c0-2000-7000-8000-${String(sequence).padStart(12, '0')}`,
    subject_ref: subject,
    subject_id: `0198f0c0-0000-7000-8000-${String(1000 + Number(subject.split('-')[1] ?? 1)).padStart(12, '0')}`,
    parent_id: null,
    anchor: null,
    resolved_at: null,
    resolved_by: null,
    body_md: 'A note about the task.',
    author_user_id: required(MOCK_USERS[0]).user.id,
    author_via: null,
    version: 1,
    created_at: new Date().toISOString(),
    edited_at: null,
    deleted_at: null,
    ...partial,
  };
}
/** Replaces this subject's history with N deterministic, oldest-first root comments. */
export function seedMockComments(subject: string, count: number): MockComment[] {
  const comments = Array.from({ length: count }, (_, n) =>
    build(subject, {
      body_md: `Task comment ${String(n + 1)}`,
      created_at: new Date(Date.UTC(2026, 9, 23) + n * 1000).toISOString(),
    }),
  );
  mockComments.items.set(subject, new Map(comments.map((c) => [c.id, c])));
  return comments;
}
/** Adds one comment to the subject's history, after what it has. */
export function seedMockComment(subject: string, partial: Partial<MockComment>): MockComment {
  const comment = build(subject, partial);
  const history = mockComments.items.get(subject) ?? new Map<string, MockComment>();
  mockComments.items.set(subject, history.set(comment.id, comment));
  return comment;
}
export function resetMockComments(): void {
  sequence = 0;
  replay.clear();
  mockComments.items = new Map();
  mockComments.failNext = undefined;
  mockComments.delayMs = 0;
  mockComments.requests = [];
  mockComments.recordAbortEnd = false;
  const root = build('T-1', {
    body_md: 'Let’s use [[T-2]] as the next example.',
    created_at: '2026-10-23T09:00:00Z',
  });
  const reply = build('T-1', {
    parent_id: root.id,
    author_user_id: required(MOCK_USERS[1]).user.id,
    body_md: 'Looks good, @maya.',
    created_at: '2026-10-23T09:01:00Z',
  });
  const agent = build('T-1', {
    body_md: 'I checked the task links.',
    author_via: {
      type: 'agent',
      user_id: required(MOCK_USERS[0]).user.id,
      agent: { ref: 'TH-1' },
      run: 'mock-task-run',
    },
    created_at: '2026-10-23T09:02:00Z',
  });
  mockComments.items.set('T-1', new Map([root, reply, agent].map((c) => [c.id, c])));
}
resetMockComments();

const word = (char: string) => /[\p{L}\p{N}_@./+%-]/u.test(char);
/** Same scanning boundaries as comments/mentions.rs, including unmatched code runs and Unicode. */
export function extractHandles(text: string): string[] {
  const out: string[] = [],
    seen = new Set<string>(),
    unclosable = new Set<number>();
  const previous = (i: number) => Array.from(text.slice(Math.max(0, i - 2), i)).at(-1) ?? '';
  const nextLine = (i: number) => {
    const end = text.indexOf('\n', i);
    return end < 0 ? text.length : end + 1;
  };
  const fence = (i: number) => /^( {0,3})(`{3,}|~{3,})/.exec(text.slice(i, nextLine(i)));
  let i = 0;
  while (i < text.length) {
    if (i === 0 || text[i - 1] === '\n') {
      const open = fence(i);
      if (open) {
        const run = required(open[2]);
        let line = nextLine(i);
        while (line < text.length) {
          const close = fence(line);
          if (
            close &&
            required(close[2])[0] === run[0] &&
            required(close[2]).length >= run.length &&
            /^[ \t\r]*\n?$/.test(text.slice(line + close[0].length, nextLine(line)))
          )
            break;
          line = nextLine(line);
        }
        i = nextLine(line);
        continue;
      }
    }
    const char = required(text[i]);
    if (char === '\\' && /^[!"#$%&'()*+,\-./:;<=>?@[\]\\^_`{|}~]$/.test(text[i + 1] ?? '')) {
      i += 2;
      continue;
    }
    if (char === '`') {
      const length = required(/^`+/.exec(text.slice(i)))[0].length;
      let end = i + length,
        found = false;
      if (!unclosable.has(length)) {
        while (end < text.length) {
          const at = text.indexOf('`', end);
          if (at < 0) break;
          const run = required(/^`+/.exec(text.slice(at)))[0].length;
          end = at + run;
          if (run === length) {
            found = true;
            break;
          }
        }
      }
      if (!found) unclosable.add(length);
      i = found ? end : i + length;
      continue;
    }
    if (char === '<') {
      const auto = /^<([^<>\s]+)>/.exec(text.slice(i));
      if (
        auto &&
        (/^[A-Za-z0-9+.-]{2,}:/.test(required(auto[1])) || required(auto[1]).includes('@'))
      ) {
        i += auto[0].length;
        continue;
      }
    }
    if (char === ']' && text[i + 1] === '(') {
      let depth = 0,
        end = i + 1;
      for (; end < Math.min(text.length, i + 4097) && text[end] !== '\n'; end++) {
        if (text[end] === '(') depth++;
        if (text[end] === ')' && --depth === 0) break;
      }
      if (text[end] === ')' && depth === 0) {
        i = end + 1;
        continue;
      }
    }
    if (
      /[a-z]/i.test(char) &&
      !word(previous(i)) &&
      /^(?:https?:\/\/|ftp:\/\/|mailto:|www\.)/i.test(text.slice(i))
    ) {
      i += required(/^[^\s<>]+/.exec(text.slice(i)))[0].length;
      continue;
    }
    if (char === '@' && !word(previous(i))) {
      const raw = required(/^[A-Za-z0-9._-]*/.exec(text.slice(i + 1)))[0];
      const handle = raw.replace(/[._-]+$/, '');
      const following = String.fromCodePoint(text.codePointAt(i + 1 + raw.length) ?? 0);
      const followsWord =
        following === '@' ||
        ((following.codePointAt(0) ?? 0) > 127 && /[\p{L}\p{N}]/u.test(following));
      if (/^[A-Za-z0-9]/.test(handle) && handle.length <= 39 && !followsWord) {
        const key = handle.toLowerCase();
        if (!seen.has(key)) {
          seen.add(key);
          out.push(handle);
        }
      }
      i += 1 + raw.length;
      continue;
    }
    i += (text.codePointAt(i) ?? 0) > 0xffff ? 2 : 1;
  }
  return out;
}

async function readable(subject: string) {
  let resolved = await resolveMockRef(subject);
  if (resolved?.state === 'merged') resolved = await resolveMockRef(resolved.canonical_ref);
  return resolved && ['active', 'archived'].includes(resolved.state) ? resolved : undefined;
}
const compare = (
  a: Pick<MockComment, 'created_at' | 'id'>,
  b: Pick<MockComment, 'created_at' | 'id'>,
) => Date.parse(a.created_at) - Date.parse(b.created_at) || a.id.localeCompare(b.id);
function validBody(body: unknown): body is string {
  return (
    typeof body === 'string' &&
    body.trim().length > 0 &&
    new TextEncoder().encode(body).length <= 65536
  );
}

function deliverMentions(comment: MockComment, previousBody = ''): Set<string> {
  const handles = new Set(extractHandles(comment.body_md).map((h) => h.toLowerCase()));
  const old = new Set(extractHandles(previousBody).map((h) => h.toLowerCase()));
  const mentioned = new Set<string>();
  for (const user of MOCK_USERS) {
    const handle = user.user.handle.replace(/^@/, '').toLowerCase();
    if (!handles.has(handle)) continue;
    mentioned.add(user.user.id);
    if (user.user.id !== comment.author_user_id && !old.has(handle))
      raiseMockItem(user.user.id, {
        type_id: 'comments.mention',
        class: 'mention',
        subject_ref: comment.subject_ref,
        source_ref: null,
        title: `You were mentioned in a comment on ${comment.subject_ref}`,
        primary_action: 'reply',
        actor_user_id: comment.author_user_id,
      });
  }
  return mentioned;
}

async function logged(
  request: Request,
  work: (body: Record<string, unknown>) => Promise<Response>,
): Promise<Response> {
  const log: CommentRequestLog = {
    method: request.method,
    path: new URL(request.url).pathname,
    query: new URL(request.url).searchParams,
    body: undefined,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    startedAt: Date.now(),
  };
  mockComments.requests.push(log);
  const onAbort = () => {
    if (mockComments.recordAbortEnd) log.endedAt ??= Date.now();
  };
  request.signal.addEventListener('abort', onAbort, { once: true });
  try {
    const duration =
      typeof mockComments.delayMs === 'function'
        ? mockComments.delayMs(log.query)
        : mockComments.delayMs;
    if (duration > 0) await delay(duration);
    if (mockComments.failNext !== undefined) {
      const status = mockComments.failNext;
      mockComments.failNext = undefined;
      return problem(status, 'internal');
    }
    const body =
      request.method === 'GET' || request.method === 'DELETE' || /:(close|reopen)$/.test(log.path)
        ? {}
        : await jsonBody(request);
    if (body instanceof Response) return body;
    log.body = body;
    return await work(body);
  } finally {
    request.signal.removeEventListener('abort', onAbort);
    log.endedAt ??= Date.now();
  }
}

/**
 * An item anchor `{ item }` (1 to 32 chars of [A-Za-z0-9_-]) or a point `{ x, y }` with finite
 * coordinates; strings and anything else are rejected.
 */
function validAnchor(anchor: unknown): boolean {
  if (!object(anchor) || Array.isArray(anchor)) return false;
  if (typeof anchor.item === 'string') return /^[A-Za-z0-9_-]{1,32}$/.test(anchor.item);
  return (
    typeof anchor.x === 'number' &&
    typeof anchor.y === 'number' &&
    Number.isFinite(anchor.x) &&
    Number.isFinite(anchor.y)
  );
}

export const commentHandlers: HttpHandler[] = [
  http.get('/api/v1/comments', ({ request }) =>
    logged(request, async () => {
      const auth = authenticate();
      if (auth instanceof Response) return auth;
      const params = listParams(request, ['subject', 'limit', 'cursor']);
      if (params instanceof Response) return params;
      const limit = pageLimit(params);
      if (limit instanceof Response) return limit;
      if (!params.has('subject') || params.get('subject') === '')
        return problem(422, 'invalid_query', 'subject is required');
      const subject = await readable(required(params.get('subject')));
      if (!subject) return problem(404, 'not_found');
      let rows = [...(mockComments.items.get(subject.canonical_ref)?.values() ?? [])].sort(compare);
      if (params.has('cursor')) {
        const cursor = decodeCursor(required(params.get('cursor')));
        if (
          !object(cursor) ||
          typeof cursor.created_at !== 'string' ||
          !Number.isFinite(Date.parse(cursor.created_at)) ||
          typeof cursor.id !== 'string'
        )
          return problem(422, 'invalid_query');
        rows = rows.filter((row) => compare(row, cursor as unknown as MockComment) > 0);
      }
      const items = rows.slice(0, limit),
        last = items.at(-1);
      return HttpResponse.json({
        items,
        next_cursor:
          rows.length > limit && last
            ? encodeCursor({ created_at: last.created_at, id: last.id })
            : null,
      });
    }),
  ),
  http.post('/api/v1/comments', ({ request }) =>
    logged(request, async (body) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const release = await replay.lock(request, auth.session.userId);
      try {
        const repeated = replay.replay(request, auth.session.userId, body);
        if (repeated) return repeated;
        if (typeof body.subject !== 'string' || !validBody(body.body_md))
          return problem(422, 'validation_failed');
        const subject = await readable(body.subject);
        if (!subject) return problem(404, 'not_found');
        const items =
          mockComments.items.get(subject.canonical_ref) ?? new Map<string, MockComment>();
        if (body.parent_id != null && typeof body.parent_id !== 'string')
          return problem(422, 'validation_failed');
        const parent = typeof body.parent_id === 'string' ? items.get(body.parent_id) : undefined;
        if (body.parent_id != null && !parent)
          return problem(422, 'validation_failed', 'The parent comment is not on this subject');
        const anchor = body.anchor ?? null;
        if (anchor !== null && !validAnchor(anchor)) return problem(422, 'validation_failed');
        if (anchor !== null && parent)
          return problem(422, 'validation_failed', 'A reply has no anchor');
        const comment = build(subject.canonical_ref, {
          subject_id: subject.id ?? '',
          anchor: anchor as unknown as Exclude<MockComment['anchor'], undefined>,
          body_md: body.body_md,
          author_user_id: auth.session.userId,
          parent_id: parent?.parent_id ?? parent?.id ?? null,
        });
        items.set(comment.id, comment);
        mockComments.items.set(comment.subject_ref, items);
        const mentioned = deliverMentions(comment);
        if (comment.parent_id) {
          const participants = new Set(
            [...items.values()]
              .filter((c) => c.id === comment.parent_id || c.parent_id === comment.parent_id)
              .map((c) => c.author_user_id),
          );
          for (const user of participants)
            if (user !== comment.author_user_id && !mentioned.has(user))
              raiseMockItem(user, {
                type_id: 'comments.reply',
                class: 'mention',
                group_key: `comments.reply:${comment.parent_id}`,
                title: `New reply in a comment thread on ${comment.subject_ref}`,
                subject_ref: comment.subject_ref,
                primary_action: 'reply',
                actor_user_id: comment.author_user_id,
              });
        }
        emitNotify(`activity:${comment.subject_ref}`, {
          kind: 'comments.comment.created',
          ref: comment.subject_ref,
          id: comment.id,
        });
        return replay.remember(
          request,
          auth.session.userId,
          body,
          HttpResponse.json(comment, {
            status: 201,
            headers: {
              ...etag(1),
              Location: `/api/v1/comments?subject=${encodeURIComponent(comment.subject_ref)}`,
            },
          }),
        );
      } finally {
        release();
      }
    }),
  ),
  ...(['close', 'reopen'] as const).map((command) =>
    http.post<{ id: string }>(`/api/v1/comments/:id\\:${command}`, ({ params, request }) =>
      logged(request, async (body) => {
        const auth = authenticateUnsafe(request);
        if (auth instanceof Response) return auth;
        const release = await replay.lock(request, auth.session.userId);
        try {
          const repeated = replay.replay(request, auth.session.userId, body);
          if (repeated) return repeated;
          const found = [...mockComments.items.values()]
            .flatMap((items) => [...items.values()])
            .find((c) => c.id === params.id);
          if (!found || found.deleted_at || !(await readable(found.subject_ref)))
            return problem(404, 'not_found');
          if (found.parent_id) return problem(422, 'validation_failed', 'Only a thread can close');
          const closing = command === 'close';
          // Idempotent: a closed thread stays as it is, with its first closer.
          const changed = closing !== Boolean(found.resolved_at);
          const next: MockComment = changed
            ? {
                ...found,
                version: found.version + 1,
                resolved_at: closing ? new Date().toISOString() : null,
                resolved_by: closing ? auth.session.userId : null,
              }
            : found;
          required(mockComments.items.get(found.subject_ref)).set(found.id, next);
          if (changed)
            emitNotify(`activity:${found.subject_ref}`, {
              kind: closing ? 'comments.comment.closed' : 'comments.comment.reopened',
              ref: found.subject_ref,
              id: found.id,
            });
          return replay.remember(
            request,
            auth.session.userId,
            body,
            HttpResponse.json(next, { headers: etag(next.version) }),
          );
        } finally {
          release();
        }
      }),
    ),
  ),
  ...(['PATCH', 'DELETE'] as const).map((method) => {
    const handler = method === 'PATCH' ? http.patch : http.delete;
    return handler<{ id: string }>('/api/v1/comments/:id', ({ params, request }) =>
      logged(request, async (body) => {
        const auth = authenticateUnsafe(request);
        if (auth instanceof Response) return auth;
        const found = [...mockComments.items.values()]
          .flatMap((items) => [...items.values()])
          .find((c) => c.id === params.id);
        if (!found || !(await readable(found.subject_ref))) return problem(404, 'not_found');
        if (
          found.author_user_id !== auth.session.userId &&
          (method === 'PATCH' || roleOf(auth) !== 'admin')
        )
          return problem(403, 'forbidden');
        const expected = expectedVersion(request, body.expected_version);
        if (expected instanceof Response) return expected;
        if (method === 'DELETE' && found.deleted_at) return new HttpResponse(null, { status: 204 });
        if (method === 'PATCH' && found.deleted_at)
          return problem(409, 'conflict', 'The comment was deleted');
        if (expected !== undefined && expected !== found.version) return versionConflict(found);
        if (method === 'PATCH' && !validBody(body.body_md))
          return problem(422, 'validation_failed');
        const now = new Date().toISOString();
        const next: MockComment = {
          ...found,
          version: found.version + 1,
          ...(method === 'PATCH'
            ? { body_md: String(body.body_md), edited_at: now }
            : { body_md: '', deleted_at: now }),
        };
        required(mockComments.items.get(found.subject_ref)).set(found.id, next);
        if (method === 'PATCH') deliverMentions(next, found.body_md);
        emitNotify(`activity:${found.subject_ref}`, {
          kind: `comments.comment.${method === 'PATCH' ? 'edited' : 'deleted'}`,
          ref: found.subject_ref,
          id: found.id,
        });
        return method === 'PATCH'
          ? HttpResponse.json(next, { headers: etag(next.version) })
          : new HttpResponse(null, { status: 204 });
      }),
    );
  }),
];

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
