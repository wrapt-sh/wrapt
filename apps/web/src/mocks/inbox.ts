import type { Paths } from '@wrapt/api-client/client';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  idempotencyStore,
  jsonBody,
  listParams,
  object,
  pageLimit,
  problem,
  versionConflict,
} from './http';
import { currentMockSession } from './state';
import { emitNotify } from './realtime';
import { mockLoops } from './loops';
import { resolveMockRef } from './refs';

type Page = Paths['/api/v1/inbox/items']['get']['responses'][200]['content']['application/json'];
type Item = Page['items'][number];
export type MockInboxItem = Item & {
  dedupe_key?: string | null;
  prior_state?: 'open' | 'snoozed' | null;
  prior_snoozed_until?: string | null;
  prior_seen_at?: string | null;
  /** The project of the item (PJ1b); the generated client does not carry it yet. */
  project_id?: string | null;
};
type Tab = NonNullable<Paths['/api/v1/inbox/items']['get']['parameters']['query']>['tab'] & string;
type Batch =
  Paths['/api/v1/inbox/items:batchUpdate']['post']['requestBody']['content']['application/json'];
const tabs: Tab[] = ['all', 'needs_action', 'mentions', 'review', 'done', 'snoozed'];
const replay = idempotencyStore();
let nextId = 0;

export const mockInbox = {
  items: new Map<string, Map<string, MockInboxItem>>(),
  failNext: undefined as number | undefined,
  delayMs: 0,
  /** A test-controlled gate holds accepted writes without relying on wall-clock delays. */
  holdWrites: undefined as Promise<void> | undefined,
  requests: [] as {
    method: string;
    path: string;
    query: URLSearchParams;
    body: unknown;
    idempotencyKey: string | null;
    startedAt: number;
    endedAt?: number;
  }[],
};

function build(partial: Partial<MockInboxItem> = {}): MockInboxItem {
  nextId++;
  const now = new Date().toISOString();
  return {
    id: `0198f0c0-1000-7000-8000-${String(nextId).padStart(12, '0')}`,
    version: 1,
    type_id: 'comments.mention',
    class: 'mention',
    severity: 'info',
    lifecycle: 'event',
    state: 'open',
    title: 'You were mentioned in a comment on T-1',
    body_md: 'Please take a look at [[T-1]].',
    subject_ref: 'T-1',
    source_ref: null,
    primary_action: 'reply',
    group_key: null,
    group_count: 1,
    folded_count: 0,
    due_at: null,
    snoozed_until: null,
    seen_at: null,
    prior_state: null,
    prior_snoozed_until: null,
    prior_seen_at: null,
    resolved_reason: null,
    overflow: false,
    done_allowed: true,
    actor_kind: 'user',
    actor_user_id: required(MOCK_USERS[1]).user.id,
    created_at: now,
    updated_at: now,
    ...partial,
  };
}

/** All mock sockets belong to this tab's signed-in user. Other recipients are stored without a user:me notice. */
export function raiseMockItem(userId: string, partial: Partial<MockInboxItem> = {}): MockInboxItem {
  const item = build({ ...partial, state: 'open' });
  let items = mockInbox.items.get(userId);
  if (!items) {
    items = new Map();
    mockInbox.items.set(userId, items);
  }
  const existing =
    item.dedupe_key == null
      ? undefined
      : [...items.values()].find(
          (other) =>
            other.type_id === item.type_id &&
            other.dedupe_key === item.dedupe_key &&
            ['open', 'snoozed'].includes(other.state),
        );
  if (existing) {
    Object.assign(existing, {
      title: item.title,
      body_md: item.body_md,
      due_at: item.due_at,
      updated_at: item.updated_at,
    });
    return existing;
  }
  items.set(item.id, item);
  if (currentMockSession()?.userId === userId)
    emitNotify('user:me', { kind: 'inbox.item.created' });
  return item;
}

function clearHistory(item: MockInboxItem): void {
  item.prior_state = null;
  item.prior_snoozed_until = null;
  item.prior_seen_at = null;
}

