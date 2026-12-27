/**
 * The Meetings module's in-memory server for `dev:mock` and component tests (CC2b G8.3): every
 * `/api/v1/meetings*` path of the server document, with the rules of CC2a as built: the lists with
 * their filters and cursors, `If-Match` on every write (412 on a stale version), the owner and
 * viewer capabilities, private meetings visible to their participants only, skip and unskip,
 * accept-all through Tasks' mock, transcript windows with a speaker filter and an alternative
 * capture, and the `meetings.*` realtime frames. Fictional data (`meetings-fixtures.ts`).
 *
 * Test toggles live on `mockMeetings`; `resetMockMeetings()` restores the fixtures and clears them.
 */
import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import type {
  AcceptAllResult,
  ActionItemRow,
  MeetingDetail,
  MeetingShares,
  MeetingSummary,
  MediaManifest,
  MediaTimeline,
  PersonSummary,
  RecorderStatus,
  RunStarted,
  Segment,
  SeriesDetail,
  SeriesSummary,
  Transcript,
} from './meetings-types';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import { findMockUser } from './fixtures';
import { isMockIsolationOn, mockProjectForShare } from './projects';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  expectedVersion,
  idempotencyStore,
  listParams,
  object,
  problem,
  roleOf,
  versionConflict,
  type Authed,
} from './http';
import {
  FIXTURES,
  itemId,
  MAYA_ID,
  capturesOf,
  chaptersOf,
  decisionsOf,
  itemsOf,
  LINKED_TASKS,
  meetingId,
  notYetTask,
  participantsOf,
  personSummary,
  startOf,
  topicsOf,
  type CaptureRecord,
  type MeetingFx,
} from './meetings-fixtures';
import { commitChange } from './realtime';
import { mockState } from './state';
import { createMockTask, ensureMockTask, mockTasks } from './tasks';

export interface MeetingRecord {
  fx: MeetingFx;
  key: string;
  ownerId: string | null;
  /** The meeting as the API shows it, without the viewer's capabilities. */
  detail: Omit<MeetingDetail, 'capabilities'>;
  captures: CaptureRecord[];
  /** What a skip took away, for the unskip (the mock re-imports it). */
  backup?: { detail: Omit<MeetingDetail, 'capabilities'>; captures: CaptureRecord[] };
  /** Who skipped it. */
  skippedBy?: string;
}

export interface WriteLog {
  method: string;
  path: string;
  idempotencyKey: string | null;
  ifMatch: string | null;
  body: unknown;
}

interface MockMeetings {
  records: Map<string, MeetingRecord>;
  writes: WriteLog[];
  /** The next writes fail with this status. */
  failWrites: { status: number; times: number } | undefined;
  delayMs: number;
  /** Test knob: the most lines one transcript window holds (the request's `limit` can only lower it). */
  transcriptWindow: number | undefined;
  recorder: RecorderStatus;
  now: () => number;
}

export const mockMeetings: MockMeetings = {
  records: new Map(),
  writes: [],
  failWrites: undefined,
  delayMs: 0,
  transcriptWindow: undefined,
  recorder: {
    enabled: true,
    connections: [
      { provider: 'granola', status: 'connected' },
      { provider: 'google', status: 'connected' },
    ],
    imported_30d: 0,
    skipped_30d: 0,
    failed_30d: 0,
    rules: {
      import_hosted_by_others: true,
      opt_out_action: 'private',
      opt_out_markers: ['[no-record]'],
    },
  },
  now: () => Date.now(),
};

type SeriesRow = SeriesSummary & { match: string };
let mockSeries = new Map<string, SeriesRow>();
const store = idempotencyStore();
const noStore = { 'Cache-Control': 'no-store' };
const notFound = () => problem(404, 'not_found', 'Not found');
const forbidden = (detail?: string) =>
  problem(403, 'forbidden', 'This request was refused', detail ? { detail } : {});
const conflict = (detail: string) =>
  problem(409, 'conflict', 'This cannot be done now', { detail });
const invalid = (pointer: string, message: string, code = 'invalid') =>
  problem(422, 'validation_failed', 'Invalid request', {
    errors: [{ pointer, code, message }],
  });

const ownerOf = (fx: MeetingFx): string | null => fx.owner.userId ?? null;

function pipelineOf(fx: MeetingFx): MeetingDetail['pipeline'] {
  const done = fx.insights === 'done';
  const failed = fx.insights === 'failed';
  const running = fx.insights === 'running' || fx.insights === 'queued';
  const stage = (name: string, state: MeetingDetail['pipeline'][number]['state']) => ({
    stage: name,
    state,
  });
  if (fx.status === 'scheduled') return [];
  if (fx.decision === 'skip') return [stage('import', 'skipped')];
  return [
    stage('import', 'done'),
    stage('insights', done ? 'done' : failed ? 'failed' : running ? 'running' : 'skipped'),
    stage('topics', done ? 'done' : 'pending'),
    stage('links', done ? 'done' : 'pending'),
    stage('tasks', done ? 'done' : 'pending'),
    stage('search', 'done'),
  ];
}

/** The meetings with a stored recording: the mockup's `video: true` meeting that Calls shows. */
const RECORDED = new Set([40]);

const NORTHWIND = {
  ref: 'C-8',
  name: 'Northwind',
  primary: true,
  relationship: 'customer',
} as const;
const KESTREL = { ref: 'C-1', name: 'Kestrel Robotics', primary: true, relationship: 'prospect' };

/**
 * What CC3 adds to some meetings (CRM companies, a suggestion, a series with follow-ups, a draft,
 * a note removed in Granola). The detail's `companies` are objects (the list's are names).
 */
function crmExtras(fx: MeetingFx, now: number): Partial<Omit<MeetingDetail, 'capabilities'>> {
  switch (fx.no) {
    case 40:
      return {
        category: 'customer',
        companies: [NORTHWIND] as never,
      };
    case 43:
      return { category: 'prospect', companies: [KESTREL] as never };
    case 46:
      return { crm_suggestions: [{ domain: 'larkspur.example', derived_name: 'Larkspur' }] };
    case 48:
      return {
        series: { id: meetingId(900), title: 'Weekly planning' },
        follow_ups: [
          {
            action_item_id: itemId(41, 0),
            meeting: 'M-41',
            text: 'Share the pricing test proposal with finance',
            owner: personSummary(fx.owner),
            task_ref: 'T-21',
            task_status: 'open',
            ai_status: 'still_open',
          },
          {
            action_item_id: itemId(41, 1),
            meeting: 'M-41',
            text: 'Book the second webinar date',
            owner: personSummary(fx.owner),
            task_ref: null,
            task_status: null,
            ai_status: 'done',
          },
        ],
      };
    case 47:
      return {
        source_removed: { at: new Date(now - 2 * 86_400_000).toISOString() },
        drafts: [
          {
            id: meetingId(4700),
            title: 'Follow-up to the support team',
            body_md: 'Thanks for the triage today.\n\n- Keep the queue under 20 open tickets.',
            created_at: new Date(now - 86_400_000).toISOString(),
            created_by: personSummary(fx.owner),
            proposal_id: meetingId(4701),
          },
        ],
      };
    default:
      return {};
  }
}

/** A record from a fixture, with the times relative to `now`. */
const DEFAULT_CHIP = {
  id: '019a0000-0000-7000-8000-000000000001',
  slug: 'default',
  name: 'Default',
};
const FERNHILL_CHIP = {
  id: '019a0000-0000-7000-8000-000000000003',
  slug: 'fernhill',
  name: 'Fernhill',
};

/**
 * The `project` of a list read (the current project's slug, sent while projects are on): the
 * meetings that live there, or are shared with it. A meeting without a project lives in Default.
 */
function inProject(record: MeetingRecord, slug: string | null): boolean {
  if (slug === null || !isMockIsolationOn()) return true;
  const home = record.detail.project?.slug ?? DEFAULT_CHIP.slug;
  return home === slug || (record.detail.shared_projects ?? []).some((p) => p.slug === slug);
}

