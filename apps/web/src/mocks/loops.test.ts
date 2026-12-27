import { afterEach, describe, expect, it, vi } from 'vitest';
import { gwen, maya, mockServer, request, tom } from './test-helpers';
import { MOCK_USERS } from './fixtures';
import {
  advanceMockRun,
  announceMockLoopProposal,
  finishMockRun,
  mockLoops,
  resetMockLoops,
  resolveMockLoopFixtureRef,
} from './loops';
import * as realtime from './realtime';
import { recordedMockChanges } from './realtime';
import { resetMockReview, seedMockLoopProposals } from './review';
import { endMockSession, mockState, startMockSession } from './state';

/** The shapes the tests read; the mocks may not import a module's types. */
interface LoopDto {
  key: string;
  ref: string;
  name: string;
  status: string;
  class: string | null;
  version: number;
  owner_id: string;
  draft_version: number | null;
  current_version: number | null;
  paused: { reason: string; cause: string } | null;
  last_run: { status: string; at: string } | null;
  consecutive_failures: number;
  task_ref: string | null;
}
interface ListItem extends LoopDto {
  trigger_summary: string;
  next_fire: string | null;
  pending_reviews: number;
  runs_7d: number;
}
interface Detail {
  loop: LoopDto;
  current: { version: number; definition: Record<string, unknown> } | null;
  draft: { version: number; state: string; definition: Record<string, unknown> } | null;
  next_fires: string[];
  stats: {
    runs: number;
    finished: number;
    succeeded: number;
    median_duration_ms: number | null;
    tokens: number;
  };
}
interface RunDto {
  ref: string;
  number: number;
  status: string;
  mode: string;
  summary: string | null;
  error_message: string | null;
  error_class: string | null;
  content_restricted: boolean;
  skip_reason: string | null;
  finished_at: string | null;
}
interface RunDetailDto {
  run: RunDto;
  outputs: { kind: string; state: string; preview: unknown; proposal_ref: string | null }[];
}
interface Problem {
  code: string;
  status: number;
  reason?: string;
  detail?: string;
  errors?: { pointer: string; code: string }[];
  current_version?: number;
}

mockServer(() => {
  resetMockLoops();
  resetMockReview();
  seedMockLoopProposals();
});
afterEach(() => {
  endMockSession();
  vi.restoreAllMocks();
});

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const get = async <T>(path: string): Promise<T> => json<T>(await request(path));
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `lk-${String((counter += 1))}` });
const asTom = (): void => {
  startMockSession(tom);
};
const asGwen = (): void => {
  startMockSession(gwen);
};
const omar = MOCK_USERS[4]?.user.id ?? '';
const match = (version: number): Record<string, string> => ({ 'If-Match': `"${String(version)}"` });
const post = (path: string, body?: unknown, headers: Record<string, string> = {}) =>
  request(path, 'POST', body ?? {}, { ...key(), ...headers });
const detail = (k: string) => get<Detail>(`loops/${k}`);
const DIGEST = {
  template: 'weekly_digest',
  inputs: { space: '0198f0c0-1000-7000-8000-000000000001' },
};
const create = async (body: unknown) => post('loops', body);

describe('the module in mock mode (D15)', () => {
  it('turns loops.enabled on and lists the module in the bootstrap', async () => {
    const bootstrap = await get<{ features: string[]; modules: string[] }>('bootstrap');
    expect(bootstrap.features).toContain('loops.enabled');
    expect(bootstrap.modules).toContain('loops');
  });

  it('resolves L-n and L-n/run-m as refs', async () => {
    const loop = await get<{ title: string; chip_state: string; entity_type: string }>('refs/L-1');
    expect(loop).toMatchObject({
      title: 'Enrich new CRM companies',
      chip_state: 'active',
      entity_type: 'loop',
    });
    const run = await get<{ title: string; entity_type: string; url: string }>(
      `refs/${encodeURIComponent('L-1/run-14')}`,
    );
    expect(run).toMatchObject({
      title: 'Run of Enrich new CRM companies',
      entity_type: 'run',
      url: '/loops/L-1/runs/14',
    });
  });
});