/** Producer-side resolution; callers retain control of their recipient notices. */
export function resolveMockItem(item: MockInboxItem, reason: string): boolean {
  if (!['open', 'snoozed'].includes(item.state)) return false;
  item.state = 'resolved';
  item.snoozed_until = null;
  item.resolved_reason = reason;
  item.updated_at = new Date().toISOString();
  item.version++;
  clearHistory(item);
  return true;
}

/** A manually driven maintenance tick, so tests and journeys need no background timers. */
export async function runMockUnsnooze(
  stillTrue: (
    item: Readonly<MockInboxItem>,
    recipient: string,
  ) => boolean | Promise<boolean> = () => true,
): Promise<void> {
  const now = new Date().toISOString();
  for (const [recipient, items] of mockInbox.items) {
    const due = [...items.values()]
      .filter(
        (item) =>
          item.state === 'snoozed' &&
          item.snoozed_until != null &&
          Date.parse(item.snoozed_until) <= Date.parse(now),
      )
      .map((item) => ({ ...item }));
    for (const observed of due) {
      const reopen =
        observed.lifecycle !== 'condition' ||
        observed.overflow ||
        (await stillTrue(observed, recipient));
      const current = items.get(observed.id);
      if (
        !current ||
        current.state !== 'snoozed' ||
        current.snoozed_until !== observed.snoozed_until ||
        current.updated_at !== observed.updated_at
      )
        continue;
      if (reopen) {
        current.state = 'open';
        current.snoozed_until = null;
        current.seen_at = null;
        current.updated_at = now;
        current.version++;
        clearHistory(current);
      } else resolveMockItem(current, 'condition_cleared');
      if (currentMockSession()?.userId === recipient)
        emitNotify('user:me', {
          kind: reopen ? 'inbox.item.reopened' : 'inbox.item.resolved',
        });
    }
  }
}

/** Storage-only lifecycle history and dedupe keys never enter an HTTP response. */
function view(item: MockInboxItem): Item {
  const result = { ...item };
  delete result.dedupe_key;
  delete result.prior_state;
  delete result.prior_snoozed_until;
  delete result.prior_seen_at;
  return result;
}