function recordOf(fx: MeetingFx, now: number): MeetingRecord {
  const start = startOf(fx, now);
  const end = start + fx.minutes * 60_000;
  const upcoming = fx.status === 'scheduled';
  const captures = capturesOf(fx, now);
  const people = participantsOf(fx);
  const skipped = fx.decision === 'skip';
  const withContent = !upcoming && !skipped && fx.lines.length > 0;
  const key = `M-${String(fx.no)}`;
  const private_ = fx.decision === 'import_private';
  const detail: Omit<MeetingDetail, 'capabilities'> = {
    id: meetingId(fx.no),
    key,
    version: 1,
    title: fx.title,
    kind: fx.kind,
    category: fx.category,
    category_manual: false,
    platform: fx.platform,
    private: private_,
    import: {
      decision: fx.decision,
      status: fx.status,
      ...(fx.reason ? { reason: fx.reason } : {}),
    },
    insights_state: fx.insights,
    scheduled_start: new Date(start).toISOString(),
    scheduled_end: new Date(end).toISOString(),
    started_at: upcoming ? null : new Date(start).toISOString(),
    ended_at: upcoming ? null : new Date(end).toISOString(),
    duration_seconds: upcoming ? null : fx.minutes * 60,
    has_recording: RECORDED.has(fx.no) && fx.status === 'imported',
    participants: {
      external: fx.people.some((p) => !p.internal),
      total: fx.people.length,
      people: [...fx.people]
        .sort((a, b) => Number(b.internal) - Number(a.internal))
        .slice(0, 4)
        .map(personSummary),
    },
    action_items: withContent ? itemsOf(fx) : [],
    captures: skipped ? [] : captures.map((c) => c.view),
    chapters: withContent ? chaptersOf(fx) : [],
    decisions: withContent ? decisionsOf(fx) : [],
    discussed_in: fx.discussed ?? [],
    hosted_by_us: true,
    last_run:
      fx.insights === 'failed'
        ? {
            generation: 1,
            prompt_version: 'insights-1',
            status: 'failed',
            error_code: 'model_unavailable',
            finished_at: new Date(end + 600_000).toISOString(),
            model: null,
          }
        : fx.insights === 'done'
          ? {
              generation: 1,
              prompt_version: 'insights-1',
              status: 'succeeded',
              model: 'mock-model',
              finished_at: new Date(end + 600_000).toISOString(),
            }
          : null,
    owner: personSummary(fx.owner),
    people,
    pipeline: pipelineOf(fx),
    summary: withContent
      ? {
          source: 'granola',
          markdown: fx.summary ?? '',
          web_url: `https://notes.example/granola/not_mock_${String(fx.no)}`,
          edited_at: null,
          edited_by: null,
        }
      : null,
    timezone: 'UTC',
    topics: withContent ? topicsOf(fx) : [],
    ...crmExtras(fx, now),
  };
  // One meeting lives in Default and is shared with Fernhill (PJ4S); shown while projects are on.
  if (fx.no === 41) {
    detail.project = DEFAULT_CHIP;
    detail.shared_projects = [FERNHILL_CHIP];
  }
  // The restricted 1:1 lives in Default too, so its rail shows the lock note (visual spec).
  if (fx.no === 42) detail.project = DEFAULT_CHIP;
  return { fx, key, ownerId: ownerOf(fx), detail, captures: skipped ? [] : captures };
}

export function resetMockMeetings(now: number = Date.now()): void {
  mockMeetings.records = new Map(
    FIXTURES.map((fx) => {
      const record = recordOf(fx, now);
      return [record.key, record];
    }),
  );
  mockMeetings.writes = [];
  mockMeetings.failWrites = undefined;
  mockMeetings.delayMs = 0;
  mockMeetings.transcriptWindow = undefined;
  mockMeetings.now = () => Date.now();
  mockSeries = seriesFixtures();
  store.clear();
  for (const [number, title, status, type] of LINKED_TASKS)
    ensureMockTask(number, title, status, type);
  refreshRecorder();
}
resetMockMeetings();

/**
 * Home's HL4 day (`wrapt.mock.homeDay`, plan E9): two `suggested` action items of Maya on today's
 * M-48 "Weekly planning", so her Home offers to turn them into tasks. Off by default, so the
 * other captures and tests keep the same fixtures; `resetMockMeetings` drops them. Idempotent.
 */
export function seedMockHomeDayMeetings(): void {
  const record = mockMeetings.records.get('M-48');
  if (!record) return;
  const maya = personSummary({
    name: 'Maya Lind',
    email: 'maya@wrapt.example',
    internal: true,
    userId: MAYA_ID,
  });
  const items: [string, string | null, string | null, number][] = [
    ['Send the webinar run of show to the speakers', '2026-10-28', 'next Wednesday', 110],
    ['Book the review of the Northwind dashboard draft', null, null, 150],
  ];
  items.forEach(([text, due, phrase, at], i) => {
    const id = itemId(48, 100 + i);
    if (record.detail.action_items.some((item) => item.id === id)) return;
    record.detail.action_items.push({
      id,
      text,
      owner: maya,
      owner_side: 'internal',
      due_date: due,
      due_phrase: phrase,
      state: 'suggested',
      task_ref: null,
      edited_fields: [],
      evidence: [{ start_ms: at * 1000, end_ms: at * 1000 + 20_000 }],
      evidence_ms: at * 1000,
    });
  });
}

/** The rules as the admin settings hold them (the recorder reads the same three keys). */
function rulesFromSettings(fallback: RecorderStatus['rules']): RecorderStatus['rules'] {
  const value = (key: string): unknown =>
    mockState.system.settings.find((s) => s.key === `meetings.rules.${key}`)?.effective;
  const hosted = value('import_hosted_by_others');
  const markers = value('opt_out_markers');
  const action = value('opt_out_action');
  return {
    import_hosted_by_others:
      typeof hosted === 'boolean' ? hosted : fallback.import_hosted_by_others,
    opt_out_markers: Array.isArray(markers) ? markers.map(String) : fallback.opt_out_markers,
    opt_out_action: typeof action === 'string' ? action : fallback.opt_out_action,
  };
}

function refreshRecorder(): void {
  const records = [...mockMeetings.records.values()];
  mockMeetings.recorder = {
    ...mockMeetings.recorder,
    imported_30d: records.filter(
      (r) => r.detail.import.status === 'imported' && r.detail.import.decision !== 'skip',
    ).length,
    skipped_30d: records.filter((r) => r.detail.import.decision === 'skip').length,
    failed_30d: records.filter((r) => r.detail.insights_state === 'failed').length,
  };
}

// ---------------------------------------------------------------------------------------------
// Visibility and capabilities
// ---------------------------------------------------------------------------------------------

const participates = (record: MeetingRecord, userId: string): boolean =>
  record.detail.people.some((p) => p.user_id === userId);

/** A guest sees no meeting; a private one is only for the people who took part. */
function canSee(auth: Authed, record: MeetingRecord): boolean {
  if (roleOf(auth) === 'guest') return false;
  if (!record.detail.private) return true;
  return participates(record, auth.session.userId);
}

function capabilitiesOf(auth: Authed, record: MeetingRecord): MeetingDetail['capabilities'] {
  const owner = record.ownerId === auth.session.userId;
  const admin = roleOf(auth) === 'admin';
  const internal = participates(record, auth.session.userId);
  return {
    owner,
    edit: owner || admin,
    regenerate: owner || admin,
    skip: owner || internal,
    can_decide_crm: owner || admin,
  };
}

/**
 * What the backend's task consumer does: a suggestion Tasks has accepted is an accepted item, one
 * it has dismissed (canceled) is a dismissed item. The mock applies it when the item is read.
 */
function settleItems(record: MeetingRecord): void {
  for (const item of record.detail.action_items) {
    if (item.state !== 'suggested' || !item.task_ref) continue;
    const task = mockTasks.items.get(item.task_ref);
    if (!task || task.status === 'suggested') continue;
    item.state = task.status === 'canceled' ? 'dismissed' : 'accepted';
  }
}