describe('list (groups, pending_reviews, runs_7d)', () => {
  it('lists the mockup loops with the figures the list shows', async () => {
    const page = await get<{ items: ListItem[]; next_cursor: string | null }>('loops?limit=200');
    expect(page.items.map((l) => l.key)).toEqual([
      'L-1',
      'L-2',
      'L-3',
      'L-4',
      'L-5',
      'L-6',
      'L-7',
      'L-8',
    ]);
    const by = Object.fromEntries(page.items.map((l) => [l.key, l]));
    expect(by['L-1']).toMatchObject({
      status: 'active',
      pending_reviews: 3,
      runs_7d: 14,
      class: 'agent',
    });
    expect(by['L-4']).toMatchObject({ pending_reviews: 2, runs_7d: 1 });
    expect(by['L-6']).toMatchObject({
      status: 'draft',
      class: 'sandbox',
      runs_7d: 0,
      trigger_summary: '0 * * * * (UTC)',
    });
    expect(by['L-8']).toMatchObject({ status: 'paused', runs_7d: 0 });
    expect(by['L-2']?.trigger_summary).toBe('23 2 * * * (UTC)');
    expect(by['L-1']?.last_run?.status).toBe('needs_review');
    expect(by['L-3']?.runs_7d).toBe(1);
    expect(by['L-5']?.runs_7d).toBe(2);
    expect(by['L-2']?.runs_7d).toBe(7);
  });

  it('gives an active loop a next fire and a paused or draft one none', async () => {
    const { items } = await get<{ items: ListItem[] }>('loops?limit=200');
    const by = Object.fromEntries(items.map((l) => [l.key, l]));
    expect(by['L-2']?.next_fire).toMatch(/T02:23:00/);
    expect(by['L-8']?.next_fire).toBeNull();
    expect(by['L-6']?.next_fire).toBeNull();
  });

  it('filters with q, sorts and pages', async () => {
    const mine = await get<{ items: ListItem[] }>(`loops?q=${encodeURIComponent('status:paused')}`);
    expect(mine.items.map((l) => l.key)).toEqual(['L-8']);
    const sorted = await get<{ items: ListItem[] }>('loops?sort=name&limit=2');
    expect(sorted.items.map((l) => l.name)).toEqual([
      'Changelog posts for LinkedIn and X',
      'Enrich new CRM companies',
    ]);
    const page = await get<{ items: ListItem[]; next_cursor: string | null; total?: number }>(
      'loops?limit=3&include_total=true',
    );
    expect(page.items).toHaveLength(3);
    expect(page.next_cursor).not.toBeNull();
    expect(page.total).toBe(8);
    const bad = await request('loops?q=nope:1');
    expect(bad.status).toBe(400);
  });

  it('answers the query verb with groups', async () => {
    const response = await post('loops:query', { group_by: { field: 'status' } });
    const grouped = await json<{ groups: { key: string; count: number }[] }>(response);
    expect(Object.fromEntries(grouped.groups.map((g) => [g.key, g.count]))).toEqual({
      active: 6,
      draft: 1,
      paused: 1,
    });
  });

  it('shows a guest no loops and answers 404 for one', async () => {
    asGwen();
    expect((await get<{ items: unknown[] }>('loops')).items).toEqual([]);
    expect((await request('loops/L-1')).status).toBe(404);
  });
});

describe('get with stats', () => {
  it('carries the 7-day stats of normal runs', async () => {
    const d = await detail('L-1');
    expect(d.stats).toEqual({
      runs: 14,
      finished: 14,
      succeeded: 13,
      median_duration_ms: 160_000,
      tokens: 84_000,
    });
    expect(d.loop).toMatchObject({
      key: 'L-1',
      ref: 'L-1',
      status: 'active',
      current_version: 1,
      draft_version: null,
    });
    expect(d.next_fires).toHaveLength(5);
  });

  it('has a null median and zeros when nothing ran', async () => {
    expect((await detail('L-8')).stats).toEqual({
      runs: 0,
      finished: 0,
      succeeded: 0,
      median_duration_ms: null,
      tokens: 0,
    });
    expect((await detail('L-6')).draft).toMatchObject({ version: 1, state: 'draft' });
  });

  it('sends the version as the ETag and 404s an unknown loop', async () => {
    const response = await request('loops/L-1');
    expect(response.headers.get('ETag')).toBe('"3"');
    expect((await request('loops/L-99')).status).toBe(404);
  });
});