export function resetMockInbox(): void {
  nextId = 0;
  replay.clear();
  mockInbox.items = new Map(MOCK_USERS.map((u) => [u.user.id, new Map<string, MockInboxItem>()]));
  mockInbox.requests = [];
  mockInbox.failNext = undefined;
  mockInbox.delayMs = 0;
  mockInbox.holdWrites = undefined;
  const group = 'comments.reply:0198f0c0-2000-7000-8000-000000000001';
  const specs: Partial<MockInboxItem>[] = [
    {
      class: 'assignment',
      type_id: 'tasks.assigned',
      title: 'You were assigned T-1',
      primary_action: 'open',
    },
    {
      class: 'mention',
      subject_ref: 'T-2',
      title: 'You were mentioned in a comment on T-2',
      folded_count: 4,
    },
    {
      class: 'review_request',
      type_id: 'review.request',
      severity: 'warn',
      title: 'Review PC-1',
      subject_ref: 'T-1',
      source_ref: 'PC-1',
      dedupe_key: 'review:PC-1',
      lifecycle: 'condition',
      done_allowed: false,
      primary_action: 'review',
      due_at: '2026-10-27T09:00:00Z',
    },
    {
      class: 'action_item',
      type_id: 'meetings.action',
      severity: 'bad',
      title: 'Follow up on T-3',
      subject_ref: 'T-3',
      primary_action: 'create_task',
      due_at: '2026-10-25T09:00:00Z',
    },
    {
      class: 'decision_due',
      type_id: 'crm.no_next_action',
      severity: 'warn',
      title: 'Choose the next step',
      due_at: '2026-10-28T09:00:00Z',
    },
    {
      class: 'alert',
      type_id: 'metering.budget_threshold',
      severity: 'bad',
      lifecycle: 'condition',
      done_allowed: false,
      title: 'Budget is above its threshold',
      primary_action: 'open',
    },
    {
      class: 'alert',
      type_id: 'harness.connection_reauth',
      severity: 'warn',
      lifecycle: 'condition',
      done_allowed: false,
      title: 'Granola needs to be reconnected',
      body_md:
        'The Granola connection `Granola · Customer calls` stopped working: the provider no longer accepts its credentials. Reconnect it at /admin/integrations.',
      subject_ref: 'integrations:connection:0192f3a0-0000-7000-8000-0000000c0002',
      primary_action: 'open',
      dedupe_key: 'harness.connection_reauth:0192f3a0-0000-7000-8000-0000000c0002',
    },
    ...[1, 2, 3].map((n): Partial<MockInboxItem> => ({
      type_id: 'comments.reply',
      class: 'mention',
      group_key: group,
      title: `New reply on T-1 (${String(n)})`,
    })),
    {
      overflow: true,
      subject_ref: null,
      title: 'More mentions',
      folded_count: 4,
      primary_action: 'open',
    },
    { state: 'done', title: 'Completed follow-up' },
    {
      state: 'resolved',
      class: 'alert',
      lifecycle: 'condition',
      title: 'Issue resolved',
      resolved_reason: 'The condition cleared',
    },
    {
      state: 'snoozed',
      title: 'Return to T-2',
      subject_ref: 'T-2',
      snoozed_until: '2026-10-26T09:00:00Z',
    },
    {
      class: 'action_item',
      type_id: 'threads.waiting_for_reply',
      title: 'Interim read on AB-14 pricing test is waiting for your reply',
      subject_ref: 'TH-2',
      primary_action: 'reply',
      lifecycle: 'condition',
      done_allowed: false,
      dedupe_key: 'threads:TH-2:reply',
    },
    {
      class: 'action_item',
      type_id: 'threads.approval_requested',
      title: 'Quality Check: failing tests needs your approval to run a command',
      subject_ref: 'TH-1',
      primary_action: 'custom',
      lifecycle: 'condition',
      done_allowed: false,
      dedupe_key: 'threads:TH-1:approval',
    },
  ];
  for (const [n, spec] of specs.entries()) {
    const item = build({
      created_at: new Date(Date.UTC(2026, 9, 24, 8, n)).toISOString(),
      updated_at: '2026-10-24T09:00:00Z',
      ...spec,
    });
    required(mockInbox.items.get(required(MOCK_USERS[0]).user.id)).set(item.id, item);
  }
}
resetMockInbox();

/**
 * The failed run of L-1 as AG7a's `loops.run_failed` item reads (`dev:mock` and the Loops tests;
 * `resetMockInbox` stays free of it so the shell's own count expectations do not move). Call it
 * after `resetMockLoops()`. Returns the item, or undefined when the fixture has no failed run.
 */
export function seedMockLoopInbox(): MockInboxItem | undefined {
  const loop = mockLoops.loops.get('L-1');
  const run = loop?.runs.find((r) => r.status === 'failed');
  if (!loop || !run) return undefined;
  const ref = `${loop.key}/run-${String(run.number)}`;
  return raiseMockItem(required(MOCK_USERS[0]).user.id, {
    type_id: 'loops.run_failed',
    class: 'alert',
    severity: 'warn',
    title: `Run [[${ref}]] of [[${loop.key}]] failed (executor_error)`,
    body_md: '',
    subject_ref: ref,
    source_ref: ref,
    primary_action: 'open',
    dedupe_key: `loops.run_failed:${ref}`,
    actor_kind: 'system',
    actor_user_id: null,
  });
}

/**
 * The `meetings.recording_failed` item of the Larkspur call (M-46, whose insights failed) as CC2a's
 * describer writes it (`dev:mock` and the Meetings tests; `resetMockInbox` stays free of it so the
 * shell's own count expectations do not move).
 */
export function seedMockMeetingInbox(): MockInboxItem {
  const ref = 'M-46';
  return raiseMockItem(required(MOCK_USERS[0]).user.id, {
    type_id: 'meetings.recording_failed',
    class: 'alert',
    severity: 'warn',
    title: `Insights for [[${ref}]] could not be generated`,
    body_md: '',
    subject_ref: ref,
    source_ref: ref,
    primary_action: 'open',
    dedupe_key: `meetings.recording_failed:${ref}:insights`,
    actor_kind: 'system',
    actor_user_id: null,
  });
}

