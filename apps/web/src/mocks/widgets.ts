import type { ProblemDocument } from '@wrapt/api-client/query';
import { http, HttpResponse, delay, type HttpHandler } from 'msw';
import type { Widget, WidgetList, WidgetPatch } from '@/test/fixtures/widgets/types';
import { commitChange } from './realtime';
import { currentMockSession } from './state';

/**
 * The widget fixture API for the browser journeys (plan 4.9, journeys 4 to 8): `GET /widgets`,
 * `GET /widgets/{key}`, `GET /widgets/summary` (always `no-store`) and `PATCH /widgets/{key}`
 * with merge-patch, `If-Match`/`expected_version` (412 with `current`), a version bump and the
 * `Idempotency-Key` echoed as `client_key` in a realtime `change` frame. Fictional data.
 *
 * Test toggles live on `mockWidgets`; `resetMockWidgets()` restores the initial data and clears them.
 */
const NOW = '2026-10-23T09:00:00Z';

function initialWidgets(): Widget[] {
  const titles = ['Calibrate the sprocket', 'Polish the flange', 'Label the gizmo'];
  return titles.map((title, i) => ({
    id: `0198f0c0-0000-7000-8000-${String(i + 1).padStart(12, '0')}`,
    key: `WG-${String(i + 1)}`,
    title,
    status: 'todo',
    labels: [],
    note: null,
    priority: null,
    assignee: null,
    due_on: null,
    gadget: null,
    archived_at: null,
    created_at: NOW,
    updated_at: NOW,
    version: 1,
  }));
}

interface PatchLog {
  key: string;
  idempotencyKey: string | null;
  ifMatch: string | null;
  body: WidgetPatch;
}

export interface MockWidgets {
  items: Map<string, Widget>;
  /** Fail the next `times` PATCH requests with `status` (a problem+json body). */
  failPatch: { status: number; times: number } | undefined;
  /** Add `Cache-Control: no-store` to every widget response (except where it is always set). */
  noStore: boolean;
  /** Hold every widget response for this long (ms). */
  delayMs: number;
  /** Include the new snapshot as `data` in the `change` frames the server sends. */
  inline: boolean;
  /** Make GETs of widgets answer this status (a failing refetch). */
  failGet: number | undefined;
  /** PATCH requests received. */
  patches: PatchLog[];
  /** GET requests received (path, with the widget key if any). */
  gets: string[];
}

export const mockWidgets: MockWidgets = {
  items: new Map(initialWidgets().map((w) => [w.key, w])),
  failPatch: undefined,
  noStore: false,
  delayMs: 0,
  inline: false,
  failGet: undefined,
  patches: [],
  gets: [],
};

export function resetMockWidgets(): void {
  mockWidgets.items = new Map(initialWidgets().map((w) => [w.key, w]));
  mockWidgets.failPatch = undefined;
  mockWidgets.noStore = false;
  mockWidgets.delayMs = 0;
  mockWidgets.inline = false;
  mockWidgets.failGet = undefined;
  mockWidgets.patches = [];
  mockWidgets.gets = [];
  seen.clear();
}

/** Idempotency: the response of a key already served. */
const seen = new Map<string, Widget>();

function topicsOf(key: string): string[] {
  return [`entity:${key}`, 'collection:widgets'];
}

/**
 * Applies a merge-patch on the server, bumps the version and sends the `change` frame (also what
 * a test calls to simulate another user's edit, or a commit while the page is closed).
 */
export function updateWidget(
  key: string,
  fields: WidgetPatch,
  options: { clientKey?: string; op?: 'updated' | 'deleted' | 'archived' } = {},
): Widget {
  const current = mockWidgets.items.get(key);
  if (!current) throw new Error(`No widget ${key}`);
  const rest: Omit<WidgetPatch, 'expected_version'> = { ...fields };
  delete (rest as WidgetPatch).expected_version;
  const next: Widget = {
    ...current,
    ...(rest as Partial<Widget>),
    version: current.version + 1,
    updated_at: new Date().toISOString(),
  };
  mockWidgets.items.set(key, next);
  commitChange(topicsOf(key), {
    ref: key,
    op: options.op ?? 'updated',
    version: next.version,
    fields: Object.keys(rest),
    ...(options.clientKey === undefined ? {} : { client_key: options.clientKey }),
    ...(mockWidgets.inline ? { data: next } : {}),
  });
  return next;
}