const detailFor = (auth: Authed, record: MeetingRecord): MeetingDetail => {
  settleItems(record);
  const { project, shared_projects: shared, ...rest } = structuredClone(record.detail);
  return {
    ...rest,
    // The project of a record and its shares are shown only while projects are on (ADR-0112).
    ...(isMockIsolationOn() && project ? { project } : {}),
    ...(isMockIsolationOn() && shared?.length ? { shared_projects: shared } : {}),
    capabilities: capabilitiesOf(auth, record),
  };
};

function summaryOf(record: MeetingRecord): MeetingSummary {
  const d = record.detail;
  return {
    id: d.id,
    key: d.key,
    version: d.version,
    title: d.title,
    kind: d.kind,
    category: d.category,
    platform: d.platform,
    private: d.private,
    import: d.import,
    insights_state: d.insights_state,
    scheduled_start: d.scheduled_start ?? null,
    scheduled_end: d.scheduled_end ?? null,
    started_at: d.started_at ?? null,
    ended_at: d.ended_at ?? null,
    duration_seconds: d.duration_seconds ?? null,
    has_recording: d.has_recording === true,
    participants: d.participants,
    ...(d.series ? { series: d.series } : {}),
    companies: companyNames(d),
  };
}

/** The company names of the list rows; the detail carries the full objects. */
function companyNames(d: Omit<MeetingDetail, 'capabilities'>): string[] {
  return ((d.companies ?? []) as unknown as { name: string }[]).map((c) => c.name);
}

const timeOf = (record: MeetingRecord): number =>
  Date.parse(record.detail.started_at ?? record.detail.scheduled_start ?? '') || 0;

function visibleRecord(auth: Authed, param: string): MeetingRecord | Response {
  const record = mockMeetings.records.get(decodeURIComponent(param).toUpperCase());
  return record && canSee(auth, record) ? record : notFound();
}

// ---------------------------------------------------------------------------------------------
// Realtime and writes
// ---------------------------------------------------------------------------------------------

function changed(record: MeetingRecord, event: string, request?: Request): void {
  const clientKey = request?.headers.get('Idempotency-Key') ?? null;
  commitChange([`entity:${record.key}`, 'collection:meetings', 'collection:action_items'], {
    ref: record.key,
    event_type: `meetings.meeting.${event}`,
    op: 'updated',
    version: record.detail.version,
    ...(clientKey === null ? {} : { client_key: clientKey }),
  });
}

function bump(record: MeetingRecord, event: string, request?: Request): void {
  record.detail.version += 1;
  refreshRecorder();
  changed(record, event, request);
}

async function readBody(request: Request): Promise<unknown> {
  const text = await request.text();
  if (text === '') return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return Symbol.for('invalid-json');
  }
}

interface WriteContext {
  auth: Authed;
  body: Record<string, unknown>;
  request: Request;
}

async function write(
  request: Request,
  options: { body: 'required' | 'optional' | 'none' },
  run: (context: WriteContext) => Response | Promise<Response>,
): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const raw = await readBody(request);
  mockMeetings.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    body: typeof raw === 'symbol' ? undefined : raw,
  });
  if (mockMeetings.delayMs > 0) await delay(mockMeetings.delayMs);
  const f = mockMeetings.failWrites;
  if (f && f.times > 0) {
    f.times -= 1;
    return problem(f.status, f.status >= 500 ? 'internal' : 'validation_failed', 'Failure');
  }
  if (typeof raw === 'symbol' || (raw !== undefined && !object(raw)))
    return problem(400, 'malformed_request', 'The body must be a JSON object');
  if (options.body === 'required' && raw === undefined)
    return problem(400, 'malformed_request', 'The body is required');
  const body = raw ?? {};
  const userId = auth.session.userId;
  const release = await store.lock(request, userId);
  try {
    const replay = store.replay(request, userId, body);
    if (replay) return replay;
    const response = await run({ auth, body, request });
    return response.ok ? store.remember(request, userId, body, response) : response;
  } finally {
    release();
  }
}

/** The meeting for a write: visible, with a matching `If-Match` (412 with the current one). */
function target(ctx: WriteContext, param: string): MeetingRecord | Response {
  const record = visibleRecord(ctx.auth, param);
  if (record instanceof Response) return record;
  const expected = expectedVersion(ctx.request);
  if (expected instanceof Response) return expected;
  if (expected !== undefined && expected !== record.detail.version)
    return versionConflict(detailFor(ctx.auth, record));
  return record;
}

/** `:share` and `:unshare` (PJ4S): the projects the meeting is shared with afterwards. */
function shareChange(ctx: WriteContext, param: string, on: boolean): Response {
  const record = visibleRecord(ctx.auth, param);
  if (record instanceof Response) return record;
  if (!capabilitiesOf(ctx.auth, record).edit)
    return forbidden('Only the meeting owner or an admin can share a meeting.');
  const asked = ctx.body['project'];
  if (typeof asked !== 'string' || asked === '')
    return invalid('/project', 'Name the project by its slug or id.', 'required');
  const found = mockProjectForShare(asked, ctx.auth.session.userId);
  if (!found || !found.member || !found.active) return notFound();
  const d = record.detail;
  const shared = d.shared_projects ?? [];
  const already = shared.some((p) => p.slug === found.slug);
  if (on) {
    if (d.private) return conflict('A restricted meeting cannot be shared with a project.');
    if (found.slug === (d.project ?? DEFAULT_CHIP).slug)
      return conflict('The meeting already lives in that project.');
    if (!found.meetingsOn) return conflict(`Meetings is off in ${found.name}.`);
  }
  const changed = on ? !already : already;
  if (changed) {
    d.shared_projects = on
      ? [...shared, { id: found.id, slug: found.slug, name: found.name }]
      : shared.filter((p) => p.slug !== found.slug);
    bump(record, on ? 'shared' : 'unshared', ctx.request);
  }
  return HttpResponse.json(
    {
      changed,
      id: d.id,
      meeting: d.key,
      shared_projects: d.shared_projects ?? [],
      version: d.version,
    } satisfies MeetingShares,
    { headers: noStore },
  );
}

const json = (ctx: WriteContext, record: MeetingRecord, status = 200): Response =>
  HttpResponse.json(detailFor(ctx.auth, record), {
    status,
    headers: { ...noStore, ...etag(record.detail.version) },
  });

const canEdit = (ctx: WriteContext, record: MeetingRecord): boolean =>
  capabilitiesOf(ctx.auth, record).edit;

function personOf(userId: string): PersonSummary | null {
  const user = findMockUser(userId);
  return user
    ? { name: user.user.display_name, external: false, user_id: userId, avatar_url: null }
    : null;
}

// ---------------------------------------------------------------------------------------------
// Skip, unskip, privacy
// ---------------------------------------------------------------------------------------------

function skipRecord(record: MeetingRecord, reason: 'manual_skip' | 'objection', by: string): void {
  record.backup = { detail: structuredClone(record.detail), captures: record.captures };
  record.skippedBy = by;
  const d = record.detail;
  d.import = { decision: 'skip', status: d.import.status, reason };
  d.private = false;
  d.insights_state = 'none';
  d.summary = null;
  d.action_items = [];
  d.chapters = [];
  d.decisions = [];
  d.topics = [];
  d.captures = [];
  d.pipeline = [{ stage: 'import', state: 'skipped' }];
  record.captures = [];
}

function unskipRecord(record: MeetingRecord): void {
  const back = record.backup;
  if (back) {
    const version = record.detail.version;
    record.detail = { ...structuredClone(back.detail), version };
    record.captures = back.captures;
  } else {
    // Never had content (a skip by the rules): it is imported on the next sync.
    record.detail.import = { decision: 'import', status: record.detail.import.status };
    record.detail.insights_state = record.detail.import.status === 'imported' ? 'queued' : 'none';
  }
  delete record.backup;
  delete record.skippedBy;
}

// ---------------------------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------------------------