/**
 * What `dev:mock` shows of the CRM in Maya's Inbox (CC4b P5), with the titles the CRM backend gives
 * (keys and domains only): a deal assigned to her, a deal without a next action and a company
 * suggested from a call (the open suggestion `cobaltworks.example` of the CRM mock). Opt-in, so the
 * shell's own count expectations do not move. Idempotent (the dedupe keys).
 */
export function seedMockCrmInbox(): MockInboxItem[] {
  const maya = required(MOCK_USERS[0]).user.id;
  const tom = required(MOCK_USERS[1]).user.id;
  return [
    raiseMockItem(maya, {
      type_id: 'crm.deal_assigned',
      class: 'assignment',
      severity: 'info',
      lifecycle: 'event',
      title: 'You were assigned D-5',
      body_md: '',
      subject_ref: 'D-5',
      source_ref: null,
      primary_action: 'open',
      dedupe_key: 'deal_assigned:D-5',
      actor_user_id: tom,
    }),
    raiseMockItem(maya, {
      type_id: 'crm.no_next_action',
      class: 'action_item',
      severity: 'warn',
      lifecycle: 'condition',
      title: 'D-2 has no next action',
      body_md: '',
      subject_ref: 'D-2',
      source_ref: null,
      primary_action: 'open',
      done_allowed: false,
      dedupe_key: 'no_next_action:D-2',
      actor_kind: 'system',
      actor_user_id: null,
    }),
    raiseMockItem(maya, {
      type_id: 'crm.company_suggested',
      class: 'action_item',
      severity: 'info',
      lifecycle: 'condition',
      title: 'Add cobaltworks.example to the CRM?',
      body_md:
        'A meeting included people from cobaltworks.example, which the CRM does not know yet.',
      subject_ref: null,
      source_ref: 'M-44',
      primary_action: 'open',
      done_allowed: false,
      dedupe_key: 'domain:cobaltworks.example',
      actor_kind: 'system',
      actor_user_id: null,
    }),
    raiseMockItem(maya, {
      type_id: 'crm.signal',
      class: 'action_item',
      severity: 'info',
      lifecycle: 'event',
      title: 'Kestrel Robotics: 4 pricing page visits this week',
      body_md: '',
      subject_ref: 'C-1',
      source_ref: null,
      primary_action: 'open',
      dedupe_key: 'signal:0192f3c0-0000-7000-8a00-000000000001',
      actor_kind: 'system',
      actor_user_id: null,
    }),
    raiseMockItem(maya, {
      type_id: 'crm.signal_folded',
      class: 'action_item',
      severity: 'info',
      lifecycle: 'condition',
      title: '2 more signals today',
      body_md: '',
      subject_ref: null,
      source_ref: null,
      primary_action: 'open',
      done_allowed: false,
      dedupe_key: 'folded:2026-10-28',
      actor_kind: 'system',
      actor_user_id: null,
    }),
  ];
}

const newest = (a: MockInboxItem, b: MockInboxItem) =>
  Date.parse(b.created_at) - Date.parse(a.created_at) || b.id.localeCompare(a.id);
const rank = { bad: 0, warn: 1, info: 2 };
type SortItem = Pick<
  MockInboxItem,
  'id' | 'severity' | 'created_at' | 'updated_at' | 'due_at' | 'snoozed_until'
