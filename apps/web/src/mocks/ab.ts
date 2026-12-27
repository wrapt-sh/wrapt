import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import type { ExperimentPage, ExperimentSummary } from './ab-types';
import { initialAbFixtures, type AbFixture } from './ab-fixtures';
import { initialFlags, abFlagHandlers, type MockFlag } from './ab-flags';
import { abWriteHandlers } from './ab-writes';
import { authenticate, decodeCursor, encodeCursor, listParams, pageLimit, problem } from './http';
import { findMockUser } from './fixtures';

/*
 * `/api/v1/ab*` for `pnpm dev:mock` and the tests (DT10b B3): the registry list with its views,
 * one experiment, its results and its launch checklist. A guest sees nothing (404, like the
 * server). The writes (the New test modal, review, decisions, manual results) are in
 * `ab-writes.ts` (B4); the flags view (B6) is in `ab-flags.ts`.
 */

export interface MockAb {
  /** Newest change first, the order the server lists them in. */
  fixtures: AbFixture[];
  /** The flags with their audit trail (B6). */
  flags: MockFlag[];
  /** The query strings of the list reads since the last reset, for the tests. */
  reads: URLSearchParams[];
  /** Paths answered with a 500, to test a read that fails. */
  failing: string[];
  /** Every write since the last reset (method, path, body, `If-Match`), for the tests. */
  writes: { method: string; path: string; body: unknown; ifMatch: string | null }[];
  /** The A/A state per property slug (the checklist's A/A item reads it). */
  aa: Record<string, { status: 'none' | 'running' | 'passed' | 'waived'; waiver_reason?: string }>;
  /** The `ab.reviewers` setting: user ids; empty means every admin (ADR-0070). */
  reviewers: string[];
}

const initial = (): MockAb => ({
  fixtures: initialAbFixtures(),
  flags: initialFlags(),
  reads: [],
  failing: [],
  writes: [],
  aa: {},
  reviewers: [],
});

export const mockAb: MockAb = initial();

export function resetMockAb(): void {
  Object.assign(mockAb, initial());
}

const notFound = () => problem(404, 'not_found', 'Not found');

/** The row of the list: the experiment's summary and its shown snapshot's primary stat. */
export function summaryOf(f: AbFixture): ExperimentSummary {
  const e = f.experiment;
  const snaps = f.results.snapshots;
  const shown = snaps.find((s) => s.decision_grade) ?? snaps[snaps.length - 1];
  const p = shown?.stats.primary;
  return {
    ...(e.decision ? { decision: e.decision.outcome } : {}),
    ...(e.end_at ? { end_date: e.end_at } : {}),
    has_alert: f.results.alerts.some((a) => !a.resolved_at),
    id: e.id,
    key: e.key,
    origin_task: e.origin_task,
    owner: e.owner,
    ...(shown && p
      ? {
          primary_result: {
            ci_high: p.ci_high,
            ci_low: p.ci_low,
            grade: shown.decision_grade ? ('decision_grade' as const) : ('interim' as const),
            lift: p.lift,
          },
        }
      : {}),
    status: e.status,
    surface: e.surface,
    title: e.title,
    updated_at: e.updated_at,
    url: e.url,
    version: e.version,
  };
}

const VIEWS: Record<string, readonly string[] | undefined> = {
  running: ['running'],
  drafts: ['draft', 'review'],
  past: ['stopped', 'decided', 'archived'],
  all: undefined,
};

const LIST_PARAMS = [
  'view',
  'owner',
  'surface',
  'property',
  'metric',
  'decision',
  'has_alert',
  'needs_decision',
  'origin_task',
  'q',
  'sort',
  'limit',
  'cursor',
  'include_total',
  'project',
];

function find(key: string): AbFixture | undefined {
  return mockAb.fixtures.find((f) => f.experiment.key === key.toUpperCase());
}

function visible(): Response | undefined {
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  return findMockUser(auth.user.user.id)?.role === 'guest' ? notFound() : undefined;
}