describe('create', () => {
  it('creates a digest loop from the template as a draft with its defaults', async () => {
    const response = await create({ name: 'Weekly work digest', definition: DIGEST });
    expect(response.status).toBe(201);
    expect(response.headers.get('Location')).toBe('/api/v1/loops/L-9');
    expect(response.headers.get('ETag')).toBe('"1"');
    const d = await json<Detail>(response);
    expect(d.loop).toMatchObject({
      key: 'L-9',
      status: 'draft',
      owner_id: maya,
      class: 'workflow',
      draft_version: 1,
    });
    expect(d.draft?.definition).toMatchObject({
      template: 'weekly_digest@1',
      class: 'workflow',
      writes: ['notes.create'],
      output: { policy: 'direct' },
      inputs: { period_days: 7 },
      triggers: [{ kind: 'cron', cron: '0 8 * * 1', timezone: 'UTC' }],
    });
    expect(d.next_fires).toEqual([]);
  });

  it('creates a custom loop, owned by the caller', async () => {
    asTom();
    const d = await json<Detail>(
      await create({
        name: ' Competitor watch ',
        definition: {
          class: 'agent',
          instructions: 'Watch.',
          reads: { internet: { search: true, fetch: false } },
          writes: ['notes.create'],
          output: { policy: 'direct_above', min_confidence: 0.8 },
          triggers: [{ kind: 'cron', cron: '0 9 * * 1', timezone: 'Europe/Berlin' }],
        },
      }),
    );
    expect(d.loop).toMatchObject({ name: 'Competitor watch', owner_id: tom, class: 'agent' });
    expect(d.draft?.definition).toMatchObject({ agent: 'claude', task_mode: 'suggest' });
  });

  it('answers 422 with a pointer for each problem at once', async () => {
    const response = await create({
      name: 'X',
      definition: {
        class: 'agent',
        triggers: [{ kind: 'cron', cron: 'nope' }],
        reads: { modules: ['nowhere'], integrations: ['nowhere'] },
        writes: ['bad tool'],
        output: { policy: 'direct_above' },
      },
    });
    expect(response.status).toBe(422);
    const p = await json<Problem>(response);
    expect(p).toMatchObject({ code: 'validation_failed', reason: 'invalid_definition' });
    expect((p.errors ?? []).map((e) => [e.pointer, e.code])).toEqual([
      ['/definition/triggers/0/cron', 'invalid'],
      ['/definition/reads/modules', 'unknown_field'],
      ['/definition/reads/integrations/0', 'unknown_integration'],
      ['/definition/writes/0', 'invalid_tool'],
      ['/definition/output/min_confidence', 'out_of_range'],
    ]);
  });

  it('refuses a blank name without a reason, an unknown template and a member creating tasks', async () => {
    const blank = await json<Problem>(await create({ name: '  ', definition: {} }));
    expect(blank.errors?.[0]?.pointer).toBe('/name');
    expect(blank.reason).toBeUndefined();
    const unknown = await json<Problem>(
      await create({ name: 'X', definition: { template: 'nope' } }),
    );
    expect(unknown.errors?.[0]).toMatchObject({
      pointer: '/definition/template',
      code: 'unknown_template',
    });
    const badInput = await json<Problem>(
      await create({
        name: 'X',
        definition: { template: 'weekly_digest', inputs: { period_days: 99 } },
      }),
    );
    expect(badInput.errors?.[0]).toMatchObject({
      pointer: '/definition/inputs/period_days',
      code: 'out_of_range',
    });
    asTom();
    const admin = await json<Problem>(
      await create({ name: 'X', definition: { class: 'agent', task_mode: 'create' } }),
    );
    expect(admin.errors?.[0]).toMatchObject({
      pointer: '/definition/task_mode',
      code: 'admin_only',
    });
    asGwen();
    expect((await create({ name: 'X', definition: {} })).status).toBe(403);
  });

  it('replays the same Idempotency-Key once and refuses a different body with 422 idempotency_key_reused (ADR-0004)', async () => {
    const headers = { 'Idempotency-Key': 'once-1' };
    const body = { name: 'Once', definition: {} };
    const a = await json<Detail>(await request('loops', 'POST', body, headers));
    const b = await json<Detail>(await request('loops', 'POST', body, headers));
    expect(b.loop.key).toBe(a.loop.key);
    expect((await get<{ items: unknown[] }>('loops?limit=200')).items).toHaveLength(9);
    const other = await request('loops', 'POST', { name: 'Other', definition: {} }, headers);
    expect(other.status).toBe(422);
  });
});

describe('manual trigger round trip (D11)', () => {
  it('keeps no schedule for [{kind: "manual"}], also for a template loop', async () => {
    const d = await json<Detail>(
      await create({
        name: 'Manual digest',
        definition: { ...DIGEST, triggers: [{ kind: 'manual' }] },
      }),
    );
    expect(d.draft?.definition['triggers']).toEqual([{ kind: 'manual' }]);
    const { items } = await get<{ items: ListItem[] }>('loops?limit=200');
    expect(items.find((l) => l.key === d.loop.key)?.trigger_summary).toBe('Manual');
  });

  it('lets a template default schedule back in for an empty list', async () => {
    const d = await json<Detail>(
      await create({ name: 'Empty', definition: { ...DIGEST, triggers: [] } }),
    );
    expect((d.draft?.definition['triggers'] as unknown[]).length).toBe(1);
  });

  it('saves a manual-only draft over a scheduled one', async () => {
    const d = await detail('L-3');
    const saved = await post(
      'loops/L-3:saveDraft',
      { definition: { ...(d.current?.definition ?? {}), triggers: [{ kind: 'manual' }] } },
      match(d.loop.version),
    );
    expect(saved.status).toBe(200);
    const after = await detail('L-3');
    expect(after.draft?.definition['triggers']).toEqual([{ kind: 'manual' }]);
    expect(after.current?.definition['triggers']).toEqual([
      { kind: 'cron', cron: '0 8 * * 1', timezone: 'UTC', catch_up: 'none' },
    ]);
  });
});