>;
function compare(a: SortItem, b: SortItem, tab: Tab): number {
  if (tab === 'snoozed')
    return (
      Date.parse(a.snoozed_until ?? '1970-01-01T00:00:00Z') -
        Date.parse(b.snoozed_until ?? '1970-01-01T00:00:00Z') || a.id.localeCompare(b.id)
    );
  if (tab === 'needs_action') {
    const diff =
      rank[a.severity] - rank[b.severity] ||
      (a.due_at == null ? Infinity : Date.parse(a.due_at)) -
        (b.due_at == null ? Infinity : Date.parse(b.due_at));
    if (diff && !Number.isNaN(diff)) return diff;
  }
  if (tab === 'done')
    return Date.parse(b.updated_at) - Date.parse(a.updated_at) || b.id.localeCompare(a.id);
  return Date.parse(b.created_at) - Date.parse(a.created_at) || b.id.localeCompare(a.id);
}
async function visibleItems(userId: string): Promise<MockInboxItem[]> {
  const items = [...(mockInbox.items.get(userId)?.values() ?? [])];
  const subjects = [
    ...new Set(items.flatMap((item) => (item.subject_ref ? [item.subject_ref] : []))),
  ];
  const readable = new Set(
    (
      await Promise.all(
        subjects.map(async (ref) => {
          // An event subject (`integrations:connection:<id>`) is not a shell ref: nothing to resolve.
          if (ref.startsWith('integrations:')) return ref;
          const resolved = await resolveMockRef(ref);
          return resolved && ['active', 'archived', 'merged'].includes(resolved.state)
            ? ref
            : undefined;
        }),
      )
    ).filter((ref) => ref !== undefined),
  );
  return items.filter((item) => item.subject_ref == null || readable.has(item.subject_ref));
}
function inTab(item: MockInboxItem, tab: Tab): boolean {
  if (tab === 'done') return item.state === 'done' || item.state === 'resolved';
  if (tab === 'snoozed') return item.state === 'snoozed';
  return (
    item.state === 'open' &&
    (tab === 'all' ||
      (tab === 'mentions' && ['assignment', 'mention'].includes(item.class)) ||
      (tab === 'review' && item.class === 'review_request') ||
      (tab === 'needs_action' &&
        ['review_request', 'action_item', 'decision_due', 'alert'].includes(item.class)))
  );
}
function rowsFor(items: MockInboxItem[], tab: Tab): MockInboxItem[] {
  const matches = items.filter((i) => inTab(i, tab)).sort(newest);
  const groups = new Set<string>();
  return matches
    .flatMap((item) => {
      if (tab === 'done' || tab === 'snoozed' || !item.group_key)
        return [{ ...item, group_count: 1 }];
      if (groups.has(item.group_key)) return [];
      groups.add(item.group_key);
      const members = items.filter(
        (i) => i.group_key === item.group_key && (i.state === 'open' || i.state === 'snoozed'),
      );
      return [
        {
          ...item,
          group_count: members.length,
          folded_count: members
            .filter((i) => i.state === 'open')
            .reduce((n, i) => n + i.folded_count, 0),
        },
      ];
    })
    .sort((a, b) => compare(a, b, tab));
}

type FieldError = { pointer: string; code: string; message: string };
function invalidFields(errors: FieldError[]): Response {
  return problem(422, 'validation_failed', 'Validation failed', {
    detail: `${String(errors.length)} field(s) are invalid.`,
    errors,
  });
}

function validateBatch(body: Record<string, unknown>, inverse: boolean): Response | undefined {
  const errors: FieldError[] = [];
  for (const field of ['ids', 'group_keys', 'items']) {
    if (Object.hasOwn(body, field) && !Array.isArray(body[field]))
      errors.push({ pointer: `/${field}`, code: 'type', message: 'expected a non-null array' });
  }
  if (errors.length) return invalidFields(errors);
  if (inverse) {
    for (const field of ['ids', 'group_keys', 'until'])
      if (Object.hasOwn(body, field))
        errors.push({
          pointer: `/${field}`,
          code: 'forbidden',
          message: 'this field is forbidden for inverse actions',
        });
    if (!Object.hasOwn(body, 'items'))
      errors.push({
        pointer: '/items',
        code: 'required',
        message: 'items is required for inverse actions',
      });
    else if (Array.isArray(body.items)) {
      if (body.items.length < 1 || body.items.length > 200)
        errors.push({
          pointer: '/items',
          code: 'length',
          message: 'items must contain 1 to 200 distinct items',
        });
      const ids = new Set<string>();
      for (const [index, entry] of (body.items as unknown[]).entries()) {
        const pointer = `/items/${String(index)}`;
        if (!object(entry) || typeof entry.id !== 'string') {
          errors.push({
            pointer: `${pointer}/id`,
            code: 'required',
            message: 'expected an item id',
          });
          continue;
        }
        if (!Number.isSafeInteger(entry.expected_version))
          errors.push({
            pointer: `${pointer}/expected_version`,
            code: 'type',
            message: 'expected an integer lifecycle version',
          });
        if (ids.has(entry.id))
          errors.push({
            pointer: `${pointer}/id`,
            code: 'duplicate',
            message: 'item ids must be distinct',
          });
        ids.add(entry.id);
      }
    }
  } else if (Object.hasOwn(body, 'items'))
    errors.push({
      pointer: '/items',
      code: 'forbidden',
      message: 'items is only allowed for inverse actions',
    });
  return errors.length ? invalidFields(errors) : undefined;
}