/** `AB-n` as the ref resolver answers it (chips, hover cards, the comments' subject check). */
export function resolveMockAb(ref: string, userId: string): ResolvedRefDto | undefined {
  if (!/^(AB|FF)-\d+$/i.test(ref)) return undefined;
  const user = findMockUser(userId);
  if (!user || user.role === 'guest') return undefined;
  if (/^FF-/i.test(ref)) {
    const flag = mockAb.flags.find((x) => x.flag.key === ref.toUpperCase())?.flag;
    return flag
      ? {
          ref: flag.key,
          canonical_ref: flag.key,
          id: flag.id,
          module: 'ab',
          entity_type: 'flag',
          title: flag.slug,
          chip_state: flag.killed ? 'killed' : flag.state,
          state: flag.state,
          url: `/ab/flags/${flag.key}`,
        }
      : undefined;
  }
  const f = find(ref);
  if (!f) return undefined;
  return {
    ref: f.experiment.key,
    canonical_ref: f.experiment.key,
    id: f.experiment.id,
    module: 'ab',
    entity_type: 'experiment',
    title: f.experiment.title,
    chip_state: f.experiment.status,
    state: f.experiment.status === 'archived' ? 'archived' : 'active',
    url: `/ab/${f.experiment.key}`,
  };
}

export const abHandlers: HttpHandler[] = [
  // The writes and the pickers first: `/ab/flags` and `/ab/audiences` must not match `/ab/:key`.
  ...abFlagHandlers(mockAb),
  ...abWriteHandlers(mockAb),

  http.get('/api/v1/ab', ({ request }) => {
    const refused = visible();
    if (refused) return refused;
    const params = listParams(request, LIST_PARAMS);
    if (params instanceof Response) return params;
    const limit = pageLimit(params);
    if (limit instanceof Response) return limit;
    mockAb.reads.push(params);
    if (mockAb.failing.includes('/api/v1/ab'))
      return problem(500, 'internal', 'Something went wrong');
    const view = params.get('view') ?? 'all';
    if (!(view in VIEWS))
      return problem(422, 'invalid_query', 'The parameter `view` is running, drafts, past or all.');
    const statuses = VIEWS[view];
    const task = params.get('origin_task');
    const q = params.get('q')?.toLowerCase();
    const rawOwner = params.get('owner');
    const me = authenticate();
    const owner = rawOwner === '@me' && !(me instanceof Response) ? me.user.user.id : rawOwner;
    const rows = mockAb.fixtures
      .filter((f) => (rawOwner ? f.experiment.owner.id === owner : true))
      .filter((f) => (statuses ? statuses.includes(f.experiment.status) : true))
      .filter((f) => (task ? f.experiment.origin_task.key === task : true))
      .filter((f) => (q ? f.experiment.title.toLowerCase().includes(q) : true))
      .map(summaryOf);
    // The cursor is the offset after the page, bound to the view and the filters it was made for.
    const filters = JSON.stringify([view, task, q, rawOwner]);
    let offset = 0;
    const cursor = params.get('cursor');
    if (cursor !== null) {
      const decoded = decodeCursor(cursor);
      const valid =
        Array.isArray(decoded) &&
        decoded.length === 2 &&
        decoded[0] === filters &&
        typeof decoded[1] === 'number';
      if (!valid) return problem(400, 'invalid_cursor', 'Invalid cursor');
      offset = decoded[1] as number;
    }
    const next = offset + limit;
    const page: ExperimentPage = {
      items: rows.slice(offset, next),
      next_cursor: next < rows.length ? encodeCursor([filters, next]) : null,
      ...(params.get('include_total') === 'true' ? { total: rows.length } : {}),
    };
    return HttpResponse.json(page, { headers: { 'Cache-Control': 'no-store' } });
  }),

  http.get('/api/v1/ab/:key/results', ({ params }) => {
    const refused = visible();
    if (refused) return refused;
    if (mockAb.failing.includes('/api/v1/ab/{key}/results'))
      return problem(500, 'internal', 'Something went wrong');
    const f = find(String(params['key']));
    return f
      ? HttpResponse.json(f.results, { headers: { 'Cache-Control': 'no-store' } })
      : notFound();
  }),

  http.get('/api/v1/ab/:key/checklist', ({ params }) => {
    const refused = visible();
    if (refused) return refused;
    const f = find(String(params['key']));
    return f
      ? HttpResponse.json(f.checklist, { headers: { 'Cache-Control': 'no-store' } })
      : notFound();
  }),

  http.get('/api/v1/ab/:key', ({ params }) => {
    const refused = visible();
    if (refused) return refused;
    const f = find(String(params['key']));
    return f
      ? HttpResponse.json(f.experiment, {
          headers: { ETag: `"${String(f.experiment.version)}"`, 'Cache-Control': 'no-store' },
        })
      : notFound();
  }),
];