describe('PATCH and saveDraft with If-Match', () => {
  it('renames and bumps the version, 412 on a stale one with the current loop', async () => {
    const before = await detail('L-2');
    const ok = await request(
      'loops/L-2',
      'PATCH',
      { name: 'Enrich customers' },
      { ...key(), ...match(before.loop.version) },
    );
    expect(ok.status).toBe(200);
    expect(ok.headers.get('ETag')).toBe(`"${String(before.loop.version + 1)}"`);
    const stale = await request(
      'loops/L-2',
      'PATCH',
      { name: 'Again' },
      { ...key(), ...match(before.loop.version) },
    );
    expect(stale.status).toBe(412);
    const p = await json<Problem>(stale);
    expect(p).toMatchObject({ code: 'version_conflict', current_version: before.loop.version + 1 });
  });

  it('refuses a member who is not the owner with 403 not_owner', async () => {
    asTom();
    const r = await request('loops/L-2', 'PATCH', { name: 'Mine now' }, key());
    expect(r.status).toBe(403);
    expect((await json<Problem>(r)).reason).toBe('not_owner');
  });

  it('refuses a change of owner by a member and unknown members with 400', async () => {
    asTom();
    expect((await request('loops/L-3', 'PATCH', { owner_id: maya }, key())).status).toBe(403);
    expect((await request('loops/L-3', 'PATCH', { nope: 1 }, key())).status).toBe(400);
  });

  it('replaces an untested draft in place and starts a new one when tests ran on it', async () => {
    const d = await detail('L-6');
    const first = await json<{ version: number }>(
      await post(
        'loops/L-6:saveDraft',
        { definition: { instructions: 'One.', class: 'agent' } },
        match(d.loop.version),
      ),
    );
    expect(first.version).toBe(1);
    const again = await detail('L-6');
    const run = await post('loops/L-6:run', { mode: 'test', version: 'draft' });
    expect(run.status).toBe(202);
    const third = await json<{ version: number }>(
      await post(
        'loops/L-6:saveDraft',
        { definition: { instructions: 'Two.', class: 'agent' } },
        match(again.loop.version),
      ),
    );
    expect(third.version).toBe(2);
    const versions = await get<{ items: { version: number; state: string }[] }>(
      'loops/L-6/versions',
    );
    expect(versions.items.map((v) => [v.version, v.state])).toEqual([
      [2, 'draft'],
      [1, 'superseded'],
    ]);
    expect((await get<{ version: number }>('loops/L-6/versions/2')).version).toBe(2);
  });

  it('answers 422 invalid_definition for a bad draft and 409 loop_not_active when archived', async () => {
    const d = await detail('L-2');
    const bad = await post(
      'loops/L-2:saveDraft',
      { definition: { triggers: [{ kind: 'cron', cron: '1 2' }] } },
      match(d.loop.version),
    );
    expect(bad.status).toBe(422);
    expect((await json<Problem>(bad)).reason).toBe('invalid_definition');
    const archived = await post('loops/L-2:archive', undefined, match(d.loop.version));
    const next = (await detail('L-2')).loop.version;
    expect(archived.status).toBe(200);
    const conflict = await post('loops/L-2:saveDraft', { definition: {} }, match(next));
    expect(conflict.status).toBe(409);
    expect((await json<Problem>(conflict)).reason).toBe('loop_not_active');
  });
});

describe('access and publish', () => {
  const draftOf = async (k: string) => {
    await post(
      `loops/${k}:saveDraft`,
      {
        definition: {
          class: 'agent',
          instructions: 'Do it.',
          writes: ['notes.create'],
          triggers: [{ kind: 'cron', cron: '0 * * * *' }],
        },
      },
      match((await detail(k)).loop.version),
    );
    return get<{ digest: string }>(`loops/${k}/access`);
  };

  it('reads the access of the draft with a digest and publishes with it', async () => {
    const access = await draftOf('L-6');
    expect(access).toMatchObject({ digest: expect.stringMatching(/^[0-9a-f]{64}$/) as string });
    const d = await detail('L-6');
    const ok = await post(
      'loops/L-6:publish',
      { access_digest: access.digest },
      match(d.loop.version),
    );
    expect(ok.status).toBe(200);
    const after = await detail('L-6');
    expect(after.loop).toMatchObject({ status: 'active', current_version: 1, draft_version: null });
    expect(after.next_fires).toHaveLength(5);
  });

  it('answers 409 access_changed for a stale digest, 409 without a draft', async () => {
    await draftOf('L-6');
    const d = await detail('L-6');
    const changed = await post(
      'loops/L-6:publish',
      { access_digest: 'f'.repeat(64) },
      match(d.loop.version),
    );
    expect(changed.status).toBe(409);
    expect(await json<Problem>(changed)).toMatchObject({
      code: 'conflict',
      reason: 'access_changed',
    });
    const none = await detail('L-2');
    const noDraft = await post(
      'loops/L-2:publish',
      { access_digest: 'x' },
      match(none.loop.version),
    );
    expect(noDraft.status).toBe(409);
    expect((await json<Problem>(noDraft)).reason).toBeUndefined();
  });

  it('answers 422 class_unavailable for a sandbox loop and for an unavailable template', async () => {
    const access = await get<{ digest: string }>('loops/L-6/access');
    const d = await detail('L-6');
    const r = await post(
      'loops/L-6:publish',
      { access_digest: access.digest },
      match(d.loop.version),
    );
    expect(r.status).toBe(422);
    const p = await json<Problem>(r);
    expect(p).toMatchObject({ code: 'validation_failed', reason: 'class_unavailable' });
    expect(p.detail).toContain('triage_production_errors needs: integration acme, sandbox host');
  });

  it('answers 422 for blank instructions and 403 not_owner for a member', async () => {
    const created = await json<Detail>(
      await create({ name: 'Blank', definition: { class: 'agent' } }),
    );
    const access = await get<{ digest: string }>(`loops/${created.loop.key}/access`);
    const blank = await post(
      `loops/${created.loop.key}:publish`,
      { access_digest: access.digest },
      match(created.loop.version),
    );
    expect(blank.status).toBe(422);
    expect((await json<Problem>(blank)).errors?.[0]).toMatchObject({
      pointer: '/definition/instructions',
      code: 'required',
    });
    asTom();
    const member = await post(`loops/${created.loop.key}:publish`, {
      access_digest: access.digest,
    });
    expect(member.status).toBe(403);
  });
});