function problem(status: number, code: string, extra: Partial<ProblemDocument> = {}) {
  const body: ProblemDocument = {
    type: `https://wrapt.example/problems/${code}`,
    title: code,
    status,
    code,
    ...extra,
  };
  return HttpResponse.json(body, {
    status,
    headers: { 'Content-Type': 'application/problem+json' },
  });
}

function headers(extra: Record<string, string> = {}): Record<string, string> {
  return mockWidgets.noStore ? { 'Cache-Control': 'no-store', ...extra } : extra;
}

async function gate(): Promise<void> {
  if (mockWidgets.delayMs > 0) await delay(mockWidgets.delayMs);
}

export const widgetHandlers: HttpHandler[] = [
  http.get('/api/v1/widgets/summary', async () => {
    if (!currentMockSession()) return problem(401, 'unauthenticated');
    await gate();
    return HttpResponse.json(
      { total: mockWidgets.items.size, version: 1 },
      { headers: { 'Cache-Control': 'no-store' } },
    );
  }),
  http.get('/api/v1/widgets', async () => {
    if (!currentMockSession()) return problem(401, 'unauthenticated');
    mockWidgets.gets.push('/api/v1/widgets');
    await gate();
    if (mockWidgets.failGet !== undefined) return problem(mockWidgets.failGet, 'forbidden');
    const body: WidgetList = { items: [...mockWidgets.items.values()], next_cursor: null };
    return HttpResponse.json(body, { headers: headers() });
  }),
  http.get<{ key: string }>('/api/v1/widgets/:key', async ({ params }) => {
    if (!currentMockSession()) return problem(401, 'unauthenticated');
    mockWidgets.gets.push(`/api/v1/widgets/${params.key}`);
    await gate();
    if (mockWidgets.failGet !== undefined) return problem(mockWidgets.failGet, 'forbidden');
    const widget = mockWidgets.items.get(params.key);
    if (!widget) return problem(404, 'not_found');
    return HttpResponse.json(widget, { headers: headers() });
  }),
  http.patch<{ key: string }, WidgetPatch>('/api/v1/widgets/:key', async ({ params, request }) => {
    const session = currentMockSession();
    if (!session) return problem(401, 'unauthenticated');
    if (request.headers.get('X-CSRF-Token') !== session.csrfToken) return problem(403, 'forbidden');
    const body = await request.json();
    const idempotencyKey = request.headers.get('Idempotency-Key');
    mockWidgets.patches.push({
      key: params.key,
      idempotencyKey,
      ifMatch: request.headers.get('If-Match'),
      body,
    });
    await gate();
    const failure = mockWidgets.failPatch;
    if (failure && failure.times > 0) {
      failure.times -= 1;
      return problem(failure.status, failure.status >= 500 ? 'internal' : 'validation');
    }
    const replay = idempotencyKey === null ? undefined : seen.get(idempotencyKey);
    if (replay) return HttpResponse.json(replay, { headers: headers() });
    const current = mockWidgets.items.get(params.key);
    if (!current) return problem(404, 'not_found');
    const ifMatch = request.headers.get('If-Match');
    const expected =
      body.expected_version ?? (ifMatch ? Number(ifMatch.replaceAll('"', '')) : undefined);
    if (expected !== undefined && expected !== current.version) {
      return problem(412, 'version_conflict', { current_version: current.version, current });
    }
    const next = updateWidget(params.key, body, {
      ...(idempotencyKey === null ? {} : { clientKey: idempotencyKey }),
    });
    if (idempotencyKey !== null) seen.set(idempotencyKey, next);
    return HttpResponse.json(next, { headers: headers() });
  }),
];
