/** WK1a's in-memory server for dev:mock and component tests. Wire DTOs stay server-shaped. */
import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import type { Problem } from '@wrapt/api-client/client';
import type { ProblemDocument } from '@wrapt/api-client/query';
import { generateKeyBetween } from 'fractional-indexing';
import { delay, http, HttpResponse, type HttpHandler, type JsonBodyType } from 'msw';
import type {
  BatchUpdate,
  BatchUpdateResult,
  BuiltInView,
  CancelReason,
  CodeLink,
  Condition,
  CreateTask,
  FieldDefDto,
  Filter,
  FlatPage,
  GroupKey,
  Json,
  QueryOp,
  QueryValue,
  Label,
  LabelRef,
  Relation,
  Task,
  TaskPatch,
  TaskPage,
  TaskQueryRequest,
  TaskStatus,
  TaskSummary,
  TaskType,
} from '@wrapt/api-client/platform';
import { MOCK_USERS } from './fixtures';
import { commitChange } from './realtime';
import { currentMockSession, currentMockUser, mockState } from './state';
import { mockFiles, resetMockFiles } from './file-state';

/** One write the mock received, in order. */
export interface RequestLog {
  method: string;
  path: string;
  idempotencyKey: string | null;
  ifMatch: string | null;
  body: unknown;
}

const MAYA = '0192f3a0-0000-7000-8000-000000000001';
const TOM = '0192f3a0-0000-7000-8000-000000000002';

// Server vocabulary and registry (WK1a enums/workflow, plan D9). Keep the mock independent of
// the client's parser, field registry and workflow implementation, so it can expose client bugs.
const STATUSES: readonly TaskStatus[] = [
  'suggested',
  'backlog',
  'todo',
  'in_progress',
  'in_review',
  'done',
  'canceled',
];
const PRIORITIES: readonly Task['priority'][] = ['urgent', 'high', 'medium', 'low', 'none'];
const priorityRank = (value: Task['priority']) => PRIORITIES.indexOf(value) + 1;
const statusCategory = (status: TaskStatus): Task['status_category'] =>
  (
    ({
      suggested: 'triage',
      backlog: 'backlog',
      todo: 'unstarted',
      in_progress: 'started',
      in_review: 'started',
      done: 'completed',
      canceled: 'canceled',
    }) as const
  )[status];
const cancelReasons = (suggestion: boolean): readonly CancelReason[] =>
  suggestion
    ? ['dismissed', 'superseded', 'stale', 'duplicate']
    : ['wont_do', 'duplicate', 'obsolete'];
type FieldType =
  | 'text'
  | 'enum'
  | 'number'
  | 'decimal'
  | 'date'
  | 'instant'
  | 'user'
  | 'ref'
  | 'text_array'
  | 'bool'
  | 'links';
interface QueryField {
  type: FieldType;
  operators: readonly QueryOp[];
  sortable: boolean;
  groupable: boolean;
  values?: readonly string[];
}
const OPS: Record<FieldType, readonly QueryOp[]> = {
  text: ['eq', 'neq', 'contains', 'starts_with'],
  enum: ['eq', 'neq', 'in', 'not_in'],
  number: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  decimal: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  date: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  instant: ['eq', 'lt', 'lte', 'gt', 'gte', 'between'],
  user: ['eq', 'neq', 'in', 'not_in'],
  ref: ['eq', 'neq', 'in', 'not_in'],
  text_array: ['contains_any', 'contains_all', 'contains_none', 'is_empty'],
  bool: ['eq', 'neq'],
  links: ['has'],
};
function queryField(name: string): QueryField | undefined {
  const entries: Record<string, [FieldType, boolean?, boolean?, boolean?, (readonly string[])?]> = {
    title: ['text', true],
    status: ['enum', false, true, false, STATUSES],
    status_category: [
      'enum',
      false,
      true,
      false,
      ['triage', 'backlog', 'unstarted', 'started', 'completed', 'canceled'],
    ],
    type: ['enum', false, true, false, ['dev', 'ab', 'sales', 'mkt', 'infra', 'harness']],
    priority: ['enum', false, true, false, PRIORITIES],
    priority_rank: ['number', true],
    assignee: ['user', false, true, true],
    creator: ['user'],
    labels: ['text_array', false, true],
    due: ['date', true, true, true],
    created_at: ['instant', true],
    updated_at: ['instant', true],
    completed_at: ['instant', true, false, true],
    canceled_at: ['instant', true, false, true],
    archived_at: ['instant', true, false, true],
    parent: ['ref', false, true, true],
    has_children: ['bool'],
    blocked: ['bool'],
    subscribed: ['bool'],
    source_kind: ['enum', false, true],
    source_ref: ['text', false, false, true],
    visibility: ['enum', false, false, false, ['org', 'restricted']],
    'custom.kind': ['enum', false, true, true, ['feature', 'bug', 'chore', 'spike']],
    'custom.surface': ['enum', false, true, true, ['web', 'app', 'email', 'api', 'other']],
    'custom.repos': ['text_array'],
    'custom.expected_effect': ['decimal', true, false, true],
    rank: ['text', true],
    linked: ['links'],
  };
  const entry = entries[name];
  if (!entry) return undefined;
  const [type, sortable = false, groupable = false, nullable = false, values] = entry;
  return {
    type,
    sortable,
    groupable,
    operators: nullable ? [...OPS[type], 'is_null'] : OPS[type],
    ...(values ? { values } : {}),
  };
}
const relativePattern =
  /^(today|yesterday|tomorrow|start_of_week|end_of_week|start_of_month|[+-][0-9]{1,5}[dwmy])$/;