describe('pause, resume, archive, freeze', () => {
  it('requires a reason, pauses an active loop with the banner data, resumes it', async () => {
    const v = (await detail('L-2')).loop.version;
    const noReason = await post('loops/L-2:pause', { reason: '  ' }, match(v));
    expect(noReason.status).toBe(422);
    expect((await json<Problem>(noReason)).errors?.[0]?.pointer).toBe('/reason');
    const paused = await json<LoopDto>(
      await post('loops/L-2:pause', { reason: ' Vendor outage ' }, match(v)),
    );
    expect(paused).toMatchObject({
      status: 'paused',
      paused: { reason: 'Vendor outage', cause: 'manual' },
    });
    const again = await post('loops/L-2:pause', { reason: 'Twice' }, match(paused.version));
    expect(again.status).toBe(409);
    expect((await json<Problem>(again)).reason).toBe('loop_not_active');
    const resumed = await json<LoopDto>(
      await post('loops/L-2:resume', undefined, match(paused.version)),
    );
    expect(resumed).toMatchObject({ status: 'active', paused: null });
    const notPaused = await post('loops/L-2:resume', undefined, match(resumed.version));
    expect(notPaused.status).toBe(409);
  });

  it('cancels the running runs when the pause asks for it', async () => {
    const run = await json<RunDto>(
      await post('loops/L-2:run', { mode: 'normal', version: 'current' }),
    );
    advanceMockRun('L-2', run.number);
    const v = (await detail('L-2')).loop.version;
    await post('loops/L-2:pause', { reason: 'Stop now', cancel_running: true }, match(v));
    const after = await get<RunDetailDto>(`loops/L-2/runs/${String(run.number)}`);
    expect(after.run.status).toBe('cancelled');
  });

  it('archives and then hides the loop from the list', async () => {
    const v = (await detail('L-5')).loop.version;
    const r = await json<LoopDto>(await post('loops/L-5:archive', undefined, match(v)));
    expect(r.status).toBe('archived');
    const keys = (await get<{ items: ListItem[] }>('loops?limit=200')).items.map((l) => l.key);
    expect(keys).not.toContain('L-5');
  });

  it('freezes every active loop and lets only an admin resume or unfreeze them', async () => {
    const frozen = await json<{ changed: number }>(
      await post('loops:freeze', { reason: 'Audit week' }),
    );
    expect(frozen.changed).toBe(6);
    const l = await detail('L-2');
    expect(l.loop.paused).toMatchObject({ cause: 'frozen', reason: 'Audit week' });
    asTom();
    const member = await post(
      'loops/L-3:resume',
      undefined,
      match((await detail('L-3')).loop.version),
    );
    expect(member.status).toBe(403);
    expect((await json<Problem>(member)).reason).toBeUndefined();
    expect((await post('loops:unfreeze')).status).toBe(403);
    startMockSession(maya);
    const back = await json<{ changed: number }>(await post('loops:unfreeze'));
    expect(back.changed).toBe(6);
    expect((await detail('L-2')).loop.status).toBe('active');
    expect((await detail('L-8')).loop.status).toBe('paused');
  });

  it('answers 403 for a member freezing and step_up_required when the step-up is old', async () => {
    asTom();
    expect((await post('loops:freeze')).status).toBe(403);
    startMockSession(maya);
    mockState.stepUpRequired = true;
    const r = await post('loops:freeze', {});
    expect(r.status).toBe(403);
    expect((await json<Problem>(r)).code).toBe('step_up_required');
  });
});