function page(items: unknown[], limit: number, cursor: string | null): Response {
  const offset =
    cursor === null
      ? 0
      : ((decodeCursor(cursor) as { offset?: number } | undefined)?.offset ?? NaN);
  if (!Number.isInteger(offset) || offset < 0)
    return problem(422, 'invalid_query', 'Invalid cursor');
  const slice = items.slice(offset, offset + limit);
  const end = offset + limit;
  return HttpResponse.json(
    { items: slice, next_cursor: end < items.length ? encodeCursor({ offset: end }) : null },
    { headers: noStore },
  );
}

function limitOf(params: URLSearchParams): number | Response {
  const raw = params.get('limit');
  const n = raw === null ? 50 : /^\d+$/.test(raw) ? Number(raw) : NaN;
  return Number.isInteger(n) && n >= 1 && n <= 200
    ? n
    : problem(422, 'invalid_query', 'limit must be from 1 to 200');
}

const KINDS = ['internal', 'external'];
const CATEGORIES = ['company_wide', 'one_on_one', 'team', 'candidate', 'unknown'];
const PLATFORMS = ['meet', 'zoom', 'other', 'unknown'];

function matchesParticipant(record: MeetingRecord, who: string, viewerId: string): boolean {
  const wanted = who === 'me' ? viewerId : who.toLowerCase();
  return record.detail.people.some(
    (p) => p.user_id === wanted || (p.email ?? '').toLowerCase() === wanted,
  );
}

/** The CC3 list filters: company, topic, series, dates, language, open action items. */
function matchesFacets(record: MeetingRecord, params: URLSearchParams): boolean {
  const d = record.detail;
  const company = params.get('company');
  const topic = params.get('topic');
  const series = params.get('series');
  const from = params.get('from');
  const to = params.get('to');
  const language = params.get('language');
  const open = params.get('has_open_action_items');
  const day = new Date(timeOf(record)).toISOString().slice(0, 10);
  const hasOpen = d.action_items.some((i) => i.state === 'suggested' || i.state === 'accepted');
  return (
    (company === null ||
      ((d.companies ?? []) as unknown as { ref: string }[]).some((c) => c.ref === company)) &&
    (topic === null || d.topics.some((t) => t.slug === topic)) &&
    (series === null || d.series?.id === series) &&
    (from === null || day >= from) &&
    (to === null || day <= to) &&
    // The mock's meetings are all in English.
    (language === null || language === 'en') &&
    (open === null || hasOpen === (open === 'true'))
  );
}

function rowsOf(auth: Authed): ActionItemRow[] {
  const rows: ActionItemRow[] = [];
  const records = [...mockMeetings.records.values()]
    .filter((r) => canSee(auth, r))
    .sort((a, b) => timeOf(b) - timeOf(a));
  for (const r of records) {
    settleItems(r);
    for (const item of r.detail.action_items) {
      rows.push({
        ...item,
        meeting: r.key,
        meeting_title: r.detail.title,
        meeting_at: r.detail.started_at ?? r.detail.scheduled_start ?? null,
      });
    }
  }
  // The ones that are not tasks yet first.
  return [...rows.filter(notYetTask), ...rows.filter((r) => !notYetTask(r))];
}

function transcriptOf(record: MeetingRecord, params: URLSearchParams): Transcript | Response {
  const capture = params.get('capture');
  const chosen =
    capture === null
      ? record.captures.find((c) => c.view.primary)
      : record.captures.find((c) => c.view.id === capture);
  if (!chosen) return notFound();
  const from = params.get('from_ms');
  const to = params.get('to_ms');
  const speaker = params.get('speaker');
  const rawLimit = params.get('limit');
  const asked = rawLimit === null ? 500 : Number(rawLimit);
  if (!Number.isInteger(asked) || asked < 1 || asked > 2000)
    return problem(422, 'invalid_query', 'limit must be from 1 to 2000');
  const limit = Math.min(asked, mockMeetings.transcriptWindow ?? asked);
  if (speaker !== null && !chosen.transcript.speakers.some((s) => s.id === speaker))
    return problem(422, 'invalid_query', 'Unknown speaker');
  const all: Segment[] = chosen.transcript.segments.filter(
    (s) =>
      (from === null || s.end_ms >= Number(from)) &&
      (to === null || s.start_ms <= Number(to)) &&
      (speaker === null || s.speaker_id === speaker),
  );
  const cut = all.length > limit;
  return {
    capture_id: chosen.view.id,
    version: chosen.transcript.version,
    speakers: structuredClone(chosen.transcript.speakers),
    segments: all.slice(0, limit),
    ...(cut ? { next_from_ms: all[limit]?.start_ms ?? 0 } : {}),
  };
}

// ---------------------------------------------------------------------------------------------
// Refs and search
// ---------------------------------------------------------------------------------------------

/** `M-n` as the ref resolver answers it. */
export function resolveMockMeeting(ref: string, userId: string): ResolvedRefDto | undefined {
  if (!/^M-\d+$/i.test(ref)) return undefined;
  const user = findMockUser(userId);
  const record = mockMeetings.records.get(ref.toUpperCase());
  if (!user || user.role === 'guest' || !record) return undefined;
  const restricted = record.detail.private && !participates(record, userId);
  if (restricted) {
    return {
      ref: record.key,
      canonical_ref: record.key,
      id: record.detail.id,
      module: 'meetings',
      entity_type: 'meeting',
      title: null,
      chip_state: null,
      state: 'restricted',
      url: null,
    };
  }
  return {
    ref: record.key,
    canonical_ref: record.key,
    id: record.detail.id,
    module: 'meetings',
    entity_type: 'meeting',
    title: record.detail.title,
    chip_state: record.detail.private
      ? 'private'
      : record.detail.import.decision === 'skip'
        ? 'skipped'
        : record.detail.import.status === 'scheduled'
          ? 'scheduled'
          : 'done',
    state: 'active',
    url: `/meetings/${record.key}`,
  };
}