function inverseVersion(request: Request): number | Response {
  const header = request.headers.get('If-Match');
  if (header === null || header === '*') return problem(428, 'precondition_required');
  if (!/^"[1-9]\d*"$/.test(header) || !Number.isSafeInteger(Number(header.slice(1, -1))))
    return problem(400, 'malformed_request');
  return Number(header.slice(1, -1));
}

async function action(
  request: Request,
  id?: string,
  singleAction?: Batch['action'],
): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const body = singleAction && singleAction !== 'snooze' ? {} : await jsonBody(request);
  if (body instanceof Response) return body;
  const log: (typeof mockInbox.requests)[number] = {
    method: 'POST',
    path: new URL(request.url).pathname,
    query: new URL(request.url).searchParams,
    body,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    startedAt: Date.now(),
  };
  mockInbox.requests.push(log);
  const release = await replay.lock(request, auth.session.userId);
  try {
    await mockInbox.holdWrites;
    if (mockInbox.delayMs > 0) await delay(mockInbox.delayMs);
    if (mockInbox.failNext !== undefined) {
      const status = mockInbox.failNext;
      mockInbox.failNext = undefined;
      return problem(status, 'internal');
    }
    const repeated = replay.replay(request, auth.session.userId, body);
    if (repeated) return repeated;
    const action = singleAction ?? body.action;
    if (!['done', 'snooze', 'unread', 'seen', 'reopen', 'unsnooze'].includes(String(action)))
      return problem(422, 'validation_failed');
    const inverse = action === 'reopen' || action === 'unsnooze';
    let expected: NonNullable<Batch['items']> = [];
    if (id === undefined) {
      const invalid = validateBatch(body, inverse);
      if (invalid) return invalid;
      if (inverse) expected = body.items as NonNullable<Batch['items']>;
    } else if (inverse) {
      const version = inverseVersion(request);
      if (version instanceof Response) return version;
      expected = [{ id, expected_version: version }];
    }
    const ids =
      id === undefined ? (inverse ? expected.map((item) => item.id) : (body.ids ?? [])) : [id];
    const groupKeys = id === undefined ? (body.group_keys ?? []) : [];
    if (
      !Array.isArray(ids) ||
      !Array.isArray(groupKeys) ||
      !(ids as unknown[]).every((v) => typeof v === 'string') ||
      !(groupKeys as unknown[]).every((v) => typeof v === 'string') ||
      ids.length + groupKeys.length === 0
    )
      return problem(422, 'validation_failed', 'Name at least one item or group');
    const until = typeof body.until === 'string' ? Date.parse(body.until) : NaN;
    if (action === 'snooze') {
      if (body.until == null)
        return invalidFields([
          { pointer: '/until', code: 'required', message: '`until` is required to snooze' },
        ]);
      if (!Number.isFinite(until) || until <= Date.now() || until > Date.now() + 90 * 86400_000)
        return problem(422, 'validation_failed', 'until must be in the future and within 90 days');
    }
    const items = mockInbox.items.get(auth.session.userId) ?? new Map<string, MockInboxItem>();
    const visible = new Map(
      (await visibleItems(auth.session.userId)).map((item) => [item.id, item]),
    );
    const targets = new Set<string>(ids as string[]);
    for (const key of groupKeys) {
      const members = [...visible.values()].filter(
        (i) => i.group_key === key && ['open', 'snoozed'].includes(i.state),
      );
      if (members.length === 0) return problem(404, 'not_found');
      for (const member of members) targets.add(member.id);
    }
    if (targets.size > 200)
      return problem(422, 'validation_failed', 'A request changes at most 200 items');
    const selected = [...targets]
      .sort()
      .map((target) => (visible.has(target) ? items.get(target) : undefined));
    if (selected.some((i) => i === undefined)) return problem(404, 'not_found');
    const rows = selected as MockInboxItem[];
    if (inverse) {
      const stale = expected.flatMap((entry, index): FieldError[] =>
        rows.some((item) => item.id === entry.id && item.version !== entry.expected_version)
          ? [
              {
                pointer: `/items/${String(index)}/expected_version`,
                code: 'version_conflict',
                message: "the item's lifecycle version has changed",
              },
            ]
          : [],
      );
      if (stale.length) {
        if (id !== undefined) return versionConflict(view(required(rows[0])));
        return problem(412, 'version_conflict', 'Version conflict', { errors: stale });
      }
      if (
        rows.some(
          (item) =>
            item.state !== 'open' && item.state !== (action === 'reopen' ? 'done' : 'snoozed'),
        )
      )
        return problem(409, 'conflict', "this item's state cannot be restored by this action");
      const restoringKeys = new Set<string>();
      for (const item of rows) {
        if (item.state !== 'done' || item.dedupe_key == null) continue;
        const key = JSON.stringify([item.type_id, item.dedupe_key]);
        if (
          restoringKeys.has(key) ||
          [...items.values()].some(
            (other) =>
              other.id !== item.id &&
              other.type_id === item.type_id &&
              other.dedupe_key === item.dedupe_key &&
              ['open', 'snoozed'].includes(other.state),
          )
        )
          return problem(409, 'conflict', 'a newer item replaced this one');
        restoringKeys.add(key);
      }
    }
    if (
      action === 'done' &&
      rows.some((i) => !['done', 'resolved'].includes(i.state) && !i.done_allowed && !i.overflow)
    )
      return problem(409, 'conflict', 'This kind of item ends when its subject changes');
    if (action === 'snooze' && rows.some((i) => ['done', 'resolved'].includes(i.state)))
      return problem(409, 'conflict', 'A closed item cannot be snoozed');
    const now = new Date().toISOString();
    const changed: string[] = [];
    const result = rows
      .map((item) => {
        if (action === 'done' && ['done', 'resolved'].includes(item.state))
          return { ...view(item), group_count: 1 };
        if (inverse && item.state === 'open') return { ...view(item), group_count: 1 };
        const snoozedUntil = action === 'snooze' ? new Date(until).toISOString() : null;
        if (
          action === 'snooze' &&
          item.state === 'snoozed' &&
          Date.parse(item.snoozed_until ?? '') === until
        )
          return { ...view(item), group_count: 1 };
        const next: MockInboxItem = { ...item, ...(action === 'seen' ? {} : { updated_at: now }) };
        if (action === 'done' || action === 'snooze') {
          next.prior_state = item.state as 'open' | 'snoozed';
          next.prior_snoozed_until = item.snoozed_until ?? null;
          next.prior_seen_at = item.seen_at ?? null;
        }
        if (action === 'done') {
          next.state = 'done';
          next.snoozed_until = null;
        }
        if (action === 'snooze') {
          next.state = 'snoozed';
          next.snoozed_until = snoozedUntil;
        }
        if (inverse) {
          const restoreSnooze =
            item.prior_state === 'snoozed' &&
            Date.parse(item.prior_snoozed_until ?? '') > Date.parse(now);
          next.state = restoreSnooze ? 'snoozed' : 'open';
          next.snoozed_until = restoreSnooze ? (item.prior_snoozed_until ?? null) : null;
          if (item.prior_state != null) next.seen_at = item.prior_seen_at ?? null;
          clearHistory(next);
        }
        if ((action === 'done' || action === 'snooze') && next.seen_at == null) next.seen_at = now;
        if (action === 'seen' && next.seen_at == null) next.seen_at = now;
        if (action === 'unread') next.seen_at = null;
        items.set(next.id, next);
        if (next.state !== item.state || next.snoozed_until !== item.snoozed_until) {
          next.version++;
          changed.push(next.id);
          emitNotify('user:me', {
            kind:
              next.state === 'done'
                ? 'inbox.item.done'
                : next.state === 'snoozed'
                  ? 'inbox.item.snoozed'
                  : 'inbox.item.reopened',
          });
        }
        return { ...view(next), group_count: 1 };
      })
      .sort(newest);
    const response =
      id === undefined
        ? HttpResponse.json({ items: result, changed })
        : HttpResponse.json(required(result[0]), { headers: etag(required(result[0]).version) });
    return replay.remember(request, auth.session.userId, body, response);
  } finally {
    release();
    log.endedAt = Date.now();
  }
}