describe('runs', () => {
  it('starts a normal run: queued, then running, then done, with the loop effects', async () => {
    const r = await post('loops/L-2:run', { mode: 'normal', version: 'current' });
    expect(r.status).toBe(202);
    const run = await json<RunDto>(r);
    expect(run).toMatchObject({
      ref: `L-2/run-${String(run.number)}`,
      status: 'queued',
      mode: 'normal',
    });
    expect(advanceMockRun('L-2', run.number)?.status).toBe('running');
    expect(advanceMockRun('L-2', run.number)?.status).toBe('succeeded');
    expect(advanceMockRun('L-2', run.number)).toBeUndefined();
    const l = await detail('L-2');
    expect(l.loop.last_run?.status).toBe('succeeded');
    expect(l.stats.runs).toBe(8);
  });

  it('answers draft_is_for_tests, not_owner for a member and 409 for a draft loop', async () => {
    const draft = await post('loops/L-2:run', { mode: 'normal', version: 'draft' });
    expect(draft.status).toBe(422);
    expect(await json<Problem>(draft)).toMatchObject({
      errors: [{ pointer: '/version', code: 'draft_is_for_tests' }],
    });
    asTom();
    const member = await post('loops/L-2:run', { mode: 'normal', version: 'current' });
    expect(member.status).toBe(403);
    expect((await json<Problem>(member)).reason).toBe('not_owner');
    startMockSession(maya);
    const onDraftLoop = await post('loops/L-6:run', { mode: 'normal', version: 'current' });
    expect(onDraftLoop.status).toBe(409);
    expect((await json<Problem>(onDraftLoop)).reason).toBe('loop_not_active');
    expect((await post('loops/L-2:run', { mode: 'sometimes', version: 'current' })).status).toBe(
      422,
    );
  });

  it('lets any member start a test run, which ends as test with a preview and no stats', async () => {
    asTom();
    const run = await json<RunDto>(
      await post('loops/L-3:run', { mode: 'test', version: 'current' }),
    );
    expect(run.mode).toBe('test');
    advanceMockRun('L-3', run.number);
    finishMockRun('L-3', run.number);
    const owner = await json<RunDetailDto>(await request(`loops/L-3/runs/${String(run.number)}`));
    expect(owner.run.status).toBe('test');
    // Tom owns L-3, so he sees the content and the would-be note.
    expect(owner.outputs[0]).toMatchObject({
      state: 'test',
      preview: { title: expect.any(String) as string },
    });
    expect((await detail('L-3')).stats.runs).toBe(1);
    expect((await detail('L-3')).loop.last_run?.status).toBe('succeeded');
  });

  it('answers class_unavailable for a test of the sandbox draft and the missing-draft 409', async () => {
    const r = await post('loops/L-6:run', { mode: 'test', version: 'draft' });
    expect(r.status).toBe(422);
    expect((await json<Problem>(r)).reason).toBe('class_unavailable');
    expect((await post('loops/L-2:run', { mode: 'test', version: 'draft' })).status).toBe(409);
  });

  it('skips a second normal run while one is active and refuses runs on a frozen loop', async () => {
    const first = await json<RunDto>(
      await post('loops/L-2:run', { mode: 'normal', version: 'current' }),
    );
    const second = await json<RunDto>(
      await post('loops/L-2:run', { mode: 'normal', version: 'current' }),
    );
    expect(second).toMatchObject({ status: 'skipped', skip_reason: 'skip_if_running' });
    expect(first.status).toBe('queued');
    await post('loops:freeze');
    const r = await post('loops/L-1:run', { mode: 'test', version: 'current' });
    expect(r.status).toBe(409);
  });

  it('pauses the loop after three failed normal runs in a row', async () => {
    for (let i = 0; i < 3; i++) {
      const run = await json<RunDto>(
        await post('loops/L-2:run', { mode: 'normal', version: 'current' }),
      );
      finishMockRun('L-2', run.number, { status: 'failed' });
    }
    const l = await detail('L-2');
    expect(l.loop).toMatchObject({ status: 'paused', consecutive_failures: 3 });
    expect(l.loop.paused).toMatchObject({ cause: 'auto_failures' });
    const changes = recordedMockChanges();
    expect(
      changes.some(
        (c) => c.frame['event_type'] === 'loops.loop.paused' && c.topics.includes('entity:L-2'),
      ),
    ).toBe(true);
  });

  it('pages the history newest first by run number and filters by status', async () => {
    const first = await json<{ items: RunDto[]; next_cursor: string | null }>(
      await request('loops/L-1/runs?limit=5'),
    );
    expect(first.items.map((r) => r.number)).toEqual([14, 13, 12, 11, 10]);
    expect(first.next_cursor).toBe('10');
    const second = await json<{ items: RunDto[]; next_cursor: string | null }>(
      await request(`loops/L-1/runs?limit=5&cursor=${first.next_cursor ?? ''}`),
    );
    expect(second.items.map((r) => r.number)).toEqual([9, 8, 7, 6, 5]);
    const failed = await json<{ items: RunDto[] }>(await request('loops/L-1/runs?status=failed'));
    expect(failed.items.map((r) => r.number)).toEqual([11]);
    expect((await request('loops/L-1/runs?limit=101')).status).toBe(400);
    expect((await request('loops/L-1/runs?nope=1')).status).toBeGreaterThanOrEqual(400);
  });

  it('cancels a queued run and refuses to cancel one that ended', async () => {
    const run = await json<RunDto>(
      await post('loops/L-2:run', { mode: 'normal', version: 'current' }),
    );
    const done = await json<RunDto>(await post(`loops/L-2/runs/${String(run.number)}:cancel`));
    expect(done.status).toBe('cancelled');
    expect((await post(`loops/L-2/runs/${String(run.number)}:cancel`)).status).toBe(409);
    asTom();
    const other = await json<RunDto>(
      await post('loops/L-3:run', { mode: 'normal', version: 'current' }).then((r) => r),
    );
    expect(other.status).toBe('queued');
  });
});