const clock = (ms: number): string => {
  const s = Math.floor(ms / 1000);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${p(Math.floor(s / 3600))}:${p(Math.floor(s / 60) % 60)}:${p(s % 60)}`;
};

export interface MeetingHit {
  ref: string;
  kind: 'meeting';
  title: string;
  subtitle?: string;
  snippet?: string;
  anchor?: string;
  chip: { status: string | null };
}

/**
 * What `GET /search?kinds=meeting` finds, in the shape of the real provider: a title hit has the
 * meeting's date and platform as its subtitle; a transcript hit carries the line as its snippet,
 * the speaker as its subtitle and `M-41@HH:MM:SS` as its anchor; chapters and decisions carry their
 * moment and the meeting's title. Private meetings and skipped ones have nothing to search.
 */
export function searchMockMeetings(query: string, userId: string): MeetingHit[] {
  const needle = query.trim().toLowerCase();
  const user = findMockUser(userId);
  if (needle === '' || !user || user.role === 'guest') return [];
  const hits: MeetingHit[] = [];
  const records = [...mockMeetings.records.values()]
    .filter((r) => r.detail.import.status === 'imported')
    .sort((a, b) => timeOf(b) - timeOf(a));
  for (const r of records) {
    if (r.detail.private && !participates(r, userId)) continue;
    const status = r.detail.private
      ? 'private'
      : r.detail.import.decision === 'skip'
        ? 'skipped'
        : 'done';
    const when = new Date(r.detail.started_at ?? r.detail.scheduled_start ?? 0);
    const subtitle = `${when.toLocaleString('en-US', { month: 'short', day: 'numeric', timeZone: 'UTC' })} · ${
      r.detail.platform === 'zoom' ? 'Zoom' : r.detail.platform === 'meet' ? 'Google Meet' : 'Call'
    }`;
    if (r.detail.title.toLowerCase().includes(needle)) {
      hits.push({ ref: r.key, kind: 'meeting', title: r.detail.title, subtitle, chip: { status } });
      continue;
    }
    if (r.detail.import.decision === 'skip') continue;
    const primary = r.captures.find((c) => c.view.primary);
    const line = primary?.transcript.segments.find((s) => s.text.toLowerCase().includes(needle));
    if (line) {
      hits.push({
        ref: r.key,
        kind: 'meeting',
        title: r.detail.title,
        subtitle: line.speaker,
        snippet: line.text,
        anchor: `${r.key}@${clock(line.start_ms)}`,
        chip: { status },
      });
      continue;
    }
    const chapter = r.detail.chapters.find((c) => c.title.toLowerCase().includes(needle));
    if (chapter) {
      hits.push({
        ref: r.key,
        kind: 'meeting',
        title: chapter.title,
        subtitle: r.detail.title,
        anchor: `${r.key}@${clock(chapter.start_ms)}`,
        chip: { status },
      });
    }
  }
  return hits;
}

// ---------------------------------------------------------------------------------------------
// Test and demo helpers
// ---------------------------------------------------------------------------------------------

/** Finishes the processing of a meeting: the insights are `done`, as when the workflow ends. */
export function finishMockProcessing(key: string): void {
  const record = mockMeetings.records.get(key);
  if (!record) return;
  record.detail.insights_state = 'done';
  record.detail.pipeline = pipelineOf({ ...record.fx, insights: 'done' });
  bump(record, 'updated');
}

// ---------------------------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------------------------

const READ_ITEMS = [
  'state',
  'owner',
  'meeting',
  'from',
  'to',
  'cursor',
  'limit',
  'project',
] as const;
const STATES = ['suggested', 'accepted', 'dismissed', 'superseded', 'external'];

async function read(): Promise<Authed | Response> {
  const auth = authenticate();
  if (mockMeetings.delayMs > 0) await delay(mockMeetings.delayMs);
  return auth;
}

// ---------------------------------------------------------------------------------------------
// Series, recordings, downloads (CC3 M1-M2)
// ---------------------------------------------------------------------------------------------

/** The series the mock knows: one recurring weekly planning, its occurrences found by title. */
function seriesFixtures(): Map<string, SeriesRow> {
  const organiser = personOf(ownerOf(FIXTURES[0] as MeetingFx) ?? '');
  return new Map([
    [
      meetingId(900),
      {
        id: meetingId(900),
        title: 'Weekly planning',
        match: 'Weekly planning',
        organiser,
        occurrences: 0,
        last_occurrence: null,
        next_occurrence: null,
        can_edit: true,
        can_restrict: true,
        settings: { import_mode: 'default', one_on_one_standard: false, auto_create_tasks: false },
        version: 1,
      },
    ],
  ]);
}

/** Test hook: who organises the mock series (the organiser alone may switch automatic tasks). */
export function setMockSeriesOrganiser(seriesId: string, userId: string): void {
  const series = mockSeries.get(seriesId);
  if (series) series.organiser = personOf(userId);
}

function seriesRows(auth: Authed, series: SeriesRow): MeetingRecord[] {
  return [...mockMeetings.records.values()]
    .filter((r) => r.detail.title === series.match && canSee(auth, r))
    .sort((a, b) => timeOf(b) - timeOf(a));
}

/** How the viewer stands to a series (D8): the organiser, an admin, or an attendee. */
function standingOf(auth: Authed, series: SeriesRow) {
  const organiser = series.organiser?.user_id === auth.session.userId;
  const admin = roleOf(auth) === 'admin';
  const attendee = seriesRows(auth, series).some((r) => participates(r, auth.session.userId));
  const canEdit = organiser || admin;
  return { organiser, admin, canEdit, canRestrict: canEdit || attendee };
}

function seriesSummary(auth: Authed, series: SeriesRow): SeriesSummary {
  const rows = seriesRows(auth, series);
  const standing = standingOf(auth, series);
  const now = mockMeetings.now();
  const past = rows.filter((r) => timeOf(r) <= now);
  const next = rows.filter((r) => timeOf(r) > now).at(-1);
  return {
    id: series.id,
    title: series.title,
    organiser: series.organiser ?? null,
    can_edit: standing.canEdit,
    can_restrict: standing.canRestrict,
    settings: series.settings,
    version: series.version,
    occurrences: rows.length,
    last_occurrence: past[0] ? new Date(timeOf(past[0])).toISOString() : null,
    next_occurrence: next ? new Date(timeOf(next)).toISOString() : null,
  };
}

const seriesView = (auth: Authed, series: SeriesRow): SeriesDetail => ({
  ...seriesSummary(auth, series),
  meetings: seriesRows(auth, series).map(summaryOf),
});

const hasRecording = (record: MeetingRecord): boolean => record.detail.has_recording === true;

/*
 * Mock mode plays the 12 s HLS fixture of `@wrapt/media` (copied to `msw/mock-media/`, which is
 * the public directory of mock mode) for every recording. The manifest keeps the meeting's real
 * length, so chapters, lines and times read as in the mockup; the player stops where the clip
 * ends.
 */
const MOCK_HLS = '/mock-media/hls/master.m3u8';
const MOCK_PEAKS = '/mock-media/hls/peaks.json';
const MOCK_THUMBS = '/mock-media/hls/thumbs.vtt';

function mediaOf(record: MeetingRecord): MediaManifest {
  const startedAt = record.detail.started_at ?? new Date(mockMeetings.now()).toISOString();
  const durationMs = (record.detail.duration_seconds ?? 0) * 1000;
  const recordingId = meetingId(record.fx.no + 7000);
  const base = `/api/v1/meetings/${record.key}/media`;
  const endedAt = new Date(Date.parse(startedAt) + durationMs).toISOString();
  return {
    ref: record.key,
    status: { audio: 'ready', video: 'ready', captions: 'ready' },
    duration_ms: durationMs,
    clock: {
      transcript_started_at: startedAt,
      parts: [
        {
          recording_id: recordingId,
          started_at: startedAt,
          ended_at: endedAt,
          offset_ms: 0,
          duration_ms: durationMs,
        },
      ],
    },
    parts: [
      {
        recording_id: recordingId,
        started_at: startedAt,
        ended_at: endedAt,
        offset_ms: 0,
        duration_ms: durationMs,
        has_audio: true,
        has_video: true,
        hls: MOCK_HLS,
        waveform: MOCK_PEAKS,
        thumbnails: MOCK_THUMBS,
        captions: [{ lang: 'en', url: `${base}/captions.vtt` }],
      },
    ],
    sources: [
      {
        id: 'primary',
        role: 'primary',
        recording_id: recordingId,
        hls: MOCK_HLS,
        audio: true,
      },
    ],
    gaps: [],
    captions: [{ lang: 'en', url: `${base}/captions.vtt` }],
    chapters: record.detail.chapters.map((c) => ({
      start_ms: c.start_ms,
      playback_ms: c.start_ms,
      title: c.title,
    })),
    timeline: `${base}/timeline.json`,
    expires_at: new Date(mockMeetings.now() + 4 * 3_600_000).toISOString(),
  };
}

/** The manifest the mock serves for `key` (tests reshape it). */
export function mockMediaManifest(key: string): MediaManifest {
  const record = mockMeetings.records.get(key);
  if (!record) throw new Error(`no mock meeting ${key}`);
  return mediaOf(record);
}

const stamp = (ms: number): string => {
  const total = Math.floor(ms / 1000);
  const two = (n: number) => String(n).padStart(2, '0');
  return `${two(Math.floor(total / 3600))}:${two(Math.floor(total / 60) % 60)}:${two(total % 60)}.${String(ms % 1000).padStart(3, '0')}`;
};

function primarySegments(record: MeetingRecord): Segment[] {
  return record.captures.find((c) => c.view.primary)?.transcript.segments ?? [];
}

/** The captions track: one cue per line with a `<v Name>` voice span (ADR-0041). */
function captionsFile(record: MeetingRecord): string {
  return `WEBVTT\n\n${primarySegments(record)
    .map((s) => `${stamp(s.start_ms)} --> ${stamp(s.end_ms)}\n<v ${s.speaker}>${s.text}\n`)
    .join('\n')}`;
}

function transcriptFile(record: MeetingRecord, format: string): string {
  const segments = primarySegments(record);
  if (format === 'vtt')
    return `WEBVTT\n\n${segments
      .map((s) => `${stamp(s.start_ms)} --> ${stamp(s.end_ms)}\n${s.speaker}: ${s.text}\n`)
      .join('\n')}`;
  if (format === 'md')
    return `# ${record.detail.title}\n\n${segments.map((s) => `**${s.speaker}** (${stamp(s.start_ms)}): ${s.text}`).join('\n\n')}\n`;
  return `${segments.map((s) => `[${stamp(s.start_ms)}] ${s.speaker}: ${s.text}`).join('\n')}\n`;
}