function viewerZone(): string {
  return mockState.preferences.time_zone ?? currentMockUser()?.user.timezone ?? 'UTC';
}
function today(): string {
  const parts = new Intl.DateTimeFormat('en-US', {
    timeZone: viewerZone(),
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(new Date());
  const get = (type: string) => parts.find((part) => part.type === type)?.value ?? '';
  return `${get('year')}-${get('month')}-${get('day')}`;
}
const dueBuckets = ['overdue', 'today', 'this_week', 'next_week', 'later', 'earlier'];
function dueGroup(task: Task): GroupKey {
  if (!task.due_date) return null;
  const date = today();
  if (task.due_date < date)
    return ['done', 'canceled'].includes(task.status) ? 'earlier' : 'overdue';
  if (task.due_date === date) return 'today';
  const end = new Date(`${date}T00:00:00Z`);
  end.setUTCDate(end.getUTCDate() + ((7 - end.getUTCDay()) % 7));
  if (task.due_date <= end.toISOString().slice(0, 10)) return 'this_week';
  end.setUTCDate(end.getUTCDate() + 7);
  return task.due_date <= end.toISOString().slice(0, 10) ? 'next_week' : 'later';
}
function resolveRelative(filter: Filter): Filter {
  if ('and' in filter) return { and: filter.and.map(resolveRelative) };
  if ('or' in filter) return { or: filter.or.map(resolveRelative) };
  const value = filter.value;
  if (!value || Array.isArray(value) || typeof value !== 'object' || !('relative' in value))
    return filter;
  if (!relativePattern.test(value.relative)) invalidQuery('Invalid relative date.');
  const date = new Date(today() + 'T00:00:00Z');
  const expression = value.relative;
  if (expression === 'yesterday') date.setUTCDate(date.getUTCDate() - 1);
  else if (expression === 'tomorrow') date.setUTCDate(date.getUTCDate() + 1);
  else if (expression === 'start_of_week')
    date.setUTCDate(date.getUTCDate() - ((date.getUTCDay() + 6) % 7));
  else if (expression === 'end_of_week')
    date.setUTCDate(date.getUTCDate() + ((7 - date.getUTCDay()) % 7));
  else if (expression === 'start_of_month') date.setUTCDate(1);
  else if (expression !== 'today') {
    const n = Number(expression.slice(0, -1));
    const unit = expression.at(-1);
    if (unit === 'd' || unit === 'w')
      date.setUTCDate(date.getUTCDate() + n * (unit === 'w' ? 7 : 1));
    else {
      const day = date.getUTCDate();
      date.setUTCDate(1);
      date.setUTCMonth(date.getUTCMonth() + n * (unit === 'y' ? 12 : 1));
      const last = new Date(date);
      last.setUTCMonth(last.getUTCMonth() + 1, 0);
      date.setUTCDate(Math.min(day, last.getUTCDate()));
    }
  }
  if (!Number.isFinite(date.getTime()) || date.getUTCFullYear() < 0 || date.getUTCFullYear() > 9999)
    invalidQuery('Relative date is outside supported range.');
  const day = date.toISOString().slice(0, 10);
  return {
    ...filter,
    value: queryField(filter.field)?.type === 'instant' ? day + 'T00:00:00Z' : day,
  };
}
/** GET ListQuery DSL: quotes/escapes, comma OR, comparisons, negation and free text. */
function parse(source: string): { filter: Filter | null; text: string | null } {
  let at = 0;
  const filters: Filter[] = [];
  const words: string[] = [];
  function value(): string {
    if (source[at] === '"') {
      at += 1;
      let out = '';
      while (at < source.length) {
        const c = source[at++];
        if (c === '"') return out;
        if (c === '\\') {
          const next = source[at++];
          if (next !== '"' && next !== '\\') invalidQuery('Invalid escape.');
          out += next;
        } else out += c ?? '';
      }
      invalidQuery('Unterminated quote.');
    }
    const start = at;
    while (at < source.length && !/[\s,]/u.test(source[at] ?? '')) at += 1;
    if (start === at) invalidQuery('Expected a value.');
    return source.slice(start, at);
  }
  while (at < source.length) {
    if (/\s/u.test(source[at] ?? '')) {
      at += 1;
      continue;
    }
    const header = /^(-?)([a-z][a-z0-9_.]*)(:|<=|>=|<|>)/.exec(source.slice(at));
    if (!header) {
      if (source[at] === '"') words.push(value());
      else {
        const start = at;
        while (at < source.length && !/\s/u.test(source[at] ?? '')) at += 1;
        words.push(source.slice(start, at));
      }
      continue;
    }
    const name = header[2] ?? '';
    const field = queryField(name);
    if (!field || field.type === 'links') invalidQuery('Unknown DSL field.');
    at += header[0].length;
    const values = [value()];
    while (source[at] === ',') {
      at += 1;
      values.push(value());
    }
    const first = values[0] ?? '';
    const negated = header[1] === '-';
    const separator = header[3];
    const scalar = (v: string): QueryValue =>
      field.type === 'number' ? Number(v) : relativePattern.test(v) ? { relative: v } : v;
    if (separator !== ':') {
      if (negated || !['number', 'date', 'instant'].includes(field.type) || values.length !== 1)
        invalidQuery('Invalid comparison.');
      filters.push({
        field: name,
        op:
          ({ '<': 'lt', '<=': 'lte', '>': 'gt', '>=': 'gte' } as Record<string, QueryOp>)[
            separator ?? ''
          ] ?? 'eq',
        value: scalar(first),
      });
    } else if (field.type === 'bool') {
      if (!['true', 'false'].includes(first) || values.length !== 1)
        invalidQuery('Expected one boolean.');
      filters.push({ field: name, op: negated ? 'neq' : 'eq', value: first === 'true' });
    } else if (['enum', 'user', 'ref'].includes(field.type)) {
      filters.push({
        field: name,
        op: values.length > 1 ? (negated ? 'not_in' : 'in') : negated ? 'neq' : 'eq',
        value: values.length > 1 ? values : first,
      });
    } else {
      if (field.type === 'text_array')
        filters.push({
          field: name,
          op: negated ? 'contains_none' : 'contains_any',
          value: values,
        });
      else {
        if (negated) invalidQuery('This field has no negative operator.');
        const terms: Filter[] = values.map((v) => ({
          field: name,
          op: field.type === 'text' ? 'contains' : 'eq',
          value: scalar(v),
        }));
        filters.push(terms.length === 1 ? (terms[0] as Filter) : { or: terms });
      }
    }
  }
  return {
    filter: filters.length > 1 ? { and: filters } : (filters[0] ?? null),
    text: words.length ? words.join(' ') : null,
  };
}

const now = () => new Date().toISOString();
const uuid = () => crypto.randomUUID();
type Body = Record<string, unknown>;
const bytes = (value: string) => new TextEncoder().encode(value).byteLength;
const own = (value: object, key: string) => Object.hasOwn(value, key);

/** Error toggles for both Tasks and Files; resetMockTasks restores every default. */
const fileDefaults = () => ({
  unavailable: false,
  singleLimitBytes: 100 * 1024 ** 2,
  partSize: 16 * 1024 ** 2,
  maxBytes: 5 * 1024 ** 3,
  expirePartUrls: false,
  supersedeCompletions: 0,
  publishedCompletionConflicts: 0,
  failWrites: undefined as { status: number; times: number } | undefined,
});

function definition(
  key: string,
  label: string,
  type: string,
  position: number,
  options: FieldDefDto['options'] = {},
): FieldDefDto {
  return {
    id: `0192f3a1-0000-7000-8000-${String(position + 1).padStart(12, '0')}`,
    entity_type: 'task',
    key,
    label,
    type,
    position,
    options,
    required: false,
    rule: {},
    archived_at: null,
  };
}
const types: TaskType[] = [
  ['dev', 'Development', 'Code', '#5E6AD2'], // color-check-ignore: mirror the server's stored seed
  ['ab', 'A/B test', 'FlaskConical', '#A86BC2'], // color-check-ignore: mirror the server's stored seed
  ['sales', 'Sales', 'Handshake', '#45A887'], // color-check-ignore: mirror the server's stored seed
  ['mkt', 'Marketing', 'Megaphone', '#D59748'], // color-check-ignore: mirror the server's stored seed
  ['infra', 'Infrastructure', 'Server', '#5A94C5'], // color-check-ignore: mirror the server's stored seed
  ['harness', 'Wrapt', 'Layers', '#C66A80'], // color-check-ignore: mirror the server's stored seed
].map(([key = '', label = '', icon = '', color = ''], position) => ({
  key,
  label,
  icon,
  color,
  template_md: `## ${label}\n\n`,
  position,
  archived_at: null,
  fields:
    key === 'dev'
      ? [
          definition('kind', 'Kind', 'select', 0, {
            choices: ['feature', 'bug', 'chore', 'spike'],
          }),
          definition('repos', 'Repositories', 'multi_select', 1, {
            choices: ['web', 'api'],
            allow_other: true,
          }),
          definition('component', 'Component', 'text', 2),
        ]
      : key === 'ab'
        ? [
            definition('hypothesis', 'Hypothesis', 'text', 3, { max_len: 2000 }),
            definition('primary_metric', 'Primary metric', 'text', 4),
            definition('guardrails', 'Guardrails', 'text', 5, { max_lines: 2 }),
            definition('surface', 'Surface', 'select', 6, {
              choices: ['web', 'app', 'email', 'api', 'other'],
            }),
            definition('audience', 'Audience', 'text', 7),
            definition('expected_effect', 'Expected effect', 'number', 8, { min: -100, max: 1000 }),
          ]
        : key === 'mkt'
          ? [
              definition('channels', 'Channels', 'multi_select', 12, {
                choices: [],
                allow_other: true,
              }),
              definition('campaign', 'Campaign', 'text', 13, { max_len: 40 }),
              definition('launch_date', 'Launch date', 'date', 14),
              definition('target_metric', 'Target metric', 'text', 15),
            ]
          : [],
}));

const initialLabels = (): Label[] =>
  ['Product', 'Infrastructure'].map((name, i) => ({
    id: `0192f3a2-0000-7000-8000-${String(i + 1).padStart(12, '0')}`,
    name,
    color: 'var(--s1)',
    created_at: now(),
    created_by: MAYA,
    archived_at: null,
  }));
function build(number: number, title: string, status: TaskStatus = 'todo', type = 'dev'): Task {
  const key = `T-${String(number)}`;
  const at = now();
  return {
    id: `0198f0c1-0000-7000-8000-${String(number).padStart(12, '0')}`,
    key,
    ref: key,
    number,
    title,
    type,
    version: 1,
    created_at: at,
    updated_at: at,
    created_by: { user_id: MAYA, via: { type: 'user', user_id: MAYA } },
    updated_by: { user_id: MAYA, via: { type: 'user', user_id: MAYA } },
    archived_at: null,
    deleted_at: null,
    url: `/tasks/${key}`,
    description_md: types.find((t) => t.key === type)?.template_md ?? '',
    description_rev: 1,
    status,
    status_category: statusCategory(status),
    priority: 'none',
    assignee_id: null,
    rank: `a${String(number % 10)}`,
    due_date: null,
    started_at: ['in_progress', 'in_review'].includes(status) ? at : null,
    completed_at: status === 'done' ? at : null,
    canceled_at: status === 'canceled' ? at : null,
    cancel_reason: status === 'canceled' ? 'wont_do' : null,
    custom: {},
    visibility: 'org',
    principals: [],
    data_class: null,
    origin_channel: 'ui',
    ai_provenance: null,
    idempotency_key: null,
    labels: [],
    attachments: null,
    children: { total: 0, done: 0 },
    blocked: false,
    subscribed: false,
    parent: null,
    source: null,
    suggestion:
      status === 'suggested'
        ? {
            v: 1,
            suggested_by: { type: 'user', user_id: MAYA },
            assignee_hint: TOM,
            owner_hint: MAYA,
            confidence: 0.86,
            duplicates: [],
            edited_by_person: false,
            reminded_at: null,
            escalated_at: null,
          }
        : null,
  };
}
export { build as buildMockTask };
/**
 * Adds a task with a fixed number when it is not there yet, for another module's demo data (the
 * tasks Meetings' fixture calls link to); the next number and the descriptions follow.
 */
export function ensureMockTask(
  number: number,
  title: string,
  status: TaskStatus = 'todo',
  type = 'dev',
): void {
  const key = `T-${String(number)}`;
  if (mockTasks.items.has(key)) return;
  const raw = build(number, title, status, type);
  mockTasks.items.set(key, raw);
  mockTasks.descriptions.set(key, new Map([[1, raw.description_md]]));
  mockTasks.nextNumber = Math.max(mockTasks.nextNumber, number + 1);
}
function seed(): Task[] {
  const rows = [
    build(1, 'Prepare the product demo'),
    build(2, 'Try the new onboarding', 'backlog', 'ab'),
    build(3, 'Follow up with Northstar', 'in_progress', 'sales'),
    build(4, 'Review the launch brief', 'in_review', 'mkt'),
    build(5, 'Refresh the staging image', 'done', 'infra'),
    build(6, 'Improve the command palette', 'backlog', 'harness'),
    build(7, 'Retire the old preview', 'canceled'),
    build(8, 'Ask Northwind for a quote or short case study for the webinar', 'suggested'),
    build(9, 'Finish the webinar landing page and the three-email sequence', 'suggested', 'mkt'),
    build(10, 'Write the demo checklist'),
    build(11, 'Private planning'),
    build(12, 'Deleted fictional task'),
    build(205, 'Simplify pricing page layout'),
  ];
  const first = rows[0];
  const child = rows.find((r) => r.key === 'T-10');
  if (first) {
    first.assignee_id = MAYA;
    first.labels = initialLabels()
      .slice(0, 1)
      .map(({ id, name, color }) => ({ id, name, color }));
  }
  if (child) child.parent = 'T-1';
  const restricted = rows.find((r) => r.key === 'T-11');
  if (restricted) {
    restricted.visibility = 'restricted';
    restricted.principals = [MAYA];
  }
  const deleted = rows.find((r) => r.key === 'T-12');
  if (deleted) deleted.deleted_at = now();
  for (const task of rows.filter((r) => r.suggestion)) {
    task.source = {
      ref: 'T-1',
      anchor: null,
      meta: null,
      excerpt: 'A fictional action item from the demo.',
    };
    task.ai_provenance = { model: 'mock', generated: true };
    if (task.suggestion && first)
      task.suggestion.duplicates = [
        { id: first.id, key: first.key, title: first.title, similarity: 0.45 },
      ];
  }
  const lastRank = new Map<TaskStatus, string>();
  for (const task of rows) {
    task.rank = generateKeyBetween(lastRank.get(task.status) ?? null, null);
    lastRank.set(task.status, task.rank);
  }
  return rows;
}
function initialRelations(): Relation[] {
  return [
    {
      id: '0192f3a3-0000-7000-8000-000000000001',
      kind: 'blocks',
      from: 'T-2',
      to: 'T-1',
      created_at: now(),
      created_by: MAYA,
    },
  ];
}

export const mockTasks = {
  items: new Map<string, Task>(),
  relations: new Map<string, Relation>(),
  /** Pull requests and branches per task key (WK3). */
  codeLinks: new Map<string, CodeLink[]>(),
  /** GitHub is unreachable: linking answers 503. */
  githubDown: false,
  labels: initialLabels(),
  types,
  nextNumber: 206,
  enabled: true,
  delayMs: 0,
  failWrites: undefined as { status: number; times: number } | undefined,
  writes: [] as RequestLog[],
  /** Missing/expired base revisions can be simulated by deleting a history entry. */
  descriptions: new Map<string, Map<number, string>>(),
  subscriptions: new Map<string, Set<string>>(),
  /** The current user's favourite task keys, newest first. */
  favourites: [] as string[],
  /** Source ACLs known to the mock for privacy inheritance and widening checks. */
  sources: new Map<
    string,
    { visibility: 'org' | 'restricted'; principals: string[]; data_class?: string | null }
  >(),
  files: fileDefaults(),
};
interface Replay {
  fingerprint: string;
  body: JsonBodyType;
  status: number;
  headers: Record<string, string>;
}
const seen = new Map<string, Replay>();
export function resetMockTasks(): void {
  resetMockFiles();
  mockTasks.items = new Map(seed().map((task) => [task.key, task]));
  mockTasks.relations = new Map(initialRelations().map((r) => [r.id, r]));
  mockTasks.codeLinks = new Map();
  mockTasks.githubDown = false;
  mockTasks.labels = initialLabels();
  mockTasks.types = structuredClone(types);
  mockTasks.nextNumber = 206;
  mockTasks.enabled = true;
  mockTasks.delayMs = 0;
  mockTasks.failWrites = undefined;
  mockTasks.writes = [];
  mockTasks.descriptions = new Map(
    [...mockTasks.items].map(([key, task]) => [
      key,
      new Map([[task.description_rev, task.description_md]]),
    ]),
  );
  mockTasks.subscriptions = new Map([['T-1', new Set([MAYA])]]);
  mockTasks.favourites = [];
  mockTasks.sources.clear();
  mockTasks.files = fileDefaults();
  seen.clear();
}
resetMockTasks();

class Failure extends Error {
  constructor(
    readonly status: number,
    readonly code: Problem['code'],
    readonly extra: Partial<Problem> = {},
  ) {
    super(code);
  }
}
function invalid(pointer: string, message = 'The value is invalid.', code = 'invalid'): never {
  throw new Failure(422, 'validation_failed', { errors: [{ pointer, code, message }] });
}
function problem(error: Failure) {
  return HttpResponse.json(
    {
      type: `https://wrapt.example/problems/${error.code}`,
      title: error.code,
      status: error.status,
      code: error.code,
      ...error.extra,
    },
    {
      status: error.status,
      headers: { 'Content-Type': 'application/problem+json', 'Cache-Control': 'no-store' },
    },
  );
}
function object(value: unknown): value is Body {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
function unknowns(body: Body, allowed: readonly string[]) {
  for (const key of Object.keys(body))
    if (!allowed.includes(key)) invalid(`/${key}`, 'Unknown field.');
}
function role() {
  const user = currentMockUser();
  return mockState.users.find((u) => u.id === user?.user.id)?.role ?? user?.role;
}
/** Same Content predicate for tasks, refs, relation endpoints, child counts and file owners. */
export function canReadMockTask(task: Task, includeDeleted = false): boolean {
  const user = currentMockUser();
  if (!user || (!includeDeleted && task.deleted_at != null)) return false;
  if (
    task.data_class &&
    !user.dataClasses.includes(task.data_class as (typeof user.dataClasses)[number])
  )
    return false;
  const principal = task.principals.includes(user.user.id);
  return task.visibility === 'restricted' || role() === 'guest' ? principal : true;
}
function get(key: string, includeDeleted = false): Task {
  const task = mockTasks.items.get(key);
  if (!task || !canReadMockTask(task, includeDeleted)) throw new Failure(404, 'not_found');
  return task;
}
export function readMockTask(key: string): Task | undefined {
  const task = mockTasks.items.get(key);
  return task && canReadMockTask(task) ? project(task) : undefined;
}
/** Request-local aggregates: query sorting and paging must not rescan all tasks per field. */
function projectionContext() {
  const readable = new Map([...mockTasks.items].filter(([, task]) => canReadMockTask(task)));
  const children = new Map<string, Task['children']>();
  for (const task of readable.values()) {
    if (!task.parent) continue;
    const counts = children.get(task.parent) ?? { total: 0, done: 0 };
    counts.total += 1;
    if (task.status === 'done') counts.done += 1;
    children.set(task.parent, counts);
  }
  const blocked = new Set<string>();
  for (const relation of mockTasks.relations.values()) {
    const source = readable.get(relation.from);
    if (
      relation.kind === 'blocks' &&
      source &&
      !['done', 'canceled', 'suggested'].includes(source.status)
    )
      blocked.add(relation.to);
  }
  return { readable, children, blocked };
}
type ProjectionContext = ReturnType<typeof projectionContext>;

function project(task: Task, context = projectionContext()): Task {
  const parent = task.parent ? context.readable.get(task.parent) : undefined;
  return {
    ...structuredClone(task),
    attachments: mockTasks.files.unavailable
      ? null
      : [...mockFiles.items.values()]
          .filter((file) => file.owner_ref === task.key && file.status === 'ready')
          .sort((a, b) => a.created_at.localeCompare(b.created_at))
          .map(
            ({
              id,
              filename,
              content_type,
              size_bytes,
              created_at,
              created_by,
              agent_ref,
              content_url,
            }) => ({
              id,
              filename,
              content_type,
              size_bytes,
              created_at,
              created_by,
              agent_ref: agent_ref ?? null,
              created_by_name:
                mockState.users.find((user) => user.id === created_by)?.display_name ?? null,
              content_url,
            }),
          ),
    parent: parent?.key ?? null,
    children: { ...(context.children.get(task.key) ?? { total: 0, done: 0 }) },
    blocked: context.blocked.has(task.key),
    subscribed:
      mockTasks.subscriptions.get(task.key)?.has(currentMockSession()?.userId ?? '') ?? false,
    suggestion: task.suggestion
      ? {
          ...structuredClone(task.suggestion),
          duplicates: task.suggestion.duplicates.flatMap((hint) => {
            const t = context.readable.get(hint.key);
            return t ? [{ ...hint, title: t.title }] : [];
          }),
        }
      : null,
  };
}
function summary(task: Task, context: ProjectionContext): TaskSummary {
  const {
    id,
    key,
    title,
    status,
    priority,
    visibility,
    assignee_id,
    type,
    labels,
    due_date,
    parent,
    rank,
    children,
    blocked,
    updated_at,
    version,
    project: home,
  } = project(task, context);
  return {
    id,
    key,
    title,
    status,
    priority,
    visibility,
    assignee_id: assignee_id ?? null,
    type,
    labels,
    due_date: due_date ?? null,
    parent: parent ?? null,
    rank,
    children,
    blocked,
    ...(home ? { project: home } : {}),
    updated_at,
    version,
  };
}
export function resolveMockTaskRef(ref: string): ResolvedRefDto {
  const key = ref.toUpperCase();
  const task = mockTasks.items.get(key);
  const unavailable: ResolvedRefDto = {
    ref,
    canonical_ref: key,
    id: null,
    module: 'tasks',
    entity_type: 'task',
    title: null,
    chip_state: null,
    state: 'unavailable',
    url: null,
  };
  if (!task) return unavailable;
  if (!canReadMockTask(task, true))
    return { ...unavailable, state: role() === 'guest' ? 'unavailable' : 'restricted' };
  return {
    ref,
    canonical_ref: key,
    id: task.id,
    module: 'tasks',
    entity_type: 'task',
    title: task.deleted_at ? null : task.title,
    chip_state: task.deleted_at ? null : task.status,
    state: task.deleted_at ? 'deleted' : 'active',
    url: task.deleted_at ? null : task.url,
  };
}
function topRank(status: TaskStatus, except?: string): string {
  const ranks = [...mockTasks.items.values()]
    .filter((t) => t.status === status && !t.deleted_at && !t.archived_at && t.key !== except)
    .map((t) => t.rank)
    .sort();
  return generateKeyBetween(null, ranks[0] ?? null);
}
function enter(
  task: Task,
  status: TaskStatus,
  reason: CancelReason | null,
  operation: 'change' | 'accept' | 'dismiss' | 'restore' | 'create' = 'change',
) {
  if (!STATUSES.includes(status)) invalid('/status');
  // Only a dismissed suggestion (canceled and archived) keeps the suggestion-only reasons.
  const suggestion =
    task.suggestion != null &&
    (operation !== 'change' || (task.status === 'canceled' && task.archived_at != null));
  if (operation === 'change' && (task.status === 'suggested' || status === 'suggested'))
    invalid(
      '/status',
      'Suggestions can only be created, accepted, dismissed or restored.',
      'invalid_transition',
    );
  if (
    operation === 'accept' &&
    (task.status !== 'suggested' || !['todo', 'backlog'].includes(status))
  )
    invalid(
      '/status',
      'Only suggestions can be accepted into To do or Backlog.',
      'invalid_transition',
    );
  if (operation === 'dismiss' && task.status !== 'suggested')
    invalid('/status', 'Only suggestions can be dismissed.', 'invalid_transition');
  if (
    status === 'canceled' ? !reason || !cancelReasons(suggestion).includes(reason) : reason !== null
  )
    invalid(
      '/cancel_reason',
      'Cancellation requires a reason valid for this task origin.',
      'invalid_reason',
    );
  const at = now();
  task.status = status;
  task.status_category = statusCategory(status);
  if (['in_progress', 'in_review'].includes(status)) task.started_at ??= at;
  task.completed_at = status === 'done' ? (task.completed_at ?? at) : null;
  task.canceled_at = status === 'canceled' ? (task.canceled_at ?? at) : null;
  task.cancel_reason = reason;
}
function validateCustom(type: string, custom: Record<string, Json>) {
  if (bytes(JSON.stringify(custom)) > 16 * 1024) invalid('/custom', 'Use at most 16 KiB.');
  const fields = mockTasks.types.find((t) => t.key === type)?.fields ?? [];
  for (const [key, value] of Object.entries(custom)) {
    const def = fields.find((f) => f.key === key);
    const pointer = `/custom/${key}`;
    if (!def) invalid(pointer, 'Unknown field for this task type.');
    if (value === null) continue;
    const raw = object(def.options) ? def.options : {};
    const opts = {
      max_len: typeof raw.max_len === 'number' ? raw.max_len : null,
      max_lines: typeof raw.max_lines === 'number' ? raw.max_lines : null,
      min: typeof raw.min === 'number' ? raw.min : null,
      max: typeof raw.max === 'number' ? raw.max : null,
      allow_other: raw.allow_other === true,
      choices: Array.isArray(raw.choices)
        ? raw.choices.filter((v): v is string => typeof v === 'string')
        : [],
    };
    if (
      def.type === 'text' &&
      (typeof value !== 'string' ||
        (opts.max_len != null && Array.from(value).length > opts.max_len) ||
        (opts.max_lines != null && value.split('\n').length > opts.max_lines))
    )
      invalid(pointer);
    if (
      def.type === 'select' &&
      (typeof value !== 'string' || (!opts.allow_other && !opts.choices.includes(value)))
    )
      invalid(pointer);
    if (
      def.type === 'multi_select' &&
      (!Array.isArray(value) ||
        value.some(
          (v) => typeof v !== 'string' || (!opts.allow_other && !opts.choices.includes(v)),
        ))
    )
      invalid(pointer);
    if (
      def.type === 'number' &&
      (typeof value !== 'number' ||
        !Number.isFinite(value) ||
        (opts.min != null && value < opts.min) ||
        (opts.max != null && value > opts.max))
    )
      invalid(pointer);
  }
}
function merge(target: Record<string, Json>, patch: Record<string, Json>): Record<string, Json> {
  const next = { ...target };
  for (const [key, value] of Object.entries(patch)) {
    if (value === null) Reflect.deleteProperty(next, key);
    else next[key] = object(value) ? merge(object(next[key]) ? next[key] : {}, value) : value;
  }
  return next;
}
function labelsFor(names: string[]): LabelRef[] {
  if (names.length > 50) invalid('/labels', 'Use at most 50 labels.');
  return [...new Set(names.map((n) => n.trim().toLowerCase()))].map((normalized) => {
    const name = names.find((n) => n.trim().toLowerCase() === normalized)?.trim() ?? '';
    if (!name || Array.from(name).length > 64) invalid('/labels');
    let label = mockTasks.labels.find((l) => l.name.toLowerCase() === normalized);
    if (!label) {
      label = {
        id: uuid(),
        name,
        color: 'var(--s1)',
        created_at: now(),
        created_by: currentMockSession()?.userId ?? MAYA,
        archived_at: null,
      };
      mockTasks.labels.push(label);
    }
    return { id: label.id, name: label.name, color: label.color };
  });
}
function validateParent(task: Task, parent: string | null) {
  if (parent === null) return;
  const candidate = mockTasks.items.get(parent);
  if (
    !candidate ||
    !canReadMockTask(candidate) ||
    candidate.parent ||
    parent === task.key ||
    [...mockTasks.items.values()].some((t) => t.parent === task.key && !t.deleted_at)
  )
    invalid('/parent', 'Choose a readable top-level parent.');
}
const PATCH_KEYS = [
  'title',
  'type',
  'status',
  'cancel_reason',
  'priority',
  'assignee_id',
  'project_id',
  'labels',
  'due_date',
  'parent',
  'custom',
  'expected_version',
];
/** The removed Project property: null is ignored (old clients), a value answers 422. */
function rejectRemovedProject(body: Body) {
  if (own(body, 'project_id') && body.project_id !== null)
    invalid('/project_id', 'Project was removed from tasks; use the project switcher.', 'removed');
}
function patched(current: Task, body: Body): Task {
  unknowns(body, PATCH_KEYS);
  const next = structuredClone(current);
  for (const name of ['title', 'type', 'status', 'priority'])
    if (own(body, name) && typeof body[name] !== 'string') invalid(`/${name}`);
  if (own(body, 'title')) {
    const title = String(body.title).trim();
    if (Array.from(title).length < 1 || Array.from(title).length > 255)
      invalid('/title', 'Use 1 to 255 characters.', 'length');
    next.title = title;
  }
  if (body.type !== undefined) {
    const type = mockTasks.types.find((t) => t.key === body.type && !t.archived_at);
    if (!type) invalid('/type');
    next.type = type.key;
    next.custom = Object.fromEntries(
      Object.entries(next.custom).filter(([key]) => type.fields.some((f) => f.key === key)),
    );
    if (
      !next.description_md ||
      next.description_md === mockTasks.types.find((t) => t.key === current.type)?.template_md
    )
      next.description_md = type.template_md;
  }
  if (body.priority !== undefined) {
    if (!PRIORITIES.includes(body.priority as Task['priority'])) invalid('/priority');
    next.priority = body.priority as Task['priority'];
  }
  if (own(body, 'status') || own(body, 'cancel_reason')) {
    const status = (body.status ?? next.status) as TaskStatus;
    const reason = own(body, 'cancel_reason')
      ? (body.cancel_reason as CancelReason | null)
      : status === 'canceled'
        ? (next.cancel_reason ?? null)
        : null;
    enter(next, status, reason);
    if (status !== current.status) next.rank = topRank(status, next.key);
  }
  for (const name of ['assignee_id', 'due_date', 'parent'] as const)
    if (own(body, name)) {
      if (body[name] !== null && typeof body[name] !== 'string') invalid(`/${name}`);
      next[name] = body[name];
    }
  validateParent(next, next.parent ?? null);
  rejectRemovedProject(body);
  if (
    next.due_date &&
    (!/^\d{4}-\d{2}-\d{2}$/.test(next.due_date) || Number.isNaN(Date.parse(next.due_date)))
  )
    invalid('/due_date');
  if (
    next.assignee_id &&
    (!MOCK_USERS.some((u) => u.user.id === next.assignee_id) ||
      (next.visibility === 'restricted' && !next.principals.includes(next.assignee_id)))
  )
    invalid('/assignee_id');
  if (body.custom !== undefined) {
    if (!object(body.custom)) invalid('/custom');
    next.custom = merge(next.custom, body.custom);
  }
  validateCustom(next.type, next.custom);
  if (body.labels !== undefined) {
    if (!Array.isArray(body.labels) || body.labels.some((l) => typeof l !== 'string'))
      invalid('/labels');
    // Label creation happens after all other validation, so a refused patch has no side effects.
    next.labels = labelsFor(body.labels as string[]);
  }
  if (
    next.suggestion &&
    currentMockSession()?.userId !==
      (next.suggestion.suggested_by.type === 'user'
        ? next.suggestion.suggested_by.user_id
        : undefined)
  )
    next.suggestion.edited_by_person = true;
  return next;
}
function precondition(task: Task, request: Request, body: Body = {}) {
  const header = request.headers.get('If-Match');
  const expected =
    body.expected_version ?? (header ? Number(header.replaceAll('"', '')) : undefined);
  if (expected !== undefined && expected !== task.version)
    throw new Failure(412, 'version_conflict', {
      current: project(task),
      current_version: task.version,
    });
}
function save(
  task: Task,
  event = 'tasks.task.updated',
  fields?: string[],
  request?: Request,
): Task {
  const old = mockTasks.items.get(task.key);
  task.version = (old?.version ?? 0) + 1;
  if (
    old &&
    old.description_md !== task.description_md &&
    old.description_rev === task.description_rev
  ) {
    task.description_rev += 1;
    const history = mockTasks.descriptions.get(task.key) ?? new Map<number, string>();
    history.set(task.description_rev, task.description_md);
    mockTasks.descriptions.set(task.key, history);
  }
  task.updated_at = now();
  const userId = currentMockSession()?.userId ?? MAYA;
  task.updated_by = { user_id: userId, via: { type: 'user', user_id: userId } };
  mockTasks.items.set(task.key, task);
  if (task.status === 'done' && old?.status !== 'done')
    for (const listener of mockTaskDoneListeners) listener(task.key);
  commitChange([`entity:${task.key}`, 'collection:tasks'], {
    ref: task.key,
    event_type: event,
    op: event.endsWith('.deleted') ? 'deleted' : old ? 'updated' : 'created',
    version: task.version,
    ...(fields ? { fields } : {}),
    ...(request?.headers.get('Idempotency-Key')
      ? { client_key: request.headers.get('Idempotency-Key') }
      : {}),
  });
  return project(task);
}
/**
 * Another module's mock hears of a task that was completed (the CRM mirror clears the next action
 * of the deal that points at it). Registered once at module load; never reset.
 */
export const mockTaskDoneListeners: ((key: string) => void)[] = [];
/**
 * Puts a task into the mock as another module's fixtures name it (no feed commit): the CRM's
 * next actions point at `sales` tasks. Re-registering a key replaces the task.
 */
export function registerMockTask(
  number: number,
  title: string,
  options: { status?: TaskStatus; type?: string; due?: string | null } = {},
): Task {
  const raw = build(number, title, options.status ?? 'todo', options.type ?? 'sales');
  raw.due_date = options.due ?? null;
  raw.rank = topRank(raw.status);
  mockTasks.items.set(raw.key, raw);
  mockTasks.descriptions.set(raw.key, new Map([[1, raw.description_md]]));
  return raw;
}
/** Simulate the GitHub consumers changing a task's links: a change frame, no task version bump. */
export function emitCodeLinkChange(key: string): void {
  const task = get(key);
  commitChange([`entity:${key}`, 'collection:tasks'], {
    ref: key,
    event_type: 'tasks.code_link.updated',
    op: 'updated',
    version: task.version,
  });
}
/** Fictional pull requests the Wrapt GitHub App can see, by `owner/repo#number`. */
const visiblePulls: Record<string, { title: string; state: CodeLink['state']; login: string }> = {
  'acme-example/app#42': { title: 'Show invitation expiry', state: 'open', login: 'maya-example' },
  'acme-example/app#43': {
    title: 'Draft the receipts email',
    state: 'draft',
    login: 'sam-example',
  },
  'acme-example/web#7': { title: 'Retire the old preview', state: 'merged', login: 'tom-example' },
};
function linkPullRequest(task: Task, body: Body): CodeLink {
  const url = typeof body.url === 'string' ? body.url : '';
  const match = /^https:\/\/github\.com\/([\w.-]+)\/([\w.-]+)\/pull\/(\d+)(?:[/?#].*)?$/.exec(url);
  if (!match) invalid('/url', 'That is not a GitHub pull request URL.', 'invalid_url');
  const [, owner = '', repo = '', digits = ''] = match;
  if (mockTasks.githubDown) throw new Failure(503, 'service_unavailable');
  const number = Number(digits);
  const found = visiblePulls[`${owner}/${repo}#${digits}`];
  if (!found)
    invalid('/url', 'The Wrapt GitHub App cannot see that pull request.', 'pull_request_not_found');
  const rows = mockTasks.codeLinks.get(task.key) ?? [];
  const existing = rows.find(
    (row) => row.kind === 'pr' && row.url === `https://github.com/${owner}/${repo}/pull/${digits}`,
  );
  const at = now();
  const created: CodeLink = existing ?? {
    id: `0192f3a4-0000-7000-8000-${String(900 + rows.length + number).padStart(12, '0')}`,
    kind: 'pr',
    provider: 'github',
    repository: { id: 1000, full_name: `${owner}/${repo}` },
    number,
    branch: null,
    url: `https://github.com/${owner}/${repo}/pull/${digits}`,
    title: found.title,
    state: found.state,
    closing: body.closing !== false,
    source: 'api',
    author: { login: found.login, user: null },
    created_at: at,
    updated_at: at,
  };
  if (!existing) mockTasks.codeLinks.set(task.key, [...rows, created]);
  return created;
}
/** Simulate an independent person's edit and its real feed commit. */
export function updateTask(key: string, patch: TaskPatch): Task {
  return save(patched(get(key), patch), 'tasks.task.updated', Object.keys(patch));
}
/** Create a task as another module would (a review proposal applied), with its feed commit. */
export function createMockTask(title: string, status: TaskStatus = 'todo', type = 'dev'): Task {
  const raw = build(mockTasks.nextNumber, title, status, type);
  raw.rank = topRank(raw.status);
  mockTasks.nextNumber += 1;
  mockTasks.descriptions.set(raw.key, new Map([[1, raw.description_md]]));
  return save(raw, 'tasks.task.created');
}
function json(value: JsonBodyType, status = 200, headers: Record<string, string> = {}) {
  return HttpResponse.json(value, { status, headers: { 'Cache-Control': 'no-store', ...headers } });
}
function taskResponse(task: Task, status = 200) {
  return json(task, status, {
    ETag: `"${String(task.version)}"`,
    ...(status === 201 ? { Location: `/api/v1/tasks/${task.key}` } : {}),
  });
}

async function handle(
  request: Request,
  write: boolean,
  action: (body: Body) => Response | Promise<Response>,
): Promise<Response> {
  try {
    const session = currentMockSession();
    if (!session) throw new Failure(401, 'unauthenticated');
    if (request.method !== 'GET' && request.headers.get('X-CSRF-Token') !== session.csrfToken)
      throw new Failure(403, 'forbidden');
    if (!mockTasks.enabled) throw new Failure(503, 'service_unavailable');
    if (mockTasks.delayMs > 0) await delay(mockTasks.delayMs);
    const raw = request.method === 'GET' ? '' : await request.text();
    let parsed: unknown;
    try {
      parsed = raw ? JSON.parse(raw) : {};
    } catch {
      throw new Failure(400, 'malformed_request');
    }
    if (!object(parsed)) invalid('/', 'Use a JSON object.');
    const body = parsed;
    if (!write) return await action(body);
    mockTasks.writes.push({
      method: request.method,
      path: new URL(request.url).pathname,
      idempotencyKey: request.headers.get('Idempotency-Key'),
      ifMatch: request.headers.get('If-Match'),
      body: raw ? body : undefined,
    });
    const failure = mockTasks.failWrites;
    if (failure && failure.times > 0) {
      failure.times -= 1;
      throw new Failure(
        failure.status,
        failure.status === 503
          ? 'service_unavailable'
          : failure.status >= 500
            ? 'internal'
            : 'validation_failed',
      );
    }
    const key = request.headers.get('Idempotency-Key');
    const scope = `${session.userId}:${key ?? ''}`;
    const fingerprint = `${request.method}:${new URL(request.url).pathname}:${JSON.stringify(body)}`;
    const replay = key ? seen.get(scope) : undefined;
    if (replay) {
      if (replay.fingerprint !== fingerprint) throw new Failure(409, 'conflict');
      const resources = Array.isArray(replay.body) ? replay.body : [replay.body];
      for (const resource of resources as unknown[]) {
        if (!object(resource)) continue;
        for (const ref of [resource.ref, resource.from, resource.to]) {
          if (typeof ref !== 'string' || !ref.startsWith('T-')) continue;
          const task = mockTasks.items.get(ref);
          if (!task || !canReadMockTask(task)) throw new Failure(409, 'conflict');
        }
      }
      return replay.status === 204
        ? new HttpResponse(null, { status: 204 })
        : json(replay.body, replay.status, replay.headers);
    }
    const response = await action(body);
    if (key && response.ok) {
      const text = await response.clone().text();
      const replayBody = (text ? JSON.parse(text) : null) as JsonBodyType;
      seen.set(scope, {
        fingerprint,
        body: replayBody,
        status: response.status,
        headers: Object.fromEntries(response.headers),
      });
    }
    return response;
  } catch (error) {
    if (error instanceof Failure) return problem(error);
    throw error;
  }
}

const builtIn = (
  id: string,
  name: string,
  filter: Filter,
  extra: Partial<BuiltInView['layout']> = {},
): BuiltInView => ({
  id,
  name,
  query: {
    filter,
    sort: [
      { field: 'priority_rank', dir: 'asc' },
      { field: 'rank', dir: 'asc' },
    ],
  },
  layout: {
    view: 'board',
    completed_window: '14d',
    include_suggested: false,
    base_view: null,
    properties: [],
    ...extra,
  },
});
const OPEN: Filter = {
  field: 'status_category',
  op: 'in',
  value: ['backlog', 'unstarted', 'started'],
};
export const mockBuiltinViews: BuiltInView[] = [
  builtIn('all_open', 'All open', OPEN),
  builtIn('my_assigned', 'Assigned to me', {
    and: [OPEN, { field: 'assignee', op: 'eq', value: '@me' }],
  }),
  builtIn('my_created', 'Created by me', {
    and: [OPEN, { field: 'creator', op: 'eq', value: '@me' }],
  }),
  builtIn('my_subscribed', 'Subscribed', {
    and: [OPEN, { field: 'subscribed', op: 'eq', value: true }],
  }),
  builtIn(
    'suggested',
    'Suggested',
    { field: 'status', op: 'eq', value: 'suggested' },
    { view: 'list', include_suggested: true },
  ),
  builtIn('overdue', 'Overdue', {
    and: [OPEN, { field: 'due', op: 'lt', value: { relative: 'today' } }],
  }),
  builtIn(
    'due_today',
    'Due today',
    { and: [OPEN, { field: 'due', op: 'eq', value: { relative: 'today' } }] },
    { view: 'list' },
  ),
  builtIn(
    'due_this_week',
    'Due this week',
    {
      and: [
        OPEN,
        { field: 'due', op: 'gte', value: { relative: 'today' } },
        { field: 'due', op: 'lte', value: { relative: 'end_of_week' } },
      ],
    },
    { view: 'list' },
  ),
  builtIn('blocked', 'Blocked', { and: [OPEN, { field: 'blocked', op: 'eq', value: true }] }),
  builtIn(
    'recently_completed',
    'Recently completed',
    { field: 'status', op: 'eq', value: 'done' },
    { view: 'list', completed_window: '7d' },
  ),
  builtIn(
    'canceled',
    'Canceled',
    { field: 'status', op: 'eq', value: 'canceled' },
    { view: 'list' },
  ),
  builtIn(
    'archived',
    'Archived',
    { field: 'archived_at', op: 'is_null', value: false },
    { view: 'list' },
  ),
];
function conditions(filter: Filter | null | undefined): Condition[] {
  return !filter
    ? []
    : 'and' in filter
      ? filter.and.flatMap(conditions)
      : 'or' in filter
        ? filter.or.flatMap(conditions)
        : [filter];
}
function valueOf(task: Task, name: string, context: ProjectionContext): Json {
  switch (name) {
    case 'assignee':
      return task.assignee_id ?? null;
    case 'creator':
      return task.created_by.user_id;
    case 'priority_rank':
      return priorityRank(task.priority);
    case 'due':
      return task.due_date ?? null;
    case 'labels':
      return task.labels.map((l) => l.name);
    case 'parent':
      return task.parent && context.readable.has(task.parent) ? task.parent : null;
    case 'has_children':
      return (context.children.get(task.key)?.total ?? 0) > 0;
    case 'blocked':
      return context.blocked.has(task.key);
    case 'subscribed':
      return (
        mockTasks.subscriptions.get(task.key)?.has(currentMockSession()?.userId ?? '') ?? false
      );
    case 'source_ref':
      return task.source?.ref ?? null;
    case 'source_kind':
      return (
        ({ T: 'task', M: 'meeting', TH: 'thread', L: 'loop', N: 'note' } as Record<string, string>)[
          task.source?.ref.split('-')[0] ?? ''
        ] ?? 'manual'
      );
    default:
      return name.startsWith('custom.')
        ? (task.custom[name.slice(7)] ?? (name === 'custom.repos' ? [] : null))
        : (task[name as keyof Task] ?? null);
  }
}
function evaluate(task: Task, filter: Filter, context: ProjectionContext): boolean {
  if ('and' in filter) return filter.and.every((f) => evaluate(task, f, context));
  if ('or' in filter) return filter.or.some((f) => evaluate(task, f, context));
  const value = valueOf(task, filter.field, context);
  const expected = filter.value === '@me' ? currentMockSession()?.userId : filter.value;
  const list = Array.isArray(expected)
    ? expected.map((v) => (v === '@me' ? currentMockSession()?.userId : v))
    : [];
  switch (filter.op) {
    case 'eq':
      return value !== null && value === expected;
    case 'neq':
      return value !== null && value !== expected;
    case 'is_null':
      return (value == null) === (expected !== false);
    case 'in':
      return list.includes(value as string);
    case 'not_in':
      return value !== null && !list.includes(value as string);
    case 'contains':
      return (
        typeof value === 'string' &&
        typeof expected === 'string' &&
        value.toLowerCase().includes(expected.toLowerCase())
      );
    case 'starts_with':
      return (
        typeof value === 'string' &&
        typeof expected === 'string' &&
        value.toLowerCase().startsWith(expected.toLowerCase())
      );
    case 'contains_any':
      return Array.isArray(value) && list.some((v) => value.includes(v));
    case 'contains_all':
      return Array.isArray(value) && list.every((v) => value.includes(v));
    case 'contains_none':
      return Array.isArray(value) && list.every((v) => !value.includes(v));
    case 'is_empty':
      return (Array.isArray(value) && value.length === 0) === (expected !== false);
    case 'between':
      return value != null && value >= (list[0] as string) && value <= (list[1] as string);
    case 'lt':
      return value != null && value < (expected as string);
    case 'lte':
      return value != null && value <= (expected as string);
    case 'gt':
      return value != null && value > (expected as string);
    case 'gte':
      return value != null && value >= (expected as string);
    case 'has':
      return false;
  }
}
function invalidQuery(message: string): never {
  throw new Failure(400, 'invalid_query', { detail: message });
}
function validateFilter(input: unknown, depth = 0, budget = { nodes: 0, conditions: 0 }) {
  if (!object(input) || depth > 3) invalidQuery('Invalid filter nesting depth.');
  if (++budget.nodes > 64) invalidQuery('Filter exceeds 64 nodes.');
  if ('and' in input || 'or' in input) {
    const children = 'and' in input ? input.and : input.or;
    if (!Array.isArray(children) || children.length === 0 || children.length > 50)
      invalidQuery('Invalid condition group.');
    for (const child of children) validateFilter(child, depth + 1, budget);
    return;
  }
  if (typeof input.field !== 'string' || typeof input.op !== 'string')
    invalidQuery('Invalid condition.');
  const filter = input as unknown as Condition;
  if (++budget.conditions > 20) invalidQuery('Filter exceeds 20 conditions.');
  const field = queryField(filter.field);
  if (!field || !field.operators.includes(filter.op)) invalidQuery('Unknown field or operator.');
  if (['is_null', 'is_empty'].includes(filter.op)) {
    if (filter.value !== undefined && typeof filter.value !== 'boolean')
      invalidQuery('Expected a boolean.');
    return;
  }
  const array = [
    'in',
    'not_in',
    'between',
    'contains_any',
    'contains_all',
    'contains_none',
  ].includes(filter.op);
  if (
    array &&
    (!Array.isArray(filter.value) ||
      filter.value.length < 1 ||
      filter.value.length > 500 ||
      (filter.op === 'between' && filter.value.length !== 2))
  )
    invalidQuery('Expected an array of values.');
  const values = Array.isArray(filter.value) ? filter.value : [filter.value];
  if (values.some((value) => value == null)) invalidQuery('Use is_null for null values.');
  if (
    ['number', 'decimal'].includes(field.type) &&
    values.some((value) => typeof value !== 'number' || !Number.isFinite(value))
  )
    invalidQuery('Expected a number.');
  if (
    ['enum', 'text', 'user', 'ref', 'text_array'].includes(field.type) &&
    values.some((value) => typeof value !== 'string')
  )
    invalidQuery('Expected text values.');
  if (
    ['date', 'instant'].includes(field.type) &&
    values.some(
      (value) =>
        typeof value !== 'string' &&
        !(object(value) && 'relative' in value && typeof value.relative === 'string'),
    )
  )
    invalidQuery('Expected a date.');
  if (field.values && values.some((v) => typeof v === 'string' && !field.values?.includes(v)))
    invalidQuery('Unknown enum value.');
  if (field.type === 'bool' && typeof filter.value !== 'boolean')
    invalidQuery('Expected a boolean.');
}
function query(body: TaskQueryRequest): TaskPage {
  const view = body.view ? mockBuiltinViews.find((v) => v.id === body.view) : undefined;
  if (body.view && !view) invalidQuery('Unknown built-in view.');
  // Server view/default filters have their own budget, separate from user conditions.
  if (body.filter) validateFilter(body.filter);
  if (view?.query.filter) validateFilter(view.query.filter);
  let filter = body.filter;
  if (view?.query.filter)
    filter = filter ? { and: [view.query.filter, filter] } : view.query.filter;
  if (filter) {
    filter = resolveRelative(filter);
  }
  const terms = conditions(filter);
  const explicitSuggested = terms.some(
    (c) => c.field === 'status' && JSON.stringify(c.value).includes('suggested'),
  );
  const explicitClosed = terms.some(
    (c) =>
      ['archived_at', 'completed_at', 'canceled_at'].includes(c.field) ||
      (c.field === 'status' &&
        ['done', 'canceled'].some((s) => JSON.stringify(c.value).includes(s))),
  );
  const window = body.completed_window ?? view?.layout.completed_window ?? '14d';
  if (!['1d', '7d', '14d', '30d', 'all'].includes(window))
    invalidQuery('Invalid completed window.');
  const days = window === 'all' ? Infinity : Number.parseInt(window);
  const text = body.text?.toLowerCase().trim();
  const context = projectionContext();
  let rows = [...mockTasks.items.values()].filter(
    (t) =>
      canReadMockTask(t) &&
      (terms.some((c) => c.field === 'archived_at') || !t.archived_at) &&
      ((body.include_suggested ?? view?.layout.include_suggested) ||
        explicitSuggested ||
        t.status !== 'suggested') &&
      (explicitClosed ||
        !['done', 'canceled'].includes(t.status) ||
        Date.parse(t.completed_at ?? t.canceled_at ?? '') >= Date.now() - days * 86_400_000) &&
      (!filter || evaluate(t, filter, context)) &&
      (!text || `${t.title}\n${t.description_md}`.toLowerCase().includes(text)),
  );
  const sort = body.sort?.length
    ? body.sort
    : (view?.query.sort ?? [
        { field: 'priority_rank', dir: 'asc' },
        { field: 'rank', dir: 'asc' },
      ]);
  for (const key of sort)
    if (
      !queryField(key.field)?.sortable ||
      (key.dir !== undefined && !['asc', 'desc'].includes(key.dir))
    )
      invalidQuery('Unsupported sort.');
  rows = rows.sort((a, b) => {
    for (const key of sort) {
      const x = valueOf(a, key.field, context);
      const y = valueOf(b, key.field, context);
      const cmp = x == null ? (y == null ? 0 : 1) : y == null ? -1 : x < y ? -1 : x > y ? 1 : 0;
      if (cmp) return cmp * (key.dir === 'desc' ? -1 : 1);
    }
    return a.id.localeCompare(b.id);
  });
  const limit = body.group_by?.per_group_limit ?? body.limit ?? 50;
  if (!Number.isInteger(limit) || limit < 1 || limit > 200)
    invalidQuery('Limit must be between 1 and 200.');
  const signature = JSON.stringify({ filter, text, sort, group: body.group_by?.field ?? null });
  let boundary: string | undefined;
  let cursorGroup: GroupKey | undefined;
  if (body.cursor) {
    try {
      const cursor = JSON.parse(
        new TextDecoder().decode(Uint8Array.from(atob(body.cursor), (c) => c.charCodeAt(0))),
      ) as {
        signature: string;
        last: string;
        group: GroupKey;
      };
      if (cursor.signature !== signature) invalidQuery('Cursor does not match query.');
      boundary = cursor.last;
      cursorGroup = cursor.group;
    } catch {
      invalidQuery('Invalid cursor.');
    }
  }
  const page = (items: Task[], group: GroupKey = null): FlatPage => {
    if (boundary && cursorGroup !== group) invalidQuery('Cursor does not match group.');
    const start = boundary ? items.findIndex((t) => t.key === boundary) + 1 : 0;
    if (boundary && start === 0) invalidQuery('Cursor boundary is unavailable.');
    const selected = items.slice(start, start + limit);
    return {
      items: selected.map((task) => summary(task, context)),
      next_cursor:
        start + limit < items.length
          ? btoa(
              Array.from(
                new TextEncoder().encode(
                  JSON.stringify({ signature, last: selected.at(-1)?.key, group }),
                ),
                (byte) => String.fromCharCode(byte),
              ).join(''),
            )
          : null,
    };
  };
  if (body.group_by) {
    const group = body.group_by;
    if (!queryField(group.field)?.groupable) invalidQuery('Unsupported grouping.');
    const groups = new Map<GroupKey, Task[]>();
    for (const task of rows) {
      const keys: GroupKey[] =
        group.field === 'labels'
          ? task.labels.length
            ? task.labels.map((label) => label.name)
            : [null]
          : [
              group.field === 'due'
                ? dueGroup(task)
                : (valueOf(task, group.field, context) as GroupKey),
            ];
      for (const key of new Set(keys)) {
        const list = groups.get(key) ?? [];
        list.push(task);
        groups.set(key, list);
      }
    }
    if (own(group, 'group_key')) {
      const items = groups.get(group.group_key ?? null) ?? [];
      return {
        groups: [
          {
            key: group.group_key ?? null,
            count: items.length,
            ...page(items, group.group_key ?? null),
          },
        ],
      };
    }
    if (boundary) invalidQuery('A grouped cursor requires group_key.');
    const values = queryField(group.field)?.values;
    return {
      groups: [...groups]
        .sort(([a], [b]) => {
          if (a === b) return 0;
          if (a === null) return 1;
          if (b === null) return -1;
          if (group.field === 'due')
            return dueBuckets.indexOf(String(a)) - dueBuckets.indexOf(String(b));
          if (group.field === 'parent')
            return Number(String(a).slice(2)) - Number(String(b).slice(2));
          if (group.field === 'labels')
            return String(a).toLowerCase().localeCompare(String(b).toLowerCase());
          return values
            ? values.indexOf(String(a)) - values.indexOf(String(b))
            : String(a).localeCompare(String(b));
        })
        .map(([key, items]) => ({ key, count: items.length, ...page(items, key) })),
    };
  }
  return {
    ...page(rows),
    ...(body.include_total ? { total: rows.length, total_capped: false } : {}),
  };
}

interface Hunk {
  start: number;
  end: number;
  lines: string[];
}
/** A small line-based diff/merge; LCS is bounded for large Markdown documents. */
function hunks(base: string[], value: string[]): Hunk[] {
  if (base.length * value.length > 1_000_000) {
    let start = 0;
    while (start < base.length && base[start] === value[start]) start += 1;
    let end = base.length;
    let vEnd = value.length;
    while (end > start && vEnd > start && base[end - 1] === value[vEnd - 1]) {
      end -= 1;
      vEnd -= 1;
    }
    return start === end && start === vEnd ? [] : [{ start, end, lines: value.slice(start, vEnd) }];
  }
  const table = Array.from({ length: base.length + 1 }, () => new Uint32Array(value.length + 1));
  for (let a = base.length - 1; a >= 0; a -= 1)
    for (let b = value.length - 1; b >= 0; b -= 1) {
      const row = table[a];
      const next = table[a + 1];
      if (row && next)
        row[b] =
          base[a] === value[b] ? (next[b + 1] ?? 0) + 1 : Math.max(next[b] ?? 0, row[b + 1] ?? 0);
    }
  const result: Hunk[] = [];
  let a = 0;
  let b = 0;
  let pending: Hunk | undefined;
  const flush = () => {
    if (pending) result.push(pending);
    pending = undefined;
  };
  while (a < base.length || b < value.length) {
    if (a < base.length && b < value.length && base[a] === value[b]) {
      flush();
      a += 1;
      b += 1;
    } else {
      pending ??= { start: a, end: a, lines: [] };
      if (
        b < value.length &&
        (a === base.length || (table[a]?.[b + 1] ?? 0) >= (table[a + 1]?.[b] ?? 0))
      ) {
        const line = value[b];
        if (line !== undefined) pending.lines.push(line);
        b += 1;
      } else {
        a += 1;
        pending.end = a;
      }
    }
  }
  flush();
  return result;
}
function mergeDescription(base: string, theirs: string, mine: string): string | undefined {
  if (mine === base || mine === theirs) return theirs;
  if (theirs === base) return mine;
  const lines = base.split('\n');
  const left = hunks(lines, theirs.split('\n'));
  const right = hunks(lines, mine.split('\n'));
  const all = [...left];
  for (const h of right) {
    const identical = left.some(
      (l) =>
        l.start === h.start &&
        l.end === h.end &&
        JSON.stringify(l.lines) === JSON.stringify(h.lines),
    );
    if (identical) continue;
    if (
      left.some(
        (l) =>
          (l.start < h.end && h.start < l.end) ||
          (l.start === l.end && h.start === h.end && l.start === h.start) ||
          (h.start === h.end && h.start > l.start && h.start < l.end) ||
          (l.start === l.end && l.start > h.start && l.start < h.end),
      )
    )
      return undefined;
    all.push(h);
  }
  for (const h of all.sort((a, b) => b.start - a.start))
    lines.splice(h.start, h.end - h.start, ...h.lines);
  return lines.join('\n');
}
function addRelation(task: Task, body: Body): Relation {
  unknowns(body, ['kind', 'target']);
  if (!['blocks', 'duplicate_of', 'relates_to'].includes(String(body.kind))) invalid('/kind');
  const target = mockTasks.items.get(String(body.target));
  if (!target || !canReadMockTask(target) || target.key === task.key) invalid('/target');
  const existing = [...mockTasks.relations.values()].find(
    (r) =>
      r.kind === body.kind &&
      ((r.from === task.key && r.to === target.key) ||
        (r.kind === 'relates_to' && r.to === task.key && r.from === target.key)),
  );
  if (existing) return existing;
  const relation: Relation = {
    id: uuid(),
    from: task.key,
    to: target.key,
    kind: body.kind as Relation['kind'],
    created_at: now(),
    created_by: currentMockSession()?.userId ?? MAYA,
  };
  if (relation.kind === 'duplicate_of') {
    enter(task, 'canceled', 'duplicate');
    const subscriptions = mockTasks.subscriptions.get(target.key) ?? new Set<string>();
    for (const id of mockTasks.subscriptions.get(task.key) ?? []) subscriptions.add(id);
    mockTasks.subscriptions.set(target.key, subscriptions);
  }
  mockTasks.relations.set(relation.id, relation);
  return relation;
}

export const taskHandlers: HttpHandler[] = [
  http.get('/api/v1/tasks/types', ({ request }) =>
    handle(request, false, () => json(mockTasks.types)),
  ),
  http.get('/api/v1/tasks/labels', ({ request }) =>
    handle(request, false, () => json(mockTasks.labels)),
  ),
  http.get('/api/v1/tasks/views', ({ request }) =>
    handle(request, false, () => json(mockBuiltinViews)),
  ),
  http.post<never, CreateTask, Task | ProblemDocument>('/api/v1/tasks', ({ request }) =>
    handle(request, true, (body) => {
      unknowns(body, [
        'title',
        'type',
        'mode',
        'status',
        'cancel_reason',
        'priority',
        'assignee_id',
        'labels',
        'project_id',
        'due_date',
        'parent',
        'description_md',
        'custom',
        'visibility',
        'principals',
        'source',
        'assignee_hint',
        'confidence',
        'ai_provenance',
        'idempotency_key',
      ]);
      if (typeof body.title !== 'string') invalid('/title');
      rejectRemovedProject(body);
      for (const name of ['type', 'labels', 'custom'])
        if (own(body, name) && body[name] === null) invalid(`/${name}`);
      if (
        body.mode != null &&
        !['create', 'suggest'].includes(typeof body.mode === 'string' ? body.mode : '')
      )
        invalid('/mode');
      if (
        body.visibility != null &&
        !['org', 'restricted'].includes(typeof body.visibility === 'string' ? body.visibility : '')
      )
        invalid('/visibility');
      if (
        body.principals !== undefined &&
        (!Array.isArray(body.principals) ||
          body.principals.length > 100 ||
          body.principals.some((id) => typeof id !== 'string'))
      )
        invalid('/principals');
      if (body.idempotency_key) {
        const existing = [...mockTasks.items.values()].find(
          (t) =>
            t.idempotency_key === body.idempotency_key &&
            t.created_by.user_id === currentMockSession()?.userId,
        );
        if (existing) {
          if (!canReadMockTask(existing)) throw new Failure(409, 'conflict');
          return taskResponse(project(existing));
        }
      }
      const suggested = body.mode === 'suggest';
      const status = (body.status ?? (suggested ? 'suggested' : 'todo')) as TaskStatus;
      if ((status === 'suggested') !== suggested) invalid('/status');
      const type = typeof body.type === 'string' ? body.type : 'dev';
      const raw = build(mockTasks.nextNumber, body.title, status, type);
      const userId = currentMockSession()?.userId ?? MAYA;
      raw.created_by = { user_id: userId, via: { type: 'user', user_id: userId } };
      if (raw.suggestion) raw.suggestion.suggested_by = raw.created_by.via;
      raw.visibility = (body.visibility ?? 'org') as Task['visibility'];
      raw.principals = (body.principals ?? []) as string[];
      if (raw.visibility === 'restricted' || role() === 'guest')
        raw.principals = [...new Set([...raw.principals, userId])];
      if (body.source != null) {
        if (!object(body.source) || typeof body.source.ref !== 'string') invalid('/source/ref');
        const source = mockTasks.items.get(body.source.ref);
        const acl = mockTasks.sources.get(body.source.ref) ?? source;
        if (
          !acl ||
          (source
            ? !canReadMockTask(source)
            : acl.visibility === 'restricted' && !acl.principals.includes(userId))
        )
          invalid('/source/ref', 'The source is unavailable.');
        if (acl.visibility === 'restricted') {
          raw.visibility = 'restricted';
          raw.principals = [...acl.principals];
        }
        raw.data_class = acl.data_class ?? null;
        if (
          body.source.excerpt != null &&
          (typeof body.source.excerpt !== 'string' || Array.from(body.source.excerpt).length > 500)
        )
          invalid('/source/excerpt');
        raw.source = {
          ref: body.source.ref,
          anchor: (body.source.anchor as string | null) ?? null,
          meta: body.source.meta ?? null,
          excerpt:
            acl.visibility === 'restricted'
              ? null
              : ((body.source.excerpt as string | null) ?? null),
        };
      }
      const patchBody = Object.fromEntries(
        Object.entries(body).filter(
          ([key, value]) =>
            PATCH_KEYS.includes(key) &&
            !['status', 'cancel_reason'].includes(key) &&
            value !== null,
        ),
      );
      let task = patched(
        {
          ...raw,
          status: suggested ? 'suggested' : 'todo',
          cancel_reason: null,
          canceled_at: null,
        },
        patchBody,
      );
      enter(task, status, (body.cancel_reason as CancelReason | null) ?? null, 'create');
      if (body.description_md != null && typeof body.description_md !== 'string')
        invalid('/description_md');
      // Absent or null uses the type template; an explicit empty string stays blank.
      task.description_md =
        body.description_md ?? mockTasks.types.find((t) => t.key === task.type)?.template_md ?? '';
      if (bytes(task.description_md) > 100 * 1024) invalid('/description_md');
      task.rank = topRank(task.status);
      task.ai_provenance = body.ai_provenance ?? null;
      task.idempotency_key = (body.idempotency_key as string | null) ?? null;
      task.origin_channel = request.headers.get('Harness-Client')?.startsWith('web/')
        ? 'ui'
        : 'api';
      if (task.suggestion) {
        task.suggestion.assignee_hint = (body.assignee_hint as string | null) ?? null;
        task.suggestion.confidence = (body.confidence as number | null) ?? null;
      }
      mockTasks.nextNumber += 1;
      mockTasks.descriptions.set(task.key, new Map([[1, task.description_md]]));
      task = save(
        task,
        suggested ? 'tasks.task.suggested' : 'tasks.task.created',
        undefined,
        request,
      );
      return taskResponse(task, 201);
    }),
  ),
  http.get('/api/v1/tasks\\:favourites', ({ request }) =>
    handle(request, false, () => json({ keys: mockTasks.favourites })),
  ),
  ...(['favourite', 'unfavourite'] as const).map((command) =>
    http.post<{ key: string }>(`/api/v1/tasks/:key\\:${command}`, ({ params, request }) =>
      handle(request, true, () => {
        const key = get(params.key).key;
        const others = mockTasks.favourites.filter((item) => item !== key);
        mockTasks.favourites = command === 'favourite' ? [key, ...others] : others;
        return new HttpResponse(null, { status: 204 });
      }),
    ),
  ),
  http.post<never, TaskQueryRequest>('/api/v1/tasks\\:query', ({ request }) =>
    handle(request, false, (body) => json(query(body))),
  ),
  http.get('/api/v1/tasks', ({ request }) =>
    handle(request, false, () => {
      const params = new URL(request.url).searchParams;
      const parsed = parse(params.get('q') ?? '');
      return json(
        query({
          ...parsed,
          ...(params.has('completed_window')
            ? {
                completed_window: params.get('completed_window') as NonNullable<
                  TaskQueryRequest['completed_window']
                >,
              }
            : {}),
          include_suggested: params.get('include_suggested') === 'true',
          ...(params.get('limit') ? { limit: Number(params.get('limit')) } : {}),
        }),
      );
    }),
  ),
  http.get<{ key: string }>('/api/v1/tasks/:key', ({ params, request }) =>
    handle(request, false, () => taskResponse(project(get(params.key)))),
  ),
  http.patch<{ key: string }, TaskPatch, Task | ProblemDocument>(
    '/api/v1/tasks/:key',
    ({ params, request }) =>
      handle(request, true, (body) => {
        const task = get(params.key);
        precondition(task, request, body);
        return taskResponse(
          save(patched(task, body), 'tasks.task.updated', Object.keys(body), request),
        );
      }),
  ),
  http.delete<{ key: string }>('/api/v1/tasks/:key', ({ params, request }) =>
    handle(request, true, () => {
      const task = structuredClone(get(params.key));
      if (role() !== 'admin' && task.created_by.user_id !== currentMockSession()?.userId)
        throw new Failure(403, 'forbidden');
      precondition(task, request);
      task.deleted_at = now();
      save(task, 'tasks.task.deleted', undefined, request);
      return new HttpResponse(null, { status: 204 });
    }),
  ),
  http.post<{ key: string }>('/api/v1/tasks/:key\\:move', ({ params, request }) =>
    handle(request, true, (body) => {
      unknowns(body, ['status', 'after', 'before']);
      let task = structuredClone(get(params.key));
      precondition(task, request);
      const status = (body.status ?? task.status) as TaskStatus;
      enter(task, status, status === 'canceled' ? (task.cancel_reason ?? null) : null);
      const rows = [...mockTasks.items.values()]
        .filter((t) => t.status === status && !t.archived_at && !t.deleted_at && t.key !== task.key)
        .sort((a, b) => (a.rank < b.rank ? -1 : 1));
      for (const name of ['after', 'before'])
        if (body[name] != null) {
          const anchor =
            typeof body[name] === 'string' ? mockTasks.items.get(body[name]) : undefined;
          if (
            !anchor ||
            !canReadMockTask(anchor) ||
            anchor.status !== status ||
            anchor.archived_at ||
            anchor.key === task.key
          )
            invalid(`/${name}`, 'Anchors must be live tasks in the target status.');
        }
      const after = body.after == null ? -1 : rows.findIndex((t) => t.key === body.after);
      const before = body.before == null ? -1 : rows.findIndex((t) => t.key === body.before);
      const at = after >= 0 ? after + 1 : before >= 0 ? before : 0;
      task.rank = generateKeyBetween(rows[at - 1]?.rank ?? null, rows[at]?.rank ?? null);
      task = save(task, 'tasks.task.updated', ['status', 'rank'], request);
      return taskResponse(task);
    }),
  ),
  http.post<{ key: string }>('/api/v1/tasks/:key\\:editDescription', ({ params, request }) =>
    handle(request, true, (body) => {
      unknowns(body, ['base_rev', 'markdown']);
      const task = structuredClone(get(params.key));
      precondition(task, request);
      if (!Number.isInteger(body.base_rev)) invalid('/base_rev');
      if (typeof body.markdown !== 'string' || bytes(body.markdown) > 100 * 1024)
        invalid('/markdown');
      const base = mockTasks.descriptions.get(task.key)?.get(Number(body.base_rev));
      const merged =
        body.base_rev === task.description_rev
          ? body.markdown
          : base === undefined
            ? undefined
            : mergeDescription(base, task.description_md, body.markdown);
      if (merged === undefined)
        throw new Failure(412, 'version_conflict', {
          current: project(task),
          current_version: task.version,
          theirs: task.description_md,
          mine: body.markdown,
          ...(base === undefined
            ? {}
            : {
                merged_with_markers: `<<<<<<< theirs\n${task.description_md}\n=======\n${body.markdown}\n>>>>>>> mine\n`,
              }),
        });
      task.description_md = merged;
      task.description_rev += 1;
      const history = mockTasks.descriptions.get(task.key) ?? new Map<number, string>();
      history.set(task.description_rev, merged);
      mockTasks.descriptions.set(task.key, history);
      return taskResponse(save(task, 'tasks.task.updated', ['description_rev'], request));
    }),
  ),
  ...(
    [
      'accept',
      'dismiss',
      'archive',
      'unarchive',
      'restore',
      'setVisibility',
      'subscribe',
      'unsubscribe',
    ] as const
  ).map((command) =>
    http.post<{ key: string }>(`/api/v1/tasks/:key\\:${command}`, ({ params, request }) =>
      handle(request, true, (body) => {
        let task = structuredClone(get(params.key, command === 'restore'));
        precondition(task, request);
        let event = `tasks.task.${command}`;
        if (command === 'accept') {
          unknowns(body, ['status', 'assignee_id', 'parent']);
          enter(task, (body.status ?? 'todo') as TaskStatus, null, 'accept');
          task = patched(
            task,
            Object.fromEntries(Object.entries(body).filter(([key]) => key !== 'status')),
          );
          task.rank = topRank(task.status, task.key);
          event = 'tasks.task.suggestion_accepted';
        } else if (command === 'dismiss') {
          unknowns(body, ['reason', 'merged_into']);
          if (body.merged_into != null && body.reason !== 'duplicate') invalid('/merged_into');
          enter(task, 'canceled', body.reason as CancelReason, 'dismiss');
          if (body.merged_into != null)
            addRelation(task, { kind: 'duplicate_of', target: body.merged_into });
          task.archived_at = now();
          event = 'tasks.task.suggestion_dismissed';
        } else if (command === 'restore') {
          const time =
            task.deleted_at ??
            (task.suggestion && task.status === 'canceled' ? task.canceled_at : null);
          if (!time || Date.parse(time) < Date.now() - 30 * 86_400_000)
            invalid('/status', 'The 30 day restore window has expired.');
          if (task.deleted_at) {
            if (role() !== 'admin' && task.created_by.user_id !== currentMockSession()?.userId)
              throw new Failure(403, 'forbidden');
            task.deleted_at = null;
          } else {
            if (
              !task.suggestion ||
              !task.cancel_reason ||
              !cancelReasons(true).includes(task.cancel_reason)
            )
              invalid('/status');
            enter(task, 'suggested', null, 'restore');
            task.archived_at = null;
          }
          task.rank = topRank(task.status, task.key);
          event = 'tasks.task.restored';
        } else if (command === 'archive' || command === 'unarchive') {
          task.archived_at = command === 'archive' ? (task.archived_at ?? now()) : null;
          if (command === 'unarchive') task.rank = topRank(task.status, task.key);
          event = command === 'archive' ? 'tasks.task.archived' : 'tasks.task.unarchived';
        } else if (command === 'setVisibility') {
          unknowns(body, ['visibility', 'principals']);
          if (role() === 'guest') throw new Failure(403, 'forbidden');
          if (
            !['org', 'restricted'].includes(
              typeof body.visibility === 'string' ? body.visibility : '',
            )
          )
            invalid('/visibility');
          if (
            !Array.isArray(body.principals) ||
            body.principals.length > 100 ||
            body.principals.some((p) => typeof p !== 'string')
          )
            invalid('/principals');
          const principals = [
            ...new Set([
              ...(body.principals as string[]),
              ...(body.visibility === 'restricted' ? [currentMockSession()?.userId ?? MAYA] : []),
            ]),
          ];
          const source = task.source
            ? (mockTasks.sources.get(task.source.ref) ?? mockTasks.items.get(task.source.ref))
            : undefined;
          if (
            task.source?.excerpt &&
            source?.visibility === 'restricted' &&
            (body.visibility === 'org' || principals.some((id) => !source.principals.includes(id)))
          )
            throw new Failure(409, 'conflict', {
              detail: 'Clear the excerpt before widening access beyond its source.',
            });
          task.visibility = body.visibility as Task['visibility'];
          task.principals = principals;
          if (task.visibility === 'restricted') {
            if (task.assignee_id && !principals.includes(task.assignee_id)) task.assignee_id = null;
            if (task.suggestion) {
              if (
                task.suggestion.assignee_hint &&
                !principals.includes(task.suggestion.assignee_hint)
              )
                task.suggestion.assignee_hint = null;
              if (task.suggestion.owner_hint && !principals.includes(task.suggestion.owner_hint))
                task.suggestion.owner_hint = null;
            }
            mockTasks.subscriptions.set(
              task.key,
              new Set(
                [...(mockTasks.subscriptions.get(task.key) ?? [])].filter((id) =>
                  principals.includes(id),
                ),
              ),
            );
          }
          event = 'tasks.task.visibility_changed';
        } else {
          const subscribers = mockTasks.subscriptions.get(task.key) ?? new Set<string>();
          const id = currentMockSession()?.userId ?? MAYA;
          if (command === 'subscribe') subscribers.add(id);
          else subscribers.delete(id);
          mockTasks.subscriptions.set(task.key, subscribers);
          commitChange([`entity:${task.key}`, 'collection:tasks'], {
            ref: task.key,
            event_type: 'tasks.task.updated',
            op: 'updated',
            version: task.version,
          });
          return new HttpResponse(null, { status: 204 });
        }
        return taskResponse(save(task, event, undefined, request));
      }),
    ),
  ),
  http.get<{ key: string }>('/api/v1/tasks/:key/relations', ({ params, request }) =>
    handle(request, false, () => {
      get(params.key);
      return json(
        [...mockTasks.relations.values()].filter(
          (r) =>
            (r.from === params.key || r.to === params.key) &&
            readMockTask(r.from) &&
            readMockTask(r.to),
        ),
      );
    }),
  ),
  http.post<{ key: string }>('/api/v1/tasks/:key/relations', ({ params, request }) =>
    handle(request, true, (body) => {
      const task = structuredClone(get(params.key));
      precondition(task, request);
      const relation = addRelation(task, body);
      save(task, 'tasks.relation.added', undefined, request);
      return json(relation, 201);
    }),
  ),
  http.delete<{ key: string; id: string }>(
    '/api/v1/tasks/:key/relations/:id',
    ({ params, request }) =>
      handle(request, true, () => {
        const current = get(params.key);
        precondition(current, request);
        const relation = mockTasks.relations.get(params.id);
        if (
          !relation ||
          relation.from !== params.key ||
          !readMockTask(relation.from) ||
          !readMockTask(relation.to)
        )
          throw new Failure(404, 'not_found');
        mockTasks.relations.delete(params.id);
        save(structuredClone(get(relation.from)), 'tasks.relation.removed', undefined, request);
        return new HttpResponse(null, { status: 204 });
      }),
  ),
  http.get<{ key: string }>('/api/v1/tasks/:key/code-links', ({ params, request }) =>
    handle(request, false, () => {
      get(params.key);
      return json(mockTasks.codeLinks.get(params.key) ?? []);
    }),
  ),
  http.post<{ key: string }>('/api/v1/tasks/:key/code-links', ({ params, request }) =>
    handle(request, true, (body) => {
      const task = get(params.key);
      precondition(task, request);
      const created = linkPullRequest(task, body);
      emitCodeLinkChange(task.key);
      return json(created, 201);
    }),
  ),
  http.delete<{ key: string; id: string }>(
    '/api/v1/tasks/:key/code-links/:id',
    ({ params, request }) =>
      handle(request, true, () => {
        const task = get(params.key);
        precondition(task, request);
        const rows = mockTasks.codeLinks.get(task.key) ?? [];
        if (!rows.some((row) => row.id === params.id)) throw new Failure(404, 'not_found');
        mockTasks.codeLinks.set(
          task.key,
          rows.filter((row) => row.id !== params.id),
        );
        emitCodeLinkChange(task.key);
        return new HttpResponse(null, { status: 204 });
      }),
  ),
  http.post<never, BatchUpdate>('/api/v1/tasks\\:batchUpdate', ({ request }) =>
    handle(request, true, (body) => {
      unknowns(body, ['items', 'atomic']);
      if (!Array.isArray(body.items) || body.items.length < 1 || body.items.length > 200)
        invalid('/items');
      const items = body.items as BatchUpdate['items'];
      const beforeLabels = structuredClone(mockTasks.labels);
      const proposed: (Task | undefined)[] = [];
      const results: BatchUpdateResult[] = items.map((item) => {
        try {
          const task = get(item.key);
          if (item.if_match != null && task.version !== item.if_match)
            throw new Failure(412, 'version_conflict');
          proposed.push(patched(task, item.patch));
          return { key: item.key, status: 200 };
        } catch (error) {
          if (!(error instanceof Failure)) throw error;
          proposed.push(undefined);
          return {
            key: item.key,
            status: error.status,
            problem: {
              type: `https://wrapt.example/problems/${error.code}`,
              title: error.code,
              status: error.status,
              code: error.code,
              ...error.extra,
            },
          };
        }
      });
      if (body.atomic !== false && results.some((r) => r.status !== 200)) {
        mockTasks.labels = beforeLabels;
        return json(
          results.map((r) =>
            r.status === 200
              ? {
                  key: r.key,
                  status: 409,
                  problem: {
                    type: 'https://wrapt.example/problems/conflict',
                    title: 'Rolled back',
                    code: 'conflict',
                    status: 409,
                  },
                }
              : r,
          ),
        );
      }
      return json(
        results.map((r, i) => {
          const task = proposed[i];
          if (task && task.status !== mockTasks.items.get(task.key)?.status)
            task.rank = topRank(task.status, task.key);
          return task
            ? { ...r, version: save(task, 'tasks.task.updated', undefined, request).version }
            : r;
        }),
      );
    }),
  ),
  http.post('/api/v1/tasks/labels', ({ request }) =>
    handle(request, true, (body) => {
      if (role() === 'guest') throw new Failure(403, 'forbidden');
      unknowns(body, ['name', 'color']);
      if (
        typeof body.name !== 'string' ||
        !body.name.trim() ||
        Array.from(body.name.trim()).length > 64
      )
        invalid('/name');
      if (
        mockTasks.labels.some(
          (l) => l.name.toLowerCase() === String(body.name).trim().toLowerCase(),
        )
      )
        throw new Failure(409, 'conflict');
      const label: Label = {
        id: uuid(),
        name: body.name.trim(),
        color: typeof body.color === 'string' ? body.color : 'var(--s1)',
        created_at: now(),
        created_by: currentMockSession()?.userId ?? MAYA,
        archived_at: null,
      };
      mockTasks.labels.push(label);
      commitChange(['collection:tasks'], {
        ref: 'tasks',
        event_type: 'tasks.label.created',
        op: 'updated',
      });
      return json(label, 201);
    }),
  ),
];