describe('run content (D15 of AG7a)', () => {
  it('shows the owner the content and the log, with after_seq paging', async () => {
    const d = await get<RunDetailDto>('loops/L-1/runs/14');
    expect(d.run).toMatchObject({
      content_restricted: false,
      summary: '[[C-kestrel|Kestrel Robotics]]: 4 fields written, 1 waiting for review',
    });
    const log = await get<{ items: { seq: number; kind: string }[] }>('loops/L-1/runs/14/events');
    expect(log.items[0]).toMatchObject({ seq: 1, kind: 'status' });
    expect(log.items.at(-1)?.kind).toBe('status');
    const rest = await get<{ items: { seq: number }[] }>('loops/L-1/runs/14/events?after_seq=2');
    expect(rest.items.every((e) => e.seq > 2)).toBe(true);
  });

  it('restricts a run to the owner at the time: an admin who is not the owner sees metadata only', async () => {
    // L-3 belongs to Tom; Maya is an admin and does not bypass.
    const d = await get<RunDetailDto>('loops/L-3/runs/3');
    expect(d.run).toMatchObject({
      content_restricted: true,
      summary: null,
      error_message: null,
      status: 'succeeded',
    });
    expect((await request('loops/L-3/runs/3/events')).status).toBe(404);
    const outputs = d.outputs;
    expect(outputs.every((o) => o.preview === null)).toBe(true);
    const list = await get<{ items: RunDto[] }>('loops/L-3/runs?limit=3');
    expect(list.items.every((r) => r.content_restricted && r.summary === null)).toBe(true);
  });
});

describe('reviews (D8)', () => {
  it('lists the pending proposals of the loop, newest first', async () => {
    const r = await get<{ items: { kind: string; proposal_ref: string; run_ref: string }[] }>(
      'loops/L-1/reviews',
    );
    expect(r.items.map((i) => [i.proposal_ref, i.run_ref, i.kind])).toEqual([
      ['PC-14', 'L-1/run-14', 'entity_patch'],
      ['PC-16', 'L-1/run-12', 'entity_patch'],
      ['PC-15', 'L-1/run-12', 'entity_patch'],
    ]);
    const posts = await get<{ items: { proposal_ref: string }[] }>('loops/L-4/reviews');
    expect(posts.items.map((i) => i.proposal_ref)).toEqual(['PC-18', 'PC-17']);
    expect((await get<{ items: unknown[] }>('loops/L-2/reviews')).items).toEqual([]);
  });

  it('drops a decided proposal at once while the output state follows after the feedback delay', async () => {
    mockLoops.feedbackDelayMs = 60_000;
    const p = await get<{ version: number }>('review/proposals/PC-14');
    const rejected = await request(
      'review/proposals/PC-14:reject',
      'POST',
      { reason_code: 'wrong' },
      { ...key(), ...match(p.version) },
    );
    expect(rejected.status).toBe(200);
    const reviews = await get<{ items: { proposal_ref: string }[] }>('loops/L-1/reviews');
    expect(reviews.items.map((i) => i.proposal_ref)).toEqual(['PC-16', 'PC-15']);
    // Loops has not caught up: the list still counts it and the output is still pending.
    const lagging = await get<{ items: ListItem[] }>('loops?limit=200');
    expect(lagging.items.find((l) => l.key === 'L-1')?.pending_reviews).toBe(3);
    const run = await get<RunDetailDto>('loops/L-1/runs/14');
    expect(run.outputs.find((o) => o.proposal_ref === 'PC-14')?.state).toBe('pending');
    mockLoops.feedbackDelayMs = 0;
    const caught = await get<{ items: ListItem[] }>('loops?limit=200');
    expect(caught.items.find((l) => l.key === 'L-1')?.pending_reviews).toBe(2);
    const after = await get<RunDetailDto>('loops/L-1/runs/14');
    expect(after.outputs.find((o) => o.proposal_ref === 'PC-14')?.state).toBe('rejected');
  });

  it('applies an approved loop proposal and sends the user-topic notice', async () => {
    const notify = vi.spyOn(realtime, 'emitNotify');
    const p = await get<{ version: number; base_version: number }>('review/proposals/PC-15');
    const ok = await request(
      'review/proposals/PC-15:approve',
      'POST',
      { target_version: p.base_version },
      { ...key(), ...match(p.version) },
    );
    expect(ok.status).toBe(200);
    expect((await json<{ state: string }>(ok)).state).toBe('applied');
    expect(notify).toHaveBeenCalledWith(
      'user:me',
      expect.objectContaining({ kind: expect.stringMatching(/^review\.proposal\./) as string }),
    );
    const run = await get<RunDetailDto>('loops/L-1/runs/12');
    expect(run.outputs.some((o) => o.state === 'accepted')).toBe(true);
  });

  it('announces a new pending proposal with a user-topic notice', () => {
    const notify = vi.spyOn(realtime, 'emitNotify');
    announceMockLoopProposal('L-4', 'PC-17', 3);
    expect(notify).toHaveBeenCalledWith('user:me', { kind: 'review.proposal.submitted' });
  });

  it('shows another reviewer only the proposals they review', async () => {
    startMockSession(omar);
    expect((await get<{ items: unknown[] }>('loops/L-1/reviews')).items).toEqual([]);
  });
});

