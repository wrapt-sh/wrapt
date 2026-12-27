/**
 * Home's Threads, Loops and A/B Tests sources over the mocks (plan HL4; PRD-00 SHL-FR-143, -146):
 * what each reports for the person, which data it includes and leaves out, that it throws when its
 * data cannot be read, and that it reports again when the realtime bridge refetches a list.
 * Fictional data only.
 */
import type { Suggestion, LiveRow } from '@/shell/sdk';
import { waitFor } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockAb, resetMockAb } from '@/mocks/ab';
import { MOCK_USERS } from '@/mocks/fixtures';
import { encodeCursor, problem } from '@/mocks/http';
import { mockLoops, resetMockLoops, seedMockHomeDayLoops } from '@/mocks/loops';
import { commitChange } from '@/mocks/realtime';
import { mockThreads, resetMockThreads, seedMockHomeDayThreads } from '@/mocks/threads';
import { renderSource, server, setupSourceWorld, sourceOf } from './source-harness';

setupSourceWorld();

const MAYA = MOCK_USERS[0]?.user.id ?? '';
const TOM = MOCK_USERS[1]?.user.id ?? '';

// The mocks' "now" for relative times: 10:00 in Berlin on the day the sources are given.
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'], now: new Date('2026-10-20T08:00:00Z') });
  // The harness resets the shell's mock state; each module's own data is reset here.
  resetMockThreads();
  resetMockLoops();
  resetMockAb();
  // Home's day: the failed thread of today and the loop at work (`wrapt.mock.homeDay`).
  seedMockHomeDayThreads();
  seedMockHomeDayLoops();
});
afterEach(() => {
  vi.useRealTimers();
});

/** A cursor before every row: the mock's own list from its start. */
const BEFORE_ALL = encodeCursor({ at: '9999-12-31T00:00:00.000Z', number: 0 });

const live = (module: 'threads' | 'loops' | 'ab') => sourceOf(module, 'homeLive');
const suggest = (module: 'threads' | 'ab') => sourceOf(module, 'homeSuggestions');

/** Changes a fixture thread the way the server would, then tells the bridge. */
function patchThread(key: string, patch: Record<string, unknown>): void {
  const rec = mockThreads.threads.get(key);
  if (!rec) throw new Error(`no ${key}`);
  Object.assign(rec.thread, patch);
}

const changed = (collection: string, ref: string) => {
  commitChange([`collection:${collection}`], { ref, event_type: `${collection}.updated` });
};

/** The number of threads the counts call "running" in the mock (running, provisioning, resuming). */
const runningThreads = () =>
  [...mockThreads.threads.values()].filter((r) =>
    ['running', 'provisioning', 'resuming'].includes(r.thread.status),
  ).length;

