import { listRows } from '@wrapt/api-client/query';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import {
  archiveLoop,
  cancelRun,
  createLoop,
  freezeLoops,
  loopActivityQuery,
  loopListQuery,
  loopQuery,
  loopReviewsQuery,
  loopRunsQuery,
  pauseLoop,
  pluginToolsQuery,
  previewSchedule,
  publishLoop,
  resumeLoop,
  runEventsQuery,
  runLoop,
  saveDraft,
  templatesQuery,
  toLoopEntity,
  toPageSnapshot,
  toRunEntity,
  unfreezeLoops,
  updateLoop,
  versionsQuery,
} from './requests';
import type { LoopDetail, LoopListItem, RunDetail } from './types';

interface Seen {
  method: string;
  path: string;
  search: string;
  headers: Headers;
  body: unknown;
}
const seen: Seen[] = [];
const record = async (request: Request): Promise<void> => {
  const text = await request.text();
  const url = new URL(request.url);
  seen.push({
    method: request.method,
    path: url.pathname,
    search: url.search,
    headers: request.headers,
    body: text === '' ? undefined : (JSON.parse(text) as unknown),
  });
};
const ok = async ({ request }: { request: Request }) => {
  await record(request);
  return HttpResponse.json({ key: 'L-9', changed: 0, fires: [] });
};

const server = setupServer(
  http.post('/api/v1/loops', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ loop: { key: 'L-9' } }, { status: 201 });
  }),
  http.patch('/api/v1/loops/:key', ok),
  http.post('/api/v1/loops/:key\\:saveDraft', ok),
  http.post('/api/v1/loops/:key\\:publish', ok),
  http.post('/api/v1/loops/:key\\:pause', ok),
  http.post('/api/v1/loops/:key\\:resume', ok),
  http.post('/api/v1/loops/:key\\:archive', ok),
  http.post('/api/v1/loops/:key\\:run', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ ref: 'L-1/run-9' }, { status: 202 });
  }),
  http.post('/api/v1/loops/:key/runs/:n\\:cancel', ok),
  http.post('/api/v1/loops\\:freeze', ok),
  http.post('/api/v1/loops\\:unfreeze', ok),
  http.post('/api/v1/loops\\:previewSchedule', ok),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  seen.length = 0;
});
afterAll(() => {
  server.close();
});

describe('loops query keys (AG7b D4, ADR-0021)', () => {
  it('keys the loop entity by its ref', () => {
    expect(loopQuery('L-3').queryKey).toEqual(['loops', 'entity', 'L-3']);
  });

  it('keeps the loop list in collection loops and the runs in collection loop_runs', () => {
    expect(loopListQuery().queryKey).toEqual(['loops', 'list', 'loops', {}]);
    expect(loopRunsQuery('L-3').queryKey).toEqual(['loops', 'list', 'loop_runs', { key: 'L-3' }]);
    expect(loopRunsQuery('L-3', '40').queryKey).toEqual([
      'loops',
      'list',
      'loop_runs',
      { key: 'L-3', cursor: '40' },
    ]);
  });

  it('reads the reviews in the shell scope so user-topic notices refetch them', () => {
    expect(loopReviewsQuery('L-3').queryKey).toEqual([
      'shell',
      'list',
      'proposals',
      { loop: 'L-3', view: 'loop' },
    ]);
  });

  it('keeps templates, versions and the run log as auxiliary data', () => {
    expect(templatesQuery().queryKey).toEqual(['loops', 'aux', 'templates']);
    expect(versionsQuery('L-3').queryKey).toEqual(['loops', 'aux', 'versions', 'L-3']);
    expect(runEventsQuery('L-3', 42).queryKey).toEqual([
      'loops',
      'aux',
      'run-events',
      { key: 'L-3', run: 42 },
    ]);
  });
});

describe('loops cache shapes (AG7b D4)', () => {
  const loop = {
    ref: 'L-3',
    key: 'L-3',
    version: 7,
    name: 'Digest',
  } as unknown as LoopDetail['loop'];
  const detail = {
    loop,
    current: null,
    draft: null,
    next_fires: [],
    stats: {},
  } as unknown as LoopDetail;

  it('spreads the loop on the entity so ref and version are top-level, with the detail beside', () => {
    expect(toLoopEntity(detail)).toMatchObject({ ref: 'L-3', version: 7, detail });
  });

  it('stores a run entity at version 0 so every change frame refetches it', () => {
    const run = { ref: 'L-3/run-42', id: 'r', finished_at: null } as unknown as RunDetail['run'];
    const entity = toRunEntity({ run, outputs: [] });
    expect(entity).toMatchObject({ ref: 'L-3/run-42', version: 0, run, outputs: [] });
  });

  it('wraps list pages so their rows are not ledger entities', () => {
    const row = { ref: 'L-3', key: 'L-3', version: 7 } as unknown as LoopListItem;
    const snapshot = toPageSnapshot({ items: [row], next_cursor: null });
    expect(listRows(snapshot)).toEqual([]);
    expect(snapshot.page.items).toEqual([row]);
  });

  it('selects the page back out of the snapshot', () => {
    const page = { items: [], next_cursor: null };
    expect(loopListQuery().select(toPageSnapshot(page))).toBe(page);
    expect(loopRunsQuery('L-3').select(toPageSnapshot(page))).toBe(page);
  });
});