export const inboxHandlers: HttpHandler[] = [
  http.get('/api/v1/inbox/items', async ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['tab', 'limit', 'cursor']);
    if (params instanceof Response) return params;
    const limit = pageLimit(params);
    if (limit instanceof Response) return limit;
    const tab = (params.get('tab') ?? 'all') as Tab;
    if (!tabs.includes(tab)) return problem(422, 'invalid_query');
    let rows = rowsFor(await visibleItems(auth.session.userId), tab);
    if (params.has('cursor')) {
      const cursor = decodeCursor(required(params.get('cursor')));
      if (
        !object(cursor) ||
        cursor.tab !== tab ||
        !object(cursor.last) ||
        typeof cursor.last.id !== 'string' ||
        (tab === 'snoozed'
          ? typeof cursor.last.snoozed_until !== 'string' ||
            !Number.isFinite(Date.parse(cursor.last.snoozed_until))
          : typeof cursor.last.created_at !== 'string' ||
            !Number.isFinite(Date.parse(cursor.last.created_at)) ||
            typeof cursor.last.updated_at !== 'string' ||
            !Number.isFinite(Date.parse(cursor.last.updated_at)) ||
            !['bad', 'warn', 'info'].includes(String(cursor.last.severity)) ||
            !(
              cursor.last.due_at == null ||
              (typeof cursor.last.due_at === 'string' &&
                Number.isFinite(Date.parse(cursor.last.due_at)))
            ))
      )
        return problem(422, 'invalid_query', 'The cursor is invalid or belongs to another tab');
      rows = rows.filter((item) => compare(item, cursor.last as SortItem, tab) > 0);
    }
    const items = rows.slice(0, limit);
    const last = items.at(-1);
    const next_cursor =
      rows.length > limit && last
        ? encodeCursor({
            tab,
            last:
              tab === 'snoozed'
                ? { id: last.id, snoozed_until: last.snoozed_until ?? '1970-01-01T00:00:00Z' }
                : {
                    id: last.id,
                    severity: last.severity,
                    created_at: last.created_at,
                    updated_at: last.updated_at,
                    due_at: last.due_at ?? null,
                  },
          })
        : null;
    if (mockInbox.delayMs > 0) await delay(mockInbox.delayMs);
    if (mockInbox.failNext !== undefined) {
      const status = mockInbox.failNext;
      mockInbox.failNext = undefined;
      return problem(status, 'internal');
    }
    return HttpResponse.json({ items: items.map(view), next_cursor });
  }),
  http.get('/api/v1/inbox/counts', async () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const items = await visibleItems(auth.session.userId);
    return HttpResponse.json({
      ...Object.fromEntries(tabs.map((tab) => [tab, rowsFor(items, tab).length])),
      unread: rowsFor(items, 'all').filter((i) => i.seen_at == null).length,
    });
  }),
  http.post('/api/v1/inbox/items\\:batchUpdate', ({ request }) => action(request)),
  ...(['done', 'snooze', 'unread', 'reopen', 'unsnooze'] as const).map((verb) =>
    http.post<{ id: string }>(`/api/v1/inbox/items/:id\\:${verb}`, ({ params, request }) =>
      action(request, params.id, verb),
    ),
  ),
];

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