describe('templates and previews', () => {
  it('describes the digest and the unavailable triage template', async () => {
    const { items } = await get<{
      items: {
        id: string;
        available: boolean;
        available_in: string | null;
        missing: string[];
        inputs: { name: string }[];
        class: string;
      }[];
    }>('loop-templates');
    expect(items.map((t) => t.id)).toEqual(['triage_production_errors', 'weekly_digest']);
    expect(items[0]).toMatchObject({
      available: false,
      class: 'sandbox',
      missing: ['integration acme', 'sandbox host'],
    });
    expect(items[0]?.available_in).toContain('Phase 2');
    expect(items[1]).toMatchObject({ available: true });
    expect(items[1]?.inputs.map((i) => i.name)).toEqual(['space', 'parent', 'period_days']);
  });

  it('previews the next five fires of a pattern and refuses a bad pattern or zone', async () => {
    const r = await json<{ fires: string[] }>(
      await post('loops:previewSchedule', { cron: '0 9 * * 1', timezone: 'UTC' }),
    );
    expect(r.fires).toHaveLength(5);
    expect(r.fires.every((f) => new Date(f).getUTCDay() === 1 && f.includes('T09:00:00'))).toBe(
      true,
    );
    const sorted = [...r.fires].sort();
    expect(r.fires).toEqual(sorted);
    const bad = await post('loops:previewSchedule', { cron: '99 9 * * *' });
    expect(bad.status).toBe(422);
    expect((await json<Problem>(bad)).errors?.[0]?.pointer).toBe('/cron');
    const zone = await post('loops:previewSchedule', { cron: '0 9 * * *', timezone: 'Mars/Base' });
    expect((await json<Problem>(zone)).errors?.[0]?.pointer).toBe('/timezone');
  });

  it('shifts the fires by the zone offset', async () => {
    const r = await json<{ fires: string[] }>(
      await post('loops:previewSchedule', { cron: '0 9 * * *', timezone: 'Asia/Tokyo' }),
    );
    expect(r.fires[0]).toMatch(/T00:00:00/);
  });
});

describe('realtime frames (D15)', () => {
  it('sends a loop write on entity:L-n and collection:loops with the client key', async () => {
    const v = (await detail('L-2')).loop.version;
    await request(
      'loops/L-2',
      'PATCH',
      { name: 'Renamed' },
      { 'Idempotency-Key': 'rt-1', ...match(v) },
    );
    const frame = recordedMockChanges().at(-1);
    expect(frame?.topics).toEqual(['entity:L-2', 'collection:loops']);
    expect(frame?.frame).toMatchObject({
      ref: 'L-2',
      event_type: 'loops.loop.updated',
      client_key: 'rt-1',
      version: v + 1,
    });
  });

  it('sends a run on entity:L-n/run-m and collection:loop_runs', async () => {
    const run = await json<RunDto>(
      await post('loops/L-2:run', { mode: 'normal', version: 'current' }),
    );
    advanceMockRun('L-2', run.number);
    advanceMockRun('L-2', run.number);
    const frames = recordedMockChanges().filter(
      (c) => c.frame['ref'] === `L-2/run-${String(run.number)}`,
    );
    expect(frames.map((c) => c.frame['event_type'])).toEqual([
      'loops.run.queued',
      'loops.run.started',
      'loops.run.succeeded',
    ]);
    for (const f of frames) {
      expect(f.topics).toEqual([
        `entity:L-2/run-${String(run.number)}`,
        'collection:loop_runs',
        'collection:loops',
      ]);
    }
  });

  it('creating a loop is a created frame on collection:loops', async () => {
    await create({ name: 'Frame', definition: {} });
    expect(recordedMockChanges().at(-1)?.frame).toMatchObject({
      ref: 'L-9',
      op: 'created',
      event_type: 'loops.loop.created',
    });
  });
});

describe('test toggles', () => {
  it('fails the next writes with the injected status and delays on request', async () => {
    mockLoops.failWrites = { status: 500, times: 1 };
    expect((await create({ name: 'Fails', definition: {} })).status).toBe(500);
    expect((await create({ name: 'Works', definition: {} })).status).toBe(201);
    expect(mockLoops.writes.map((w) => w.path)).toEqual(['/api/v1/loops', '/api/v1/loops']);
  });

  it('makes the agent class unavailable when the AI service is off', async () => {
    mockLoops.agentAvailable = false;
    const v = (await detail('L-2')).loop.version;
    const r = await post('loops/L-2:run', { mode: 'normal', version: 'current' }, match(v));
    expect(r.status).toBe(422);
    expect((await json<Problem>(r)).reason).toBe('class_unavailable');
  });
});

describe('fixture company refs (dev:mock chips show names)', () => {
  it('resolves the companies the fixtures enrich to their names, and nothing else', () => {
    expect(resolveMockLoopFixtureRef('C-kestrel')).toMatchObject({
      ref: 'C-kestrel',
      title: 'Kestrel Robotics',
      state: 'active',
    });
    expect(resolveMockLoopFixtureRef('C-tessellate')?.title).toBe('Tessellate AI');
    expect(resolveMockLoopFixtureRef('C-unknown')).toBeUndefined();
  });
});