describe('loops list keys (PJ5)', () => {
  it('carry the project of the list, and stay as they were without one', () => {
    expect(loopListQuery().queryKey).toEqual(['loops', 'list', 'loops', {}]);
    expect(loopListQuery('halcyon').queryKey).toEqual([
      'loops',
      'list',
      'loops',
      { project: 'halcyon' },
    ]);
    expect(loopActivityQuery('halcyon').queryKey).not.toEqual(loopActivityQuery().queryKey);
  });
});

describe('loops requests', () => {
  it('creates with an Idempotency-Key and no If-Match', async () => {
    await createLoop({ name: 'X', definition: {} }, 'k-create');
    const [r] = seen;
    expect(r).toMatchObject({ method: 'POST', path: '/api/v1/loops' });
    expect(r?.headers.get('Idempotency-Key')).toBe('k-create');
    expect(r?.headers.has('If-Match')).toBe(false);
    expect(r?.body).toEqual({ name: 'X', definition: {} });
  });

  it('PATCHes with a quoted If-Match', async () => {
    await updateLoop('L-1', { name: 'Y' }, 4, 'k-patch');
    const [r] = seen;
    expect(r).toMatchObject({ method: 'PATCH', path: '/api/v1/loops/L-1' });
    expect(r?.headers.get('If-Match')).toBe('"4"');
    expect(r?.headers.get('Idempotency-Key')).toBe('k-patch');
  });

  it('saves a draft, publishes with the access digest, pauses with a reason', async () => {
    await saveDraft('L-1', { instructions: 'hi' }, 4, 'k1');
    await publishLoop('L-1', 'abc', 5, 'k2');
    await pauseLoop('L-1', { reason: 'Away', cancel_running: true }, 6, 'k3');
    expect(seen.map((s) => [s.path, s.headers.get('If-Match'), s.body])).toEqual([
      ['/api/v1/loops/L-1:saveDraft', '"4"', { definition: { instructions: 'hi' } }],
      ['/api/v1/loops/L-1:publish', '"5"', { access_digest: 'abc' }],
      ['/api/v1/loops/L-1:pause', '"6"', { reason: 'Away', cancel_running: true }],
    ]);
  });

  it('sends keep_unavailable_plugin_tools on a draft only when asked (PL8-4 D8)', async () => {
    await saveDraft('L-1', { instructions: 'hi' }, 4, 'k1', true);
    expect(seen[0]?.body).toEqual({
      definition: { instructions: 'hi' },
      keep_unavailable_plugin_tools: true,
    });
  });

  it('keeps the plugin tool catalog in the loops aux scope (PL8-4 D6)', () => {
    expect(pluginToolsQuery().queryKey).toEqual(['loops', 'aux', 'plugin-tools']);
  });

  it('resumes and archives with If-Match and no body', async () => {
    await resumeLoop('L-1', 7, 'k1');
    await archiveLoop('L-1', 8, 'k2');
    expect(seen.map((s) => [s.path, s.headers.get('If-Match'), s.body])).toEqual([
      ['/api/v1/loops/L-1:resume', '"7"', undefined],
      ['/api/v1/loops/L-1:archive', '"8"', undefined],
    ]);
  });

  it('starts a run with mode and version and cancels one by number', async () => {
    await runLoop('L-1', { mode: 'test', version: 'draft' }, 'k1');
    await cancelRun('L-1', 9, 'k2');
    expect(seen[0]).toMatchObject({
      path: '/api/v1/loops/L-1:run',
      body: { mode: 'test', version: 'draft' },
    });
    expect(seen[0]?.headers.has('If-Match')).toBe(false);
    expect(seen[1]).toMatchObject({ path: '/api/v1/loops/L-1/runs/9:cancel' });
  });

  it('freezes with a note, unfreezes, previews a schedule', async () => {
    await freezeLoops('Audit', 'k1');
    await unfreezeLoops('k2');
    await previewSchedule({ cron: '0 8 * * 1', timezone: 'UTC' });
    expect(seen.map((s) => [s.path, s.body])).toEqual([
      ['/api/v1/loops:freeze', { reason: 'Audit' }],
      ['/api/v1/loops:unfreeze', undefined],
      ['/api/v1/loops:previewSchedule', { cron: '0 8 * * 1', timezone: 'UTC' }],
    ]);
  });
});