describe('Threads, Live now', () => {
  it('shows the running count and the threads that failed today', async () => {
    const run = await renderSource<LiveRow>(live('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    const n = runningThreads();
    expect(n).toBeGreaterThan(0);
    expect(run.last()?.[0]).toMatchObject({
      id: 'threads',
      module: 'threads',
      href: '/threads',
      // Red: its quiet part reports a failure (mockup `lpLive`, Home Focus D7).
      tone: 'bad',
      text: `${String(n)} agent ${n === 1 ? 'thread' : 'threads'} running`,
      detail: '1 failed today',
      rank: 0,
    });
    // The Live now word counts the threads running.
    expect(run.running()).toBe(n);
  });

  it('shows no row when nothing runs and nothing failed today', async () => {
    for (const rec of mockThreads.threads.values())
      if (rec.thread.status === 'running' || rec.thread.status === 'provisioning')
        rec.thread.status = 'done';
    patchThread('TH-11', { status: 'done' });
    const run = await renderSource<LiveRow>(live('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('shows the failures alone when nothing runs', async () => {
    for (const rec of mockThreads.threads.values())
      if (['running', 'provisioning', 'resuming'].includes(rec.thread.status))
        rec.thread.status = 'done';
    const run = await renderSource<LiveRow>(live('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    expect(run.last()?.[0]).toMatchObject({
      text: '0 agent threads running',
      detail: '1 failed today',
    });
  });

  it('says "1 agent thread running" for one', async () => {
    let kept = false;
    for (const rec of mockThreads.threads.values()) {
      if (['running', 'provisioning', 'resuming'].includes(rec.thread.status)) {
        if (kept) rec.thread.status = 'done';
        kept = true;
      }
    }
    const run = await renderSource<LiveRow>(live('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    expect(run.last()?.[0]?.text).toBe('1 agent thread running');
  });

  it('throws when the counts cannot be read', async () => {
    server.use(http.get('/api/v1/threads/counts', () => problem(500, 'internal', 'Failed')));
    const run = await renderSource<LiveRow>(live('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
  });

  it('reports again when a thread changes', async () => {
    const run = await renderSource<LiveRow>(live('threads'), { user: 0, realtime: true });
    await waitFor(() => {
      expect(run.last()?.[0]?.detail).toBe('1 failed today');
    });
    await waitFor(() => {
      expect(run.queryClient.isFetching()).toBe(0);
    });
    patchThread('TH-7', {
      status: 'failed',
      owner_id: MAYA,
      finished_at: '2026-10-20T07:00:00.000Z',
    });
    changed('threads', 'TH-7');
    await waitFor(() => {
      expect(run.last()?.[0]?.detail).toBe('2 failed today');
    });
  });
});

describe('Threads, suggestions', () => {
  it('finds a thread that failed today beyond the first page of finished threads', async () => {
    // The list is newest-created first: a thread started long ago that failed today can sit on a
    // later page. The first page here has no failure; the rest are the mock's own pages.
    const asked: (string | null)[] = [];
    server.use(
      http.get('/api/v1/threads', ({ request }) => {
        const url = new URL(request.url);
        if (url.searchParams.get('group') !== 'finished') return undefined;
        asked.push(url.searchParams.get('cursor'));
        if (url.searchParams.get('cursor') !== null) return undefined;
        return HttpResponse.json({ items: [], next_cursor: BEFORE_ALL });
      }),
    );
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()?.map((s) => s.ref)).toEqual(['TH-11']);
    });
    expect(asked).toEqual([null, BEFORE_ALL]);
  });

  it('suggests picking up the failed thread of today', async () => {
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    expect(run.last()?.[0]).toEqual({
      id: 'TH-11',
      module: 'threads',
      ref: 'TH-11',
      reason: 'failed 2 h ago',
      title: 'Pick up “Backfill missing company domains” where it stopped',
      short: 'Pick up TH-11',
      verb: 'Pick it up',
      rank: 2,
      prefill: {
        mode: 'thread',
        text: 'Continue the work of [[TH-11]], which failed: The import step ran past its 20 minute limit.',
        pills: [{ ref: 'TH-11', title: 'Backfill missing company domains' }],
      },
    });
  });

  it('words the time in minutes and "just now"', async () => {
    patchThread('TH-11', { finished_at: '2026-10-20T07:35:00.000Z' });
    const first = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(first.last()?.[0]?.reason).toBe('failed 25 min ago');
    });
  });

  it('says "just now" within a minute', async () => {
    patchThread('TH-11', { finished_at: '2026-10-20T07:59:40.000Z' });
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()?.[0]?.reason).toBe('failed just now');
    });
  });

  it('leaves the reason out of the prefill when the thread has none', async () => {
    patchThread('TH-11', { failure: null });
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    expect(run.last()?.[0]?.prefill.text).toBe('Continue the work of [[TH-11]], which failed.');
  });

  it('leaves out a failure of yesterday, of another person and a thread that succeeded', async () => {
    // Yesterday in Berlin: 23:30 the day before is 21:30Z.
    patchThread('TH-11', { finished_at: '2026-10-19T21:30:00.000Z' });
    // Another person's failure today, and Maya's thread that finished well today.
    patchThread('TH-9', {
      status: 'failed',
      owner_id: TOM,
      finished_at: '2026-10-20T06:00:00.000Z',
    });
    patchThread('TH-4', {
      status: 'done',
      owner_id: MAYA,
      finished_at: '2026-10-20T06:00:00.000Z',
    });
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('counts the person’s day in their time zone', async () => {
    // 23:30 on the 19th in Berlin is still the 19th; for a viewer in Tokyo it is the 20th.
    patchThread('TH-11', { finished_at: '2026-10-19T21:30:00.000Z' });
    const run = await renderSource<Suggestion>(suggest('threads'), {
      user: 0,
      clock: { timeZone: 'Asia/Tokyo' },
    });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
  });

  it('throws when the list cannot be read', async () => {
    server.use(http.get('/api/v1/threads', () => problem(500, 'internal', 'Failed')));
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
    expect(run.reports).toEqual([]);
  });

  it('reports again when a thread fails', async () => {
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0, realtime: true });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    await waitFor(() => {
      expect(run.queryClient.isFetching()).toBe(0);
    });
    patchThread('TH-11', { status: 'done' });
    changed('threads', 'TH-11');
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('does not report the same list twice', async () => {
    const run = await renderSource<Suggestion>(suggest('threads'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    run.rerender({});
    expect(run.reports).toHaveLength(1);
  });
});

/** Gives the loops runs in progress: L-7 already has one; these loops get theirs. */
function startRun(key: string, status: 'running' | 'queued' = 'running'): string {
  const loop = mockLoops.loops.get(key);
  const template = mockLoops.loops.get('L-7')?.runs.at(-1);
  if (!loop || !template) throw new Error('fixture missing');
  const number = loop.runs.length + 1;
  loop.runs.push({ ...template, number, status, finished_at: null });
  return `${key}/run-${String(number)}`;
}

function endRuns(key: string): void {
  for (const run of mockLoops.loops.get(key)?.runs ?? [])
    if (run.status === 'running' || run.status === 'queued') {
      run.status = 'succeeded';
      run.finished_at = '2026-10-20T08:00:00.000Z';
    }
}

describe('Loops, Live now', () => {
  it('shows the loop with a run in progress and opens the run', async () => {
    const run = await renderSource<LiveRow>(live('loops'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    expect(run.last()?.[0]).toEqual({
      id: 'L-7',
      module: 'loops',
      ref: 'L-7/run-8',
      label: 'L-7',
      text: 'Experiment watch',
      detail: 'running',
      tone: 'good',
      rank: 1,
    });
    expect(run.running()).toBe(1);
  });

  it('shows two loops and no "more" row', async () => {
    startRun('L-2');
    const run = await renderSource<LiveRow>(live('loops'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(2);
    });
    expect(
      run
        .last()
        ?.map((r) => r.id)
        .sort(),
    ).toEqual(['L-2', 'L-7']);
  });

  it('adds "and 1 more loop running" past two loops', async () => {
    startRun('L-2');
    startRun('L-3', 'queued');
    const run = await renderSource<LiveRow>(live('loops'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(3);
    });
    expect(run.last()?.at(-1)).toEqual({
      id: 'more',
      module: 'loops',
      href: '/loops',
      text: 'and 1 more loop running',
      tone: 'good',
      muted: true,
      rank: 1,
    });
  });

  it('counts several more loops', async () => {
    startRun('L-2');
    startRun('L-3');
    startRun('L-4');
    const run = await renderSource<LiveRow>(live('loops'), { user: 0 });
    await waitFor(() => {
      expect(run.last()?.at(-1)?.text).toBe('and 2 more loops running');
    });
    // Every loop at work counts on the Live now word, not only the two named.
    expect(run.running()).toBe(4);
  });

  it('reports nothing when no loop runs', async () => {
    endRuns('L-7');
    const run = await renderSource<LiveRow>(live('loops'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('asks the server for the loops at work', async () => {
    let query = '';
    server.use(
      http.get('/api/v1/loops', ({ request }) => {
        query = new URL(request.url).search;
        return undefined;
      }),
    );
    const run = await renderSource<LiveRow>(live('loops'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    const params = new URLSearchParams(query);
    expect(params.get('q')).toBe('running:true');
    expect(params.get('limit')).toBe('2');
    expect(params.get('include_total')).toBe('true');
  });

  it('throws when the list cannot be read', async () => {
    server.use(http.get('/api/v1/loops', () => problem(500, 'internal', 'Failed')));
    const run = await renderSource<LiveRow>(live('loops'), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
  });

  it('reports again when a run ends', async () => {
    const run = await renderSource<LiveRow>(live('loops'), { user: 0, realtime: true });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    await waitFor(() => {
      expect(run.queryClient.isFetching()).toBe(0);
    });
    endRuns('L-7');
    changed('loop_runs', 'L-7/run-8');
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
    const next = startRun('L-7');
    changed('loop_runs', next);
    await waitFor(() => {
      expect(run.last()?.[0]?.ref).toBe(next);
    });
  });
});

describe('A/B Tests, Live now', () => {
  it('shows the running tests with their share of the sample', async () => {
    const run = await renderSource<LiveRow>(live('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(2);
    });
    expect(run.last()).toEqual([
      {
        id: 'AB-14',
        module: 'ab',
        ref: 'AB-14',
        label: 'AB-14',
        text: 'Pricing page: annual billing as the default',
        detail: '67% of sample',
        tone: 'quiet',
        rank: 2,
      },
      expect.objectContaining({ id: 'AB-13', ref: 'AB-13', detail: '69% of sample', rank: 2 }),
    ]);
  });

  it('shows at most two and omits the share when there is none', async () => {
    const third = structuredClone(mockAb.fixtures[0]);
    if (!third) throw new Error('fixture missing');
    third.experiment.key = 'AB-99';
    third.experiment.status = 'running';
    mockAb.fixtures.push(third);
    const first = mockAb.fixtures.find((f) => f.experiment.key === 'AB-13');
    if (first) first.results.health = null;
    const run = await renderSource<LiveRow>(live('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(2);
    });
    const ab13 = run.last()?.find((r) => r.id === 'AB-13');
    if (ab13) expect(ab13).not.toHaveProperty('detail');
    // The server's total of running tests, past the two rows (review M1: not capped by a page).
    await waitFor(() => {
      expect(run.running()).toBe(3);
    });
  });

  it('asks for two running tests and their total', async () => {
    const asked: URLSearchParams[] = [];
    server.events.on('request:start', ({ request }) => {
      const url = new URL(request.url);
      if (url.pathname === '/api/v1/ab') asked.push(url.searchParams);
    });
    const run = await renderSource<LiveRow>(live('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(2);
    });
    expect(asked.map((q) => Object.fromEntries(q))).toContainEqual({
      view: 'running',
      limit: '2',
      include_total: 'true',
    });
    server.events.removeAllListeners('request:start');
  });

  it('keeps the rows, without the share, when the results cannot be read', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    mockAb.failing.push('/api/v1/ab/{key}/results');
    const run = await renderSource<LiveRow>(live('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(2);
    });
    expect(run.failed()).toBe(false);
    expect(run.last()?.map((r) => [r.id, r.detail])).toEqual([
      ['AB-14', undefined],
      ['AB-13', undefined],
    ]);
  });

  it('throws when the list cannot be read', async () => {
    mockAb.failing.push('/api/v1/ab');
    const run = await renderSource<LiveRow>(live('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
  });

  it('reports again when a test stops', async () => {
    const run = await renderSource<LiveRow>(live('ab'), { user: 0, realtime: true });
    await waitFor(() => {
      expect(run.last()).toHaveLength(2);
    });
    await waitFor(() => {
      expect(run.queryClient.isFetching()).toBe(0);
    });
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-13');
    if (f) f.experiment.status = 'stopped';
    changed('experiments', 'AB-13');
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
  });
});

describe('A/B Tests, suggestions', () => {
  it('suggests a summary for the person’s test that ends today', async () => {
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    expect(run.last()?.[0]).toEqual({
      id: 'AB-14',
      module: 'ab',
      ref: 'AB-14',
      reason: 'ends today',
      title: 'Summarize AB-14 and propose a decision',
      short: 'Summarize AB-14',
      verb: 'Summarize and decide',
      rank: 0,
      prefill: {
        mode: 'ask',
        text: 'Summarize [[AB-14]] and propose a decision.',
        pills: [{ ref: 'AB-14', title: 'Pricing page: annual billing as the default' }],
      },
    });
  });

  it('says "past its end date" after the day', async () => {
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-14');
    if (f) f.experiment.end_at = '2026-10-18T08:00:00Z';
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()?.[0]?.reason).toBe('past its end date');
    });
  });

  it('leaves out a test that ends later', async () => {
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-14');
    if (f) f.experiment.end_at = '2026-10-21T08:00:00Z';
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('leaves out a test of another person even past its end date', async () => {
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-13');
    if (f) f.experiment.end_at = '2026-10-15T08:00:00Z';
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    expect(run.last()?.map((s) => s.ref)).toEqual(['AB-14']);
  });

  it('leaves out a test that is not running', async () => {
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-14');
    if (f) f.experiment.status = 'stopped';
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('suggests nothing for a person who owns no test', async () => {
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 3 });
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });

  it('throws when the list cannot be read', async () => {
    mockAb.failing.push('/api/v1/ab');
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 0 });
    await waitFor(() => {
      expect(run.failed()).toBe(true);
    });
  });

  it('reports again when the test is decided', async () => {
    const run = await renderSource<Suggestion>(suggest('ab'), { user: 0, realtime: true });
    await waitFor(() => {
      expect(run.last()).toHaveLength(1);
    });
    await waitFor(() => {
      expect(run.queryClient.isFetching()).toBe(0);
    });
    const f = mockAb.fixtures.find((x) => x.experiment.key === 'AB-14');
    if (f) f.experiment.status = 'decided';
    changed('experiments', 'AB-14');
    await waitFor(() => {
      expect(run.last()).toEqual([]);
    });
  });
});