/** The "Add to CRM" actions: the mock has no suggestions, so both only record the write. */
function crmAction(request: Request, param: string, add: boolean): Promise<Response> {
  return write(request, { body: 'required' }, (ctx) => {
    const record = target(ctx, param);
    if (record instanceof Response) return record;
    if (!capabilitiesOf(ctx.auth, record).can_decide_crm)
      return forbidden('Only the meeting owner or an admin can decide this.');
    const domain = ctx.body['domain'];
    if (typeof domain !== 'string' || domain.trim() === '')
      return invalid('/domain', 'The domain is required.', 'required');
    const d = record.detail;
    const suggestion = (d.crm_suggestions ?? []).find((c) => c.domain === domain);
    if (!suggestion) return conflict('This domain is not suggested for this meeting.');
    d.crm_suggestions = (d.crm_suggestions ?? []).filter((c) => c.domain !== domain);
    if (add) {
      const name =
        typeof ctx.body['name'] === 'string' ? ctx.body['name'] : suggestion.derived_name;
      const companies = (d.companies ?? []) as unknown as Record<string, unknown>[];
      companies.push({
        ref: `C-${String(100 + companies.length)}`,
        name,
        primary: companies.length === 0,
        relationship: 'prospect',
      });
      d.companies = companies as never;
    }
    bump(record, 'updated', ctx.request);
    return json(ctx, record);
  });
}

export const meetingHandlers: HttpHandler[] = [
  // `M-n` refs: answered here, and passed on (undefined) for every other ref.
  http.get<{ ref: string }>('/api/v1/refs/:ref', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return undefined;
    const answer = resolveMockMeeting(decodeURIComponent(params.ref), auth.session.userId);
    return answer ? HttpResponse.json(answer, { headers: noStore }) : undefined;
  }),

  // --- series, before `:key` ----------------------------------------------------------------
  http.get('/api/v1/meetings/series', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const query = listParams(request, ['cursor', 'limit', 'project']);
    if (query instanceof Response) return query;
    const limit = limitOf(query);
    if (limit instanceof Response) return limit;
    const rows = [...mockSeries.values()]
      .map((s) => seriesSummary(auth, s))
      .filter((s) => s.occurrences > 0)
      .sort((a, b) => a.title.localeCompare(b.title));
    return page(rows, limit, query.get('cursor'));
  }),

  http.get<{ id: string }>('/api/v1/meetings/series/:id', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const series = mockSeries.get(params.id);
    if (!series) return notFound();
    return HttpResponse.json(seriesView(auth, series), {
      headers: { ...noStore, ...etag(series.version) },
    });
  }),

  http.patch<{ id: string }>('/api/v1/meetings/series/:id', ({ request, params }) =>
    write(request, { body: 'required' }, (ctx) => {
      const series = mockSeries.get(params.id);
      if (!series) return notFound();
      const expected = expectedVersion(ctx.request);
      if (expected instanceof Response) return expected;
      if (expected !== undefined && expected !== series.version)
        return versionConflict(seriesView(ctx.auth, series));
      const { import_mode, one_on_one_standard, auto_create_tasks } = ctx.body;
      const standing = standingOf(ctx.auth, series);
      if (!standing.canRestrict) return forbidden('You are not part of this series.');
      // D8: the organiser or an admin change anything; an attendee only makes the import stricter;
      // auto-create is the organiser's alone.
      const rank = (mode: unknown): number => ['default', 'private', 'skip'].indexOf(String(mode));
      if (
        import_mode != null &&
        import_mode !== series.settings.import_mode &&
        !standing.canEdit &&
        rank(import_mode) <= rank(series.settings.import_mode)
      )
        return forbidden('Only the organiser or an admin can loosen the import.');
      if (
        typeof one_on_one_standard === 'boolean' &&
        one_on_one_standard !== series.settings.one_on_one_standard &&
        !standing.canEdit
      )
        return forbidden('Only the organiser or an admin can change this.');
      if (
        typeof auto_create_tasks === 'boolean' &&
        auto_create_tasks !== series.settings.auto_create_tasks &&
        !standing.organiser
      )
        return forbidden('Only the organiser can switch automatic tasks.');
      if (import_mode != null) {
        if (
          typeof import_mode !== 'string' ||
          !['default', 'private', 'skip'].includes(import_mode)
        )
          return invalid('/import_mode', 'Use default, private or skip.', 'enum');
        series.settings.import_mode = import_mode as SeriesSummary['settings']['import_mode'];
      }
      if (typeof one_on_one_standard === 'boolean')
        series.settings.one_on_one_standard = one_on_one_standard;
      if (typeof auto_create_tasks === 'boolean')
        series.settings.auto_create_tasks = auto_create_tasks;
      series.version += 1;
      return HttpResponse.json(seriesView(ctx.auth, series), {
        headers: { ...noStore, ...etag(series.version) },
      });
    }),
  ),

  // --- collections and verbs before `:key` ---------------------------------------------------
  http.get('/api/v1/meetings/action-items', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return page([], 50, null);
    const params = listParams(request, READ_ITEMS);
    if (params instanceof Response) return params;
    const limit = limitOf(params);
    if (limit instanceof Response) return limit;
    const state = params.get('state');
    if (state !== null && !STATES.includes(state))
      return problem(422, 'invalid_query', 'Unknown state');
    const owner = params.get('owner');
    const meeting = params.get('meeting');
    const from = params.get('from');
    const to = params.get('to');
    for (const date of [from, to])
      if (date !== null && !/^\d{4}-\d{2}-\d{2}$/.test(date))
        return problem(422, 'invalid_query', 'Dates are YYYY-MM-DD');
    const wanted = owner === 'me' ? auth.session.userId : owner;
    const rows = rowsOf(auth).filter(
      (row) =>
        (state === null || row.state === state) &&
        (wanted === null || row.owner?.user_id === wanted) &&
        (meeting === null || row.meeting === meeting.toUpperCase()) &&
        (from === null || (row.meeting_at ?? '').slice(0, 10) >= from) &&
        (to === null || (row.meeting_at ?? '').slice(0, 10) <= to),
    );
    return page(rows, limit, params.get('cursor'));
  }),

  http.get('/api/v1/meetings/recorder', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(
      { ...mockMeetings.recorder, rules: rulesFromSettings(mockMeetings.recorder.rules) },
      { headers: noStore },
    );
  }),

  http.get('/api/v1/meetings', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const params = listParams(request, [
      'kind',
      'category',
      'platform',
      'when',
      'participant',
      'company',
      'topic',
      'theme',
      'series',
      'from',
      'to',
      'language',
      'has_open_action_items',
      'cursor',
      'limit',
      'project',
    ]);
    if (params instanceof Response) return params;
    const limit = limitOf(params);
    if (limit instanceof Response) return limit;
    const checks: [string, string[]][] = [
      ['kind', KINDS],
      ['category', CATEGORIES],
      ['platform', PLATFORMS],
      ['when', ['past', 'upcoming']],
    ];
    for (const [name, allowed] of checks) {
      const value = params.get(name);
      if (value !== null && !allowed.includes(value))
        return problem(422, 'invalid_query', `Invalid ${name}`);
    }
    const upcoming = params.get('when') === 'upcoming';
    const participant = params.get('participant');
    const rows = [...mockMeetings.records.values()]
      .filter(
        (r) =>
          canSee(auth, r) &&
          (r.detail.import.status === 'scheduled') === upcoming &&
          (params.get('kind') === null || r.detail.kind === params.get('kind')) &&
          (params.get('category') === null || r.detail.category === params.get('category')) &&
          (params.get('platform') === null || r.detail.platform === params.get('platform')) &&
          (participant === null || matchesParticipant(r, participant, auth.session.userId)) &&
          inProject(r, params.get('project')) &&
          matchesFacets(r, params),
      )
      .sort((a, b) => (upcoming ? timeOf(a) - timeOf(b) : timeOf(b) - timeOf(a)));
    return page(rows.map(summaryOf), limit, params.get('cursor'));
  }),

  // --- one meeting ---------------------------------------------------------------------------
  // --- recording, downloads and CRM actions --------------------------------------------------
  http.get<{ key: string }>('/api/v1/meetings/:key/media', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const record = visibleRecord(auth, params.key);
    if (record instanceof Response) return record;
    if (!hasRecording(record)) return notFound();
    return HttpResponse.json(mediaOf(record), { headers: noStore });
  }),

  http.get<{ key: string }>('/api/v1/meetings/:key/media/captions.vtt', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const record = visibleRecord(auth, params.key);
    if (record instanceof Response) return record;
    if (!hasRecording(record)) return notFound();
    return new HttpResponse(captionsFile(record), {
      headers: { ...noStore, 'Content-Type': 'text/vtt' },
    });
  }),

  http.get<{ key: string }>('/api/v1/meetings/:key/media/timeline.json', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const record = visibleRecord(auth, params.key);
    if (record instanceof Response) return record;
    if (!hasRecording(record)) return notFound();
    const timeline: MediaTimeline = {
      speaking: primarySegments(record).map((s) => ({
        speaker: s.speaker,
        start_ms: s.start_ms,
        end_ms: s.end_ms,
      })),
      presence: [],
      screen: [],
    };
    return HttpResponse.json(timeline, { headers: noStore });
  }),

  http.get<{ key: string }>(
    '/api/v1/meetings/:key/transcript/download',
    async ({ params, request }) => {
      const auth = await read();
      if (auth instanceof Response) return auth;
      const record = visibleRecord(auth, params.key);
      if (record instanceof Response) return record;
      const format = new URL(request.url).searchParams.get('format') ?? '';
      if (!['txt', 'md', 'vtt'].includes(format))
        return problem(422, 'invalid_query', 'format must be txt, md or vtt');
      if (primarySegments(record).length === 0) return notFound();
      return new HttpResponse(transcriptFile(record, format), {
        headers: {
          ...noStore,
          'Content-Type': 'text/plain',
          'Content-Disposition': `attachment; filename="${record.key}.${format}"`,
        },
      });
    },
  ),

  http.post<{ key: string }>('/api/v1/meetings/:key\\:addToCrm', ({ request, params }) =>
    crmAction(request, params.key, true),
  ),

  http.post<{ key: string }>(
    '/api/v1/meetings/:key\\:dismissCrmSuggestion',
    ({ request, params }) => crmAction(request, params.key, false),
  ),

  http.get<{ key: string }>('/api/v1/meetings/:key/transcript', async ({ params, request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const record = visibleRecord(auth, params.key);
    if (record instanceof Response) return record;
    const query = listParams(request, ['capture', 'from_ms', 'to_ms', 'speaker', 'limit']);
    if (query instanceof Response) return query;
    const result = transcriptOf(record, query);
    return result instanceof Response ? result : HttpResponse.json(result, { headers: noStore });
  }),

  http.get<{ key: string }>('/api/v1/meetings/:key', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const record = visibleRecord(auth, params.key);
    if (record instanceof Response) return record;
    return HttpResponse.json(detailFor(auth, record), {
      headers: { ...noStore, ...etag(record.detail.version) },
    });
  }),

  http.patch<{ key: string }>('/api/v1/meetings/:key/summary', ({ request, params }) =>
    write(request, { body: 'required' }, (ctx) => {
      const record = target(ctx, params.key);
      if (record instanceof Response) return record;
      if (!canEdit(ctx, record)) return forbidden('Only the meeting owner can edit the summary.');
      const markdown = ctx.body['markdown'];
      if (typeof markdown !== 'string' || markdown.trim() === '')
        return invalid('/markdown', 'The summary cannot be empty.', 'required');
      if (!record.detail.summary) return conflict('This meeting has no summary.');
      record.detail.summary = {
        ...record.detail.summary,
        source: 'edited',
        markdown,
        edited_at: new Date(mockMeetings.now()).toISOString(),
        edited_by: personOf(ctx.auth.session.userId),
      };
      bump(record, 'updated', ctx.request);
      return json(ctx, record);
    }),
  ),

  http.patch<{ key: string; id: string }>(
    '/api/v1/meetings/:key/action-items/:id',
    ({ request, params }) =>
      write(request, { body: 'required' }, (ctx) => {
        const record = target(ctx, params.key);
        if (record instanceof Response) return record;
        if (!canEdit(ctx, record))
          return forbidden('Only the meeting owner can edit action items.');
        const item = record.detail.action_items.find((i) => i.id === params.id);
        if (!item) return notFound();
        if (item.state !== 'suggested')
          return conflict('Only a suggestion can be edited before it is accepted.');
        const edited = new Set(item.edited_fields);
        if ('text' in ctx.body) {
          const text = ctx.body['text'];
          if (typeof text !== 'string' || text.trim() === '')
            return invalid('/text', 'The text cannot be empty.', 'required');
          item.text = text;
          edited.add('text');
        }
        if ('due_date' in ctx.body) {
          const due = ctx.body['due_date'];
          if (due !== null && (typeof due !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(due)))
            return invalid('/due_date', 'Use YYYY-MM-DD.');
          item.due_date = due;
          edited.add('due_date');
        }
        if ('owner_id' in ctx.body) {
          const id = ctx.body['owner_id'];
          const person = typeof id === 'string' ? personOf(id) : null;
          if (id !== null && !person) return invalid('/owner_id', 'Unknown person.');
          item.owner = person;
          edited.add('owner');
        }
        item.edited_fields = [...edited];
        bump(record, 'updated', ctx.request);
        return json(ctx, record);
      }),
  ),

  http.post<{ key: string }>(
    '/api/v1/meetings/:key/action-items\\:acceptAll',
    ({ request, params }) =>
      write(request, { body: 'none' }, (ctx) => {
        const record = target(ctx, params.key);
        if (record instanceof Response) return record;
        if (!canEdit(ctx, record))
          return forbidden('Only the meeting owner can accept action items.');
        const accepted: AcceptAllResult['accepted'] = [];
        let skipped = 0;
        for (const item of record.detail.action_items) {
          if (item.state !== 'suggested') continue;
          if (item.edited_fields.length > 0) {
            skipped += 1;
            continue;
          }
          // Tasks already holds the suggestion: accepting it moves that task to "To do".
          const held = item.task_ref ? mockTasks.items.get(item.task_ref) : undefined;
          if (held?.status === 'suggested') held.status = 'todo';
          const task = held ?? createMockTask(item.text, 'todo');
          item.state = 'accepted';
          item.task_ref = task.key;
          accepted.push({ item_id: item.id, task_ref: task.key });
        }
        record.detail.action_items = [
          ...record.detail.action_items.filter((i) => i.task_ref == null),
          ...record.detail.action_items.filter((i) => i.task_ref != null),
        ];
        if (accepted.length > 0) bump(record, 'updated', ctx.request);
        return HttpResponse.json({ accepted, skipped } satisfies AcceptAllResult, {
          headers: noStore,
        });
      }),
  ),

  http.post<{ key: string; id: string }>(
    '/api/v1/meetings/:key/decisions/:id\\:dismiss',
    ({ request, params }) =>
      write(request, { body: 'optional' }, (ctx) => {
        const record = target(ctx, params.key);
        if (record instanceof Response) return record;
        if (!canEdit(ctx, record))
          return forbidden('Only the meeting owner can dismiss decisions.');
        const decision = record.detail.decisions.find((d) => d.id === params.id);
        if (!decision) return notFound();
        const reason = ctx.body['reason'];
        if (reason != null && typeof reason !== 'string')
          return invalid('/reason', 'The reason is text.');
        decision.state = 'dismissed';
        decision.dismiss_reason = reason ?? null;
        record.detail.decisions = [
          ...record.detail.decisions.filter((d) => d.state === 'active'),
          ...record.detail.decisions.filter((d) => d.state !== 'active'),
        ];
        bump(record, 'updated', ctx.request);
        return json(ctx, record);
      }),
  ),

  http.patch<{ key: string; id: string }>(
    '/api/v1/meetings/:key/decisions/:id',
    ({ request, params }) =>
      write(request, { body: 'required' }, (ctx) => {
        const record = target(ctx, params.key);
        if (record instanceof Response) return record;
        if (!canEdit(ctx, record)) return forbidden('Only the meeting owner can edit decisions.');
        const decision = record.detail.decisions.find((d) => d.id === params.id);
        if (!decision) return notFound();
        const text = ctx.body['text'];
        if (typeof text !== 'string' || text.trim() === '')
          return invalid('/text', 'The text cannot be empty.', 'required');
        decision.text = text;
        decision.edited = true;
        bump(record, 'updated', ctx.request);
        return json(ctx, record);
      }),
  ),

  http.patch<{ key: string; id: string }>(
    '/api/v1/meetings/:key/speakers/:id',
    ({ request, params }) =>
      write(request, { body: 'required' }, (ctx) => {
        const record = target(ctx, params.key);
        if (record instanceof Response) return record;
        if (!capabilitiesOf(ctx.auth, record).owner)
          return forbidden('Only the meeting owner can rename a speaker.');
        const name = ctx.body['display_name'];
        if (typeof name !== 'string' || name.trim() === '')
          return invalid('/display_name', 'The name cannot be empty.', 'required');
        let found = false;
        for (const capture of record.captures) {
          const speaker = capture.transcript.speakers.find((s) => s.id === params.id);
          if (!speaker) continue;
          if (!speaker.renamable) return conflict('Only an anonymous label can be renamed.');
          found = true;
          speaker.display_name = name.trim();
          for (const segment of capture.transcript.segments) {
            if (segment.speaker_id === speaker.id) segment.speaker = speaker.display_name;
          }
        }
        if (!found) return notFound();
        bump(record, 'updated', ctx.request);
        return json(ctx, record);
      }),
  ),

  http.post<{ key: string }>('/api/v1/meetings/:key\\:skip', ({ request, params }) =>
    write(request, { body: 'required' }, (ctx) => {
      const record = target(ctx, params.key);
      if (record instanceof Response) return record;
      if (!capabilitiesOf(ctx.auth, record).skip)
        return forbidden('Only the meeting owner or an invited colleague can skip a meeting.');
      const reason = ctx.body['reason'];
      if (reason !== 'manual_skip' && reason !== 'objection')
        return invalid('/reason', 'Use manual_skip or objection.', 'enum');
      if (record.detail.import.decision === 'skip')
        return conflict('This meeting is already skipped.');
      skipRecord(record, reason, ctx.auth.session.userId);
      bump(record, 'skipped', ctx.request);
      return json(ctx, record);
    }),
  ),

  http.post<{ key: string }>('/api/v1/meetings/:key\\:share', ({ request, params }) =>
    write(request, { body: 'required' }, (ctx) => shareChange(ctx, params.key, true)),
  ),

  http.post<{ key: string }>('/api/v1/meetings/:key\\:unshare', ({ request, params }) =>
    write(request, { body: 'required' }, (ctx) => shareChange(ctx, params.key, false)),
  ),

  http.post<{ key: string }>('/api/v1/meetings/:key\\:unskip', ({ request, params }) =>
    write(request, { body: 'none' }, (ctx) => {
      const record = target(ctx, params.key);
      if (record instanceof Response) return record;
      if (record.detail.import.decision !== 'skip') return conflict('This meeting is not skipped.');
      const caps = capabilitiesOf(ctx.auth, record);
      if (!(caps.owner || record.skippedBy === ctx.auth.session.userId))
        return forbidden(
          'Only the person who skipped it or the meeting owner can take a skip back.',
        );
      unskipRecord(record);
      bump(record, 'unskipped', ctx.request);
      return json(ctx, record);
    }),
  ),

  http.post<{ key: string }>('/api/v1/meetings/:key\\:retry', ({ request, params }) =>
    write(request, { body: 'required' }, (ctx) => {
      const record = visibleRecord(ctx.auth, params.key);
      if (record instanceof Response) return record;
      if (!capabilitiesOf(ctx.auth, record).regenerate)
        return forbidden('Only the meeting owner can retry.');
      const stage = ctx.body['stage'];
      if (!['insights', 'topics', 'links', 'tasks', 'publish'].includes(String(stage)))
        return invalid('/stage', 'Use insights, topics, links, tasks or publish.', 'enum');
      if (
        record.detail.insights_state === 'waiting_eu_route' ||
        record.detail.import.decision === 'skip'
      )
        return conflict('Insights are not generated for this meeting.');
      record.detail.insights_state = 'running';
      bump(record, 'updated', ctx.request);
      return HttpResponse.json(
        {
          meeting_id: record.detail.id,
          generation: (record.detail.last_run?.generation ?? 0) + 1,
          started: true,
        } satisfies RunStarted,
        { status: 202, headers: noStore },
      );
    }),
  ),

  http.post<{ key: string }>('/api/v1/meetings/:key\\:regenerate', ({ request, params }) =>
    write(request, { body: 'optional' }, (ctx) => {
      const record = visibleRecord(ctx.auth, params.key);
      if (record instanceof Response) return record;
      if (!capabilitiesOf(ctx.auth, record).regenerate)
        return forbidden('Only the meeting owner can regenerate.');
      if (
        record.detail.insights_state === 'waiting_eu_route' ||
        record.detail.import.decision === 'skip'
      )
        return conflict('Insights are not generated for this meeting.');
      record.detail.insights_state = 'queued';
      bump(record, 'updated', ctx.request);
      return HttpResponse.json(
        {
          meeting_id: record.detail.id,
          generation: (record.detail.last_run?.generation ?? 0) + 1,
          started: true,
        } satisfies RunStarted,
        { status: 202, headers: noStore },
      );
    }),
  ),

  http.delete<{ key: string }>('/api/v1/meetings/:key', ({ request, params }) =>
    write(request, { body: 'none' }, (ctx) => {
      const record = target(ctx, params.key);
      if (record instanceof Response) return record;
      const caps = capabilitiesOf(ctx.auth, record);
      if (!caps.owner && roleOf(ctx.auth) !== 'admin')
        return forbidden('Only the meeting owner or an admin can delete the meeting.');
      mockMeetings.records.delete(record.key);
      refreshRecorder();
      changed(record, 'deleted', ctx.request);
      return new HttpResponse(null, { status: 204, headers: noStore });
    }),
  ),

  http.patch<{ key: string }>('/api/v1/meetings/:key', ({ request, params }) =>
    write(request, { body: 'required' }, (ctx) => {
      const record = target(ctx, params.key);
      if (record instanceof Response) return record;
      if (!capabilitiesOf(ctx.auth, record).owner)
        return forbidden('Only the meeting owner can change the meeting.');
      const { title, category, visibility } = ctx.body;
      if (title != null && (typeof title !== 'string' || title.trim() === ''))
        return invalid('/title', 'The title cannot be empty.', 'required');
      if (category != null && (typeof category !== 'string' || !CATEGORIES.includes(category)))
        return invalid('/category', 'Unknown category.', 'enum');
      if (visibility != null && visibility !== 'standard' && visibility !== 'private')
        return invalid('/visibility', 'Use standard or private.', 'enum');
      const d = record.detail;
      if (typeof title === 'string') d.title = title.trim();
      if (typeof category === 'string') {
        d.category = category as typeof d.category;
        d.category_manual = true;
      }
      if (visibility === 'private' && !d.private) {
        d.private = true;
        d.import = { decision: 'import_private', status: d.import.status, reason: 'private_event' };
        d.insights_state = 'waiting_eu_route';
      } else if (visibility === 'standard' && d.private) {
        d.private = false;
        d.import = { decision: 'import', status: d.import.status };
        d.insights_state = d.summary ? 'done' : 'none';
      }
      bump(record, 'updated', ctx.request);
      return json(ctx, record);
    }),
  ),
];
