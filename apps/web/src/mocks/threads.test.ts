import { afterEach, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from './fixtures';
import { emitChunk, recordedMockChanges, subIdsFor } from './realtime';
import { endMockSession, mockState, startMockSession } from './state';
import { resetMockProjects, seedMockupProjects } from './projects';
import { maya, mockServer, request, tom } from './test-helpers';
import {
  advanceMockThread,
  completeMockTurn,
  mockGithubRepos,
  mockThreads,
  playMockTurn,
  resetMockThreads,
  seedMockLocalModels,
  seedMockOnlyCodex,
} from './threads';
import { FIXTURE_PROJECTS, waitingOnRunner } from './threads-fixtures';
import { storedZip } from './zip-testing';

/** The shapes the tests read; the mocks may not import a module's types. */
interface ThreadDto {
  key: string;
  version: number;
  title: string;
  status: string;
  pill: string;
  pending_approvals?: number;
  agent: string;
  owner_id: string;
  waiting_reason: string | null;
  queue_position: number | null;
  task: { ref: string; title: string | null } | null;
  steps: { key: string; label: string; state: string; started_at: string | null }[];
  project: { id: string; name: string; archived: boolean } | null;
  members: { user_id: string; role: string }[];
  context: { id: string; entity: { ref: string } }[];
  repos: { repo: string; branch: string; created_branch: boolean }[];
  bucket: { label: string } | null;
  bucket_label: string | null;
  private: boolean;
  result: string | null;
  handover: { phase: string; to_user: string } | null;
  keep_awake_until: string | null;
  machine: { label: string } | null;
  driver: string;
  sandbox: { dirty: boolean; state: string } | null;
  pull_requests: unknown[];
  queue_reason?: string | null;
  queue_runner?: {
    name: string;
    state: string;
    running: number;
    max_running: number | null;
  } | null;
}
interface PageDto {
  items: ThreadDto[];
  next_cursor: string | null;
  total?: number;
}
interface EventDto {
  seq: number;
  kind: string;
  parent?: string;
  origin: string;
  data: Record<string, unknown>;
}
interface BucketDto {
  id: string;
  label: string;
  status: string;
  slots: number;
  in_use: number;
  version: number;
  holders: { ref: string }[];
  credential: { fingerprint: string } | null;
  cooling_until: string | null;
  account_email?: string | null;
  account_warning?: string | null;
}
interface Problem {
  code: string;
  status: number;
  reason?: string;
  errors?: { pointer: string }[];
  current_version?: number;
}

mockServer(resetMockThreads);
afterEach(() => {
  endMockSession();
});

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const get = async <T>(path: string): Promise<T> => json<T>(await request(path));
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `k-${String((counter += 1))}` });
const match = (version: number): Record<string, string> => ({
  ...key(),
  'If-Match': `"${String(version)}"`,
});
const post = (path: string, body?: unknown, headers: Record<string, string> = key()) =>
  request(path, 'POST', body ?? {}, headers);
const asTom = (): void => {
  startMockSession(tom);
};
const gwenId = MOCK_USERS[2]?.user.id ?? '';
const inesId = MOCK_USERS[3]?.user.id ?? '';
const thread = (k: string) => get<ThreadDto>(`threads/${k}`);

describe('mock mode shows Threads (AG6b D15)', () => {
  it('turns threads.enabled on in the bootstrap and lists the module', async () => {
    const bootstrap = await get<{ features: string[]; modules: string[] }>('bootstrap');
    expect(bootstrap.features).toContain('threads.enabled');
    expect(bootstrap.modules).toContain('threads');
  });

  it('resolves TH- refs for the chip, hover card and peek', async () => {
    const one = await get<{ ref: string; title: string; module: string; chip_state: string }>(
      'refs/TH-1',
    );
    expect(one).toMatchObject({ module: 'threads', chip_state: 'running' });
    const batch = await get<{ items: { canonical_ref: string; state: string }[] }>(
      'refs:resolve?refs=TH-2,TH-404',
    );
    expect(batch.items.map((i) => [i.canonical_ref, i.state])).toEqual([
      ['TH-2', 'active'],
      ['TH-404', 'unavailable'],
    ]);
  });
});

describe('fixtures (D15)', () => {
  it('carries the account label on summaries and details: set while a lease is held, null otherwise', async () => {
    const all = await get<PageDto>('threads?limit=200');
    const labels = Object.fromEntries(all.items.map((t) => [t.key, t.bucket_label]));
    expect(labels['TH-1']).toBe('claude-pool-02');
    expect(labels['TH-2']).toBe('codex-pool-01');
    expect(labels['TH-4']).toBe('claude-pool-01');
    expect(labels['TH-6']).toBe('claude-pool-02');
    // TH-8 is provisioning, but the fixture has not taken its lease yet.
    for (const k of ['TH-3', 'TH-5', 'TH-7', 'TH-8', 'TH-9', 'TH-10']) expect(labels[k]).toBeNull();
    expect((await thread('TH-1')).bucket_label).toBe('claude-pool-02');
  });

  it('has the mockup threads in every state the screens show', async () => {
    const all = await get<PageDto>('threads?limit=200');
    const byKey = Object.fromEntries(all.items.map((t) => [t.key, t]));
    expect(byKey['TH-1']).toMatchObject({ status: 'running', agent: 'claude', pill: 'running' });
    expect(byKey['TH-1']?.task?.ref).toBe('T-205');
    expect(byKey['TH-2']).toMatchObject({
      status: 'idle',
      agent: 'codex',
      // A finished turn is Idle now (threads-composer D3); an approval wait is Waiting for you.
      pill: 'idle',
      waiting_reason: 'reply',
    });
    expect(byKey['TH-6']).toMatchObject({
      status: 'idle',
      pill: 'waiting_for_you',
      waiting_reason: 'approval',
    });
    expect(byKey['TH-3']).toMatchObject({ status: 'done', result: 'PR #409 merged to staging' });
    expect(byKey['TH-4']).toMatchObject({ status: 'running' });
    expect(byKey['TH-7']).toMatchObject({ status: 'failed' });
    expect(byKey['TH-8']).toMatchObject({ status: 'provisioning', pill: 'starting' });
    expect(byKey['TH-9']).toMatchObject({ status: 'queued', queue_position: 1 });
    expect(byKey['TH-10']).toMatchObject({ status: 'suspended' });
  });

  it('shows a failed thread with its class and a provisioning one with steps', async () => {
    const failed = await thread('TH-7');
    expect(failed).toMatchObject({ failure: { class: 'repo_access' } });
    expect(failed.steps.find((s) => s.key === 'fetch_repos')?.state).toBe('failed');
    const prov = await thread('TH-8');
    expect(prov.steps.map((s) => s.state)).toEqual([
      'running',
      'pending',
      'pending',
      'pending',
      'pending',
      'pending',
      'pending',
    ]);
  });

  it('covers every v1 event kind across the fixtures', async () => {
    const kinds = new Set<string>();
    for (const k of ['TH-1', 'TH-2', 'TH-3', 'TH-4', 'TH-5', 'TH-6', 'TH-7', 'TH-10']) {
      const page = await get<{ events: EventDto[] }>(`threads/${k}/events?after=0`);
      for (const e of page.events) kinds.add(e.kind);
    }
    expect([...kinds].sort()).toEqual(
      [
        'approval.requested',
        'approval.resolved',
        'file.changed',
        'message.agent',
        'message.user',
        'plan.updated',
        'reasoning',
        'system',
        'tool.completed',
        'tool.started',
        'turn.completed',
        'turn.started',
        'usage',
      ].sort(),
    );
    const th1 = await get<{ events: EventDto[] }>('threads/TH-1/events?after=0');
    const codes = th1.events.filter((e) => e.kind === 'system').map((e) => e.data['code']);
    expect(codes).toEqual(expect.arrayContaining(['pr.linked']));
    expect(codes).not.toContain('egress.denied');
    const started = th1.events
      .filter((e) => e.kind === 'tool.started')
      .map((e) => e.data['call_id']);
    const done = th1.events
      .filter((e) => e.kind === 'tool.completed')
      .map((e) => e.data['call_id']);
    // The shell call of the main agent, the running subagent and the shell call inside it.
    expect(started.filter((id) => !done.includes(id))).toEqual([
      'toolu_01Jt7cVa4RmEy9NhLs2KqXbD',
      'toolu_01Cx8nLd5QsWk2YaRf7HpTjG',
      'c-7',
    ]);
    const file = th1.events.find((e) => e.kind === 'file.changed');
    expect(String(file?.data['diff'])).toContain('@@');
    expect(th1.events.map((e) => e.seq)).toEqual(th1.events.map((_, i) => i + 1));
  });

  it('serves the subagents of TH-1 and TH-4 and filters the events by subagent (TC7)', async () => {
    const { items } = await get<PageDto>('threads?group=open&limit=200');
    const th1 = items.find((t) => t.key === 'TH-1') as unknown as {
      subagents: { id: string; kind: string; status: string; finished_at: string | null }[];
      subagent_count: number;
    };
    expect(th1.subagent_count).toBe(2);
    expect(th1.subagents.map((s) => [s.kind, s.status])).toEqual([
      ['General', 'running'],
      ['Explore', 'done'],
    ]);
    const th4 = items.find((t) => t.key === 'TH-4') as unknown as typeof th1 & {
      pending_approvals: number;
    };
    expect(th4.subagents.map((s) => [s.kind, s.status])).toEqual([
      ['General', 'waiting'],
      ['Explore', 'done'],
    ]);
    expect(th4.pending_approvals).toBe(1);
    const approvals = await get<{ subagent?: string | null }[]>('threads/TH-4/approvals');
    expect(approvals[0]?.subagent).toBe(th4.subagents[0]?.id);

    const explore = th1.subagents[1]?.id ?? '';
    const page = await get<{ events: EventDto[] }>(`threads/TH-1/events?subagent=${explore}`);
    expect(page.events.map((e) => [e.kind, e.parent ?? null])).toEqual([
      ['tool.started', null],
      ['tool.started', explore],
      ['tool.completed', explore],
      ['tool.started', explore],
      ['tool.completed', explore],
      ['tool.completed', null],
    ]);
  });

  it('has one pending and one resolved approval', async () => {
    const approvals =
      await get<{ id: string; status: string; decision: string | null }[]>(
        'threads/TH-6/approvals',
      );
    expect(approvals.map((a) => [a.status, a.decision])).toEqual([
      ['resolved', 'allow_once'],
      ['pending', null],
    ]);
  });
});

describe('list (AG6a threads_list)', () => {
  it('groups Open and Finished, failed under Finished, newest first', async () => {
    const open = await get<PageDto>('threads?group=open&limit=200');
    const finished = await get<PageDto>('threads?group=finished&limit=200');
    expect(open.items.map((t) => t.key)).toEqual([
      'TH-9',
      'TH-8',
      'TH-6',
      'TH-1',
      'TH-2',
      'TH-4',
      'TH-10',
    ]);
    expect(finished.items.map((t) => t.key)).toEqual(['TH-7', 'TH-3', 'TH-5']);
    expect(open).not.toHaveProperty('total');
  });

  it('counts the open and the finished threads (AG6a threads_counts)', async () => {
    expect(await get('threads/counts')).toMatchObject({ open: 7, finished: 3 });
    const rec = mockThreads.threads.get('TH-2');
    if (!rec) throw new Error('fixture TH-2');
    rec.thread.status = 'done';
    expect(await get('threads/counts')).toMatchObject({ open: 6, finished: 4 });
  });

  it('counts mine and every agent, and respects owner, task, project and agent', async () => {
    const counts = await get<{
      open: number;
      finished: number;
      mine: number;
      by_agent: Record<string, number>;
    }>('threads/counts');
    const records = [...mockThreads.threads.values()];
    expect(counts.mine).toBe(
      records.filter((r) => r.thread.owner_id === MOCK_USERS[0]?.user.id).length,
    );
    expect(counts.by_agent).toEqual({
      claude: records.filter((r) => r.thread.agent === 'claude').length,
      codex: records.filter((r) => r.thread.agent === 'codex').length,
      opencode: records.filter((r) => r.thread.agent === 'opencode').length,
    });
    const codex = await get<typeof counts>('threads/counts?agent=codex');
    expect(codex.open + codex.finished).toBe(counts.by_agent.codex);
    expect(codex.by_agent.claude).toBe(0);
    const both = await get<typeof counts>('threads/counts?agent=claude&agent=codex');
    expect(both.open + both.finished).toBe(counts.open + counts.finished);
    const owner = MOCK_USERS[1]?.user.id ?? '';
    const theirs = await get<typeof counts>(`threads/counts?owner=${owner}`);
    expect(theirs.open + theirs.finished).toBe(
      records.filter((r) => r.thread.owner_id === owner).length,
    );
    expect((await request('threads/counts?agent=nope')).status).toBe(422);
  });

  it('lists only the agents of the repeatable agent filter, and answers 422 for an unknown one', async () => {
    const codex = await get<PageDto>('threads?group=open&agent=codex');
    expect(codex.items.length).toBeGreaterThan(0);
    expect(codex.items.every((t) => t.agent === 'codex')).toBe(true);
    const both = await get<PageDto>('threads?group=open&agent=claude&agent=codex&limit=200');
    const all = await get<PageDto>('threads?group=open&limit=200');
    expect(both.items).toHaveLength(all.items.length);
    expect((await request('threads?agent=nope')).status).toBe(422);
  });

  it('turns a pending approval into pending_approvals and the Waiting for you pill', async () => {
    const before = await get<PageDto>('threads?group=open&limit=200');
    expect(before.items.find((t) => t.key === 'TH-1')).toMatchObject({
      pill: 'running',
      pending_approvals: 0,
    });
    mockThreads.threads.get('TH-1')?.approvals.push({
      id: 'ap-x',
      kind: 'tool',
      status: 'pending',
      request: {},
      requested_at: new Date().toISOString(),
      tool: 'Bash',
    });
    const after = await get<PageDto>('threads?group=open&limit=200');
    expect(after.items.find((t) => t.key === 'TH-1')).toMatchObject({
      pill: 'waiting_for_you',
      pending_approvals: 1,
    });
  });

  it('serves summaries: no steps, sources or members', async () => {
    const { items } = await get<PageDto>('threads?group=open&limit=1');
    expect(items[0]).toHaveProperty('pill');
    for (const field of ['steps', 'members', 'usage', 'repos'])
      expect(items[0]).not.toHaveProperty(field);
  });

  it('pages with cursors and drops total on request', async () => {
    const first = await get<PageDto>('threads?group=open&limit=3');
    expect(first.items).toHaveLength(3);
    expect(first.next_cursor).not.toBeNull();
    const second = await get<PageDto>(
      `threads?group=open&limit=3&cursor=${encodeURIComponent(first.next_cursor ?? '')}`,
    );
    expect(second.items).toHaveLength(3);
    const third = await get<PageDto>(
      `threads?group=open&limit=3&cursor=${encodeURIComponent(second.next_cursor ?? '')}`,
    );
    expect(third.items).toHaveLength(1);
    expect(third.next_cursor).toBeNull();
    expect(await get<PageDto>('threads?group=open')).not.toHaveProperty('total');
  });

  it('filters by owner, task and title, and refuses bad parameters', async () => {
    expect((await get<PageDto>(`threads?owner=${tom}`)).items.map((t) => t.key).sort()).toEqual([
      'TH-10',
      'TH-2',
      'TH-3',
      'TH-6',
      'TH-9',
    ]);
    expect((await get<PageDto>('threads?task=T-205')).items.map((t) => t.key)).toEqual(['TH-1']);
    expect((await get<PageDto>('threads?q=webinar')).items.map((t) => t.key)).toEqual(['TH-3']);
    expect((await request('threads?group=nope')).status).toBe(422);
    expect((await request('threads?limit=500')).status).toBe(400);
    expect((await request('threads?bogus=1')).status).toBe(422);
  });

  it('hides a private thread from people who are not members, with a 404', async () => {
    const created = await json<ThreadDto>(await post('threads', { goal: 'Secret', private: true }));
    asTom();
    expect((await request(`threads/${created.key}`)).status).toBe(404);
    expect((await get<PageDto>('threads?limit=200')).items.map((t) => t.key)).not.toContain(
      created.key,
    );
  });
});

describe('get and create', () => {
  it('puts the fixture threads with repos in projects', async () => {
    const t = await get<ThreadDto>('threads/TH-1');
    expect(t.project).toEqual({ id: FIXTURE_PROJECTS[0]?.id, name: 'Acme', slug: 'acme' });
    expect(t.repos.map((r) => r.repo)).toEqual(['acme-app']);
  });

  it('starts with one pooled-login acceptance recorded', async () => {
    expect((await get<unknown[]>('threads/pool/pooled-acceptance')).length).toBe(1);
  });

  it('gets a thread with its ETag and 404s an unknown key', async () => {
    const response = await request('threads/TH-1');
    expect(response.headers.get('ETag')).toBe('"1"');
    const t = await json<ThreadDto>(response);
    expect(t).not.toHaveProperty('sources');
    expect(t.bucket?.label).toBe('claude-pool-02');
    expect((await request('threads/TH-404')).status).toBe(404);
  });

  it('accepts no goal and no task: untitled, no first message', async () => {
    const response = await post('threads', {});
    expect(response.status).toBe(201);
    const t = await json<ThreadDto>(response);
    expect(t.title).toBe('New thread');
    const events = await get<{ events: EventDto[] }>(`threads/${t.key}/events?after=0`);
    expect(events.events).toEqual([]);
  });

  it('creates from a goal: 201, Location, a lease and a first user message', async () => {
    const response = await post('threads', {
      goal: 'Fix the flaky invite test',
      project: FIXTURE_PROJECTS[0]?.id,
    });
    expect(response.status).toBe(201);
    const t = await json<ThreadDto>(response);
    expect(response.headers.get('Location')).toBe(`/api/v1/threads/${t.key}`);
    expect(response.headers.get('ETag')).toBe('"1"');
    expect(t).toMatchObject({ status: 'provisioning', owner_id: maya, agent: 'claude' });
    expect(t.title).toBe('Fix the flaky invite test');
    expect(t.project).toEqual({ id: FIXTURE_PROJECTS[0]?.id, name: 'Acme', slug: 'default' });
    expect(t.repos[0]).toMatchObject({
      repo: 'acme-app',
      base_branch: 'main',
      created_branch: true,
    });
    expect(t.repos[0]?.branch).toMatch(/^th-\d+\/fix-the-flaky-invite-test$/);
    expect(t.steps.every((s) => s.state === 'pending')).toBe(true);
    const events = await get<{ events: EventDto[] }>(`threads/${t.key}/events?after=0`);
    expect(events.events.map((e) => e.kind)).toEqual(['message.user']);
    expect(events.events[0]?.data['text']).toBe('Fix the flaky invite test');
    expect(
      (await get<BucketDto[]>('threads/pool/buckets')).find((b) => b.label === 'claude-pool-04'),
    ).toMatchObject({ in_use: 1, holders: [{ ref: t.key }] });
  });

  it('creates with an effort, fast mode or Approve for me, and checks them as the server does', async () => {
    const t = await json<Record<string, unknown>>(
      await post('threads', { goal: 'Fast', model: 'claude-opus-5-5', effort: 'max', fast: true }),
    );
    expect(t).toMatchObject({ effort: 'max', fast: true, autonomy: 'autonomous' });
    const auto = await json<Record<string, unknown>>(
      await post('threads', { goal: 'Auto', autonomy: 'auto' }),
    );
    expect(auto).toMatchObject({ autonomy: 'auto', fast: false });
    const both = await post('threads', {
      goal: 'x',
      model: 'claude-opus-5-5',
      fast: true,
      autonomy: 'auto',
    });
    expect(both.status).toBe(422);
    const noFast = await post('threads', { goal: 'x', model: 'claude-sonnet-5-5', fast: true });
    expect(noFast.status).toBe(422);
    const codexAuto = await post('threads', { goal: 'x', agent: 'codex', autonomy: 'auto' });
    expect(codexAuto.status).toBe(422);
  });

  it('creates from a task, naming the branch after it and attaching it as context', async () => {
    const t = await json<ThreadDto>(
      await post('threads', { task: 'T-205', project: FIXTURE_PROJECTS[0]?.id }),
    );
    expect(t.task?.ref).toBe('T-205');
    expect(t.repos[0]?.branch).toMatch(/^t-205\//);
    expect(t.context.map((c) => c.entity.ref)).toEqual(['T-205']);
  });

  it('replays an idempotent create and refuses the key with another body', async () => {
    const headers = key();
    const a = await json<ThreadDto>(await post('threads', { goal: 'Once' }, headers));
    const b = await json<ThreadDto>(await post('threads', { goal: 'Once' }, headers));
    expect(b.key).toBe(a.key);
    const reused = await post('threads', { goal: 'Different' }, headers);
    expect(reused.status).toBe(422);
    expect(await json<Problem>(reused)).toMatchObject({ code: 'idempotency_key_reused' });
  });

  it('refuses Codex while it is off, with the reason, and allows it when on', async () => {
    mockThreads.codexEnabled = false;
    const response = await post('threads', { goal: 'x', agent: 'codex' });
    expect(response.status).toBe(422);
    expect(await json<Problem>(response)).toMatchObject({
      code: 'validation_failed',
      reason: 'agent_unavailable',
    });
    mockThreads.codexEnabled = true;
    expect((await post('threads', { goal: 'x', agent: 'codex' })).status).toBe(201);
  });

  it.each([
    [{ goal: 'x', size: '16x64' }, '/size'],
    [{ goal: 'x', keep_awake_hours: 12 }, '/keep_awake_hours'],
    [{ goal: 'x', project: '0192f3a0-0000-7000-8000-0000000000ff' }, '/project'],
    [{ goal: 'x', project: FIXTURE_PROJECTS[2]?.id }, '/project'],
    [{ goal: 'x', model: 'gpt-1' }, '/model'],
    [{ goal: 'x', task: 'T-99999' }, '/task'],
    [{ goal: 'x', autonomy: 'ask', agent: 'claude', context: ['T-99999'] }, '/context/0'],
  ])('maps %j to the pointer %s', async (body, pointer) => {
    asTom();
    const response = await post('threads', body);
    expect(response.status).toBe(422);
    expect((await json<Problem>(response)).errors?.[0]?.pointer).toBe(pointer);
  });

  it('lets an admin pick the largest size', async () => {
    expect((await post('threads', { goal: 'x', size: '16x64' })).status).toBe(201);
  });

  it('queues when no account is free, with a position, and a free account admits it', async () => {
    const first = await json<ThreadDto>(await post('threads', { goal: 'one' }));
    expect(first.status).toBe('provisioning');
    const second = await json<ThreadDto>(await post('threads', { goal: 'two' }));
    expect(second).toMatchObject({ status: 'queued', pill: 'queued', queue_position: 2 });
    expect(advanceMockThread(second.key)).toBe(false);
    await post(`threads/${first.key}:stop`, {}, match(1));
    expect(advanceMockThread(second.key)).toBe(true);
    expect((await thread(second.key)).status).toBe('provisioning');
  });

  it('reports a step as threads.thread.updated with changes.steps (AG6a ThreadUpdatedV1)', async () => {
    const t = await json<ThreadDto>(await post('threads', { goal: 'Steps' }));
    advanceMockThread(t.key);
    const frame = recordedMockChanges().at(-1)?.frame as unknown as {
      event_type: string;
      changes: { steps: { from: { state: string }[]; to: { state: string }[] } };
    };
    expect(frame.event_type).toBe('threads.thread.updated');
    expect(frame.changes.steps.from.map((s) => s.state[0]).join('')).toBe('ppppppp');
    expect(frame.changes.steps.to.map((s) => s.state[0]).join('')).toBe('rpppppp');
  });

  it('walks the steps one at a time and ends with the agent running', async () => {
    const t = await json<ThreadDto>(await post('threads', { goal: 'Walk' }));
    const seen: string[] = [];
    for (let i = 0; i < 30; i += 1) {
      const now = await thread(t.key);
      seen.push(now.steps.map((s) => s.state[0]).join(''));
      if (now.status !== 'provisioning') break;
      advanceMockThread(t.key);
    }
    expect(seen[0]).toBe('ppppppp');
    expect(seen).toContain('drppppp');
    const done = await thread(t.key);
    expect(done.status).toBe('running');
    expect(done.steps.every((s) => s.state === 'done')).toBe(true);
    expect(done.machine).not.toBeNull();
    expect(done.version).toBeGreaterThan(5);
    const kinds = (await get<{ events: EventDto[] }>(`threads/${t.key}/events?after=0`)).events.map(
      (e) => e.kind,
    );
    expect(kinds).toEqual(['message.user', 'turn.started']);
  });
});

describe('patch', () => {
  it('requires If-Match (428), refuses a stale one (412 with current_version) and bumps the version', async () => {
    const body = { title: 'Renamed' };
    expect((await request('threads/TH-1', 'PATCH', body, key())).status).toBe(428);
    const stale = await request('threads/TH-1', 'PATCH', body, match(7));
    expect(stale.status).toBe(412);
    expect((await json<Problem>(stale)).current_version).toBe(1);
    const ok = await request('threads/TH-1', 'PATCH', body, match(1));
    expect(ok.status).toBe(200);
    expect(ok.headers.get('ETag')).toBe('"2"');
    expect((await json<ThreadDto>(ok)).title).toBe('Renamed');
  });

  it('changes the model, effort and fast mode and echoes them', async () => {
    const t = await json<Record<string, unknown>>(await request('threads/TH-1'));
    expect(t).toMatchObject({ effort: 'high', fast: false, model_controls: true });
    const fast = await request('threads/TH-1', 'PATCH', { fast: true, effort: 'max' }, match(1));
    expect(await json<Record<string, unknown>>(fast)).toMatchObject({ fast: true, effort: 'max' });
    // Sonnet has no fast mode: switching to it turns fast off.
    const sonnet = await request('threads/TH-1', 'PATCH', { model: 'claude-sonnet-5-5' }, match(2));
    expect(await json<Record<string, unknown>>(sonnet)).toMatchObject({
      model: 'claude-sonnet-5-5',
      fast: false,
    });
    const nope = await request('threads/TH-1', 'PATCH', { fast: true }, match(3));
    expect(nope.status).toBe(422);
    // `null` returns to the model's default effort (ADR-0004 merge patch).
    const reset = await request('threads/TH-1', 'PATCH', { effort: null }, match(3));
    expect(await json<Record<string, unknown>>(reset)).toMatchObject({ effort: null });
  });

  it('is for the owner and admins; a collaborator gets 403', async () => {
    asTom();
    const response = await request('threads/TH-1', 'PATCH', { title: 'x' }, match(1));
    expect(response.status).toBe(403);
  });

  it('names an existing branch in every repo of the project', async () => {
    const t = await json<ThreadDto>(
      await post('threads', {
        goal: 'Branch',
        project: FIXTURE_PROJECTS[1]?.id,
        branch: 'feat/x',
      }),
    );
    expect(t.repos).toMatchObject([
      { repo: 'acme-website', branch: 'feat/x', base_branch: 'main', created_branch: false },
      { repo: 'acme-promo', branch: 'feat/x', base_branch: 'trunk', created_branch: false },
    ]);
  });

  it('refuses an archived project with the reason project_archived', async () => {
    const response = await post('threads', { goal: 'x', project: FIXTURE_PROJECTS[2]?.id });
    expect(response.status).toBe(422);
    expect(await json<Problem>(response)).toMatchObject({ reason: 'project_archived' });
  });

  it('applies the admin default agent and size when the body names none', async () => {
    mockThreads.codexEnabled = true;
    for (const [key, value] of [
      ['threads.default_agent', 'codex'],
      ['threads.default_size', '8x32'],
    ] as const) {
      const setting = mockState.system.settings.find((s) => s.key === key);
      if (setting) setting.effective = value;
    }
    const t = await json<ThreadDto & { size: string }>(await post('threads', { goal: 'd' }));
    expect(t).toMatchObject({ agent: 'codex', size: '8x32' });
    const explicit = await json<ThreadDto>(await post('threads', { goal: 'd', agent: 'claude' }));
    expect(explicit.agent).toBe('claude');
  });

  it('sets and clears keep-awake and validates the hours', async () => {
    const on = await json<ThreadDto>(
      await request('threads/TH-4', 'PATCH', { keep_awake_hours: 2 }, match(1)),
    );
    expect(on.keep_awake_until).not.toBeNull();
    const off = await json<ThreadDto>(
      await request('threads/TH-4', 'PATCH', { keep_awake_hours: 0 }, match(on.version)),
    );
    expect(off.keep_awake_until).toBeNull();
    expect(
      (await request('threads/TH-4', 'PATCH', { keep_awake_hours: 9 }, match(off.version))).status,
    ).toBe(422);
  });

  it('refuses a change to an ended thread with 409', async () => {
    const response = await request('threads/TH-3', 'PATCH', { title: 'x' }, match(1));
    expect(response.status).toBe(409);
  });

  it('commits a change on the entity and the collection topics', async () => {
    await request('threads/TH-4', 'PATCH', { title: 'Again' }, match(1));
    const changes = recordedMockChanges();
    expect(changes.at(-1)?.topics).toEqual(['entity:TH-4', 'collection:threads']);
    expect(changes.at(-1)?.frame).toMatchObject({ ref: 'TH-4', version: 2 });
  });

  it('can be made to fail on demand', async () => {
    mockThreads.failWrites = { status: 503, times: 1 };
    expect((await request('threads/TH-4', 'PATCH', { title: 'x' }, match(1))).status).toBe(503);
    expect((await request('threads/TH-4', 'PATCH', { title: 'x' }, match(1))).status).toBe(200);
  });
});

describe('lifecycle', () => {
  it('suspends, resumes and releases the lease in between', async () => {
    // TH-4's subagent waits for an approval, which would keep the pill on Waiting for you.
    for (const a of mockThreads.threads.get('TH-4')?.approvals ?? []) a.status = 'resolved';
    const suspended = await json<ThreadDto>(await post('threads/TH-4:suspend', {}, match(1)));
    expect(suspended).toMatchObject({ status: 'suspended', pill: 'suspended' });
    expect(
      (await get<BucketDto[]>('threads/pool/buckets')).find((b) => b.label === 'claude-pool-01'),
    ).toMatchObject({ in_use: 0, holders: [] });
    const resuming = await json<ThreadDto>(
      await post('threads/TH-4:resume', {}, match(suspended.version)),
    );
    expect(resuming.status).toBe('resuming');
    expect(advanceMockThread('TH-4')).toBe(true);
    expect((await thread('TH-4')).status).toBe('idle');
  });

  it('queues a resume when no account is free', async () => {
    await post('threads/TH-10:resume', {}, match(1)).then(() => undefined);
    // claude-pool-04 is free, so the first resume gets it; take it again for the next.
    await json<ThreadDto>(await post('threads', { goal: 'take the last one' }));
    const suspended = await json<ThreadDto>(await post('threads/TH-4:suspend', {}, match(1)));
    // Everything is taken but pool-01 is released by the suspend, so the resume re-takes it.
    expect(
      (await json<ThreadDto>(await post('threads/TH-4:resume', {}, match(suspended.version))))
        .status,
    ).toBe('resuming');
  });

  it('answers 409 for a verb the status does not allow and 412 for a stale version', async () => {
    expect((await post('threads/TH-3:suspend', {}, match(1))).status).toBe(409);
    expect((await post('threads/TH-4:resume', {}, match(1))).status).toBe(409);
    expect((await post('threads/TH-4:suspend', {}, match(9))).status).toBe(412);
    expect((await post('threads/TH-4:suspend', {}, key())).status).toBe(428);
  });

  it('finishes with a result; uncommitted changes need force', async () => {
    const dirty = await post('threads/TH-1:finish', { result: 'Merged' }, match(1));
    expect(dirty.status).toBe(409);
    expect(await json<Problem>(dirty)).toMatchObject({ reason: 'uncommitted_changes' });
    const done = await json<ThreadDto>(
      await post('threads/TH-1:finish', { result: 'Merged', force: true }, match(1)),
    );
    expect(done).toMatchObject({ status: 'done', result: 'Merged', pill: 'done' });
    expect(
      (await get<PageDto>('threads?group=finished&limit=200')).items.map((t) => t.key),
    ).toContain('TH-1');
    const clean = await json<ThreadDto>(
      await post('threads/TH-4:finish', { result: 'Shipped' }, match(1)),
    );
    expect(clean.result).toBe('Shipped');
    expect((await post('threads/TH-2:finish', { result: 'x'.repeat(2001) }, match(1))).status).toBe(
      422,
    );
  });

  it('retries a failed thread into a new attempt', async () => {
    const retried = await json<ThreadDto>(await post('threads/TH-7:retry', {}, match(1)));
    expect(retried.status).toBe('provisioning');
    expect(retried.steps.every((s) => s.state === 'pending')).toBe(true);
    expect(retried).toMatchObject({ failure: null });
  });

  it('stops a thread (kill switch) and leaves a system note naming who', async () => {
    const stopped = await json<ThreadDto>(await post('threads/TH-4:stop', {}, match(1)));
    expect(stopped.status).toBe('suspended');
    const events = await get<{ events: EventDto[] }>('threads/TH-4/events?after=0');
    expect(events.events.at(-1)?.data).toMatchObject({
      code: 'stopped',
      text: 'Stopped by Maya Lind',
    });
  });

  it('refuses lifecycle verbs to someone who is not a member of the thread', async () => {
    asTom();
    expect((await post('threads/TH-4:suspend', {}, match(1))).status).toBe(403);
  });

  it('lets a collaborator who is not an admin suspend and resume, but not finish or stop (drives vs manages)', async () => {
    // Tom collaborates on TH-1 (Maya owns it); he is a member, not an organisation admin.
    asTom();
    const suspended = await post('threads/TH-1:suspend', {}, match(1));
    expect(suspended.status).toBe(200);
    const body = await json<ThreadDto>(suspended);
    expect(body.status).toBe('suspended');
    const resumed = await post('threads/TH-1:resume', {}, match(body.version));
    expect(resumed.status).toBe(200);
    const running = await thread('TH-1');
    expect((await post('threads/TH-1:finish', {}, match(running.version))).status).toBe(403);
    expect((await post('threads/TH-1:stop', {}, match(running.version))).status).toBe(403);
  });

  it('interrupts the running turn without ending the thread', async () => {
    expect((await post('threads/TH-1:interrupt', {})).status).toBe(204);
    expect(await thread('TH-1')).toMatchObject({ status: 'idle' });
    const events = await get<{ events: EventDto[] }>('threads/TH-1/events?after=0');
    expect(events.events.at(-1)?.data).toMatchObject({ status: 'interrupted' });
  });

  it('switches the driver and writes a system note', async () => {
    expect(
      (await post('threads/TH-1:switchDriver', { to: 'console', interrupt: true })).status,
    ).toBe(204);
    expect((await thread('TH-1')).driver).toBe('console');
    expect((await post('threads/TH-1:switchDriver', { to: 'nowhere' })).status).toBe(422);
    const events = await get<{ events: EventDto[] }>('threads/TH-1/events?after=0');
    expect(events.events.at(-1)?.data).toMatchObject({ code: 'driver.switched', to: 'console' });
  });
});

describe('handover', () => {
  it('requests, then the new owner accepts and becomes the owner', async () => {
    const requested = await json<ThreadDto>(await post('threads/TH-4:handover', { to: tom }));
    expect(requested.handover).toMatchObject({ phase: 'requested', to_user: tom });
    expect((await post('threads/TH-4:handover', { to: tom })).status).toBe(409);
    expect((await post('threads/TH-4:handoverAccept')).status).toBe(403);
    asTom();
    const accepted = await json<ThreadDto>(await post('threads/TH-4:handoverAccept'));
    expect(accepted.owner_id).toBe(tom);
    expect(accepted.handover).toBeNull();
    expect(accepted.members.find((m) => m.user_id === tom)?.role).toBe('owner');
    expect(accepted.members.find((m) => m.user_id === inesId)?.role).toBe('collaborator');
  });

  it('declines, and the owner can withdraw', async () => {
    await post('threads/TH-4:handover', { to: tom });
    expect((await json<ThreadDto>(await post('threads/TH-4:handoverDecline'))).handover).toBeNull();
    await post('threads/TH-1:handover', { to: tom });
    asTom();
    expect((await json<ThreadDto>(await post('threads/TH-1:handoverDecline'))).handover).toBeNull();
  });

  it('answers 409 no_eligible_seat when the new owner has no seat, and 422 for a bad target', async () => {
    mockThreads.noEligibleSeat.add(tom);
    await post('threads/TH-4:handover', { to: tom });
    asTom();
    const refused = await post('threads/TH-4:handoverAccept');
    expect(refused.status).toBe(409);
    expect(await json<Problem>(refused)).toMatchObject({ reason: 'no_eligible_seat' });
    endMockSession();
    startMockSession(maya);
    expect((await post('threads/TH-4:handover', { to: 'nobody' })).status).toBe(422);
    expect((await post('threads/TH-1:handover', { to: maya })).status).toBe(422);
  });
});

describe('members and context', () => {
  it('adds a viewer (the list comes back), refuses the owner, and removes', async () => {
    const list = await json<{ user_id: string; role: string }[]>(
      await post('threads/TH-4/members', { user_id: tom, role: 'viewer' }),
    );
    expect(list.map((m) => [m.user_id, m.role])).toContainEqual([tom, 'viewer']);
    expect((await get<unknown[]>('threads/TH-4/members')).length).toBe(list.length);
    expect((await post('threads/TH-4/members', { user_id: inesId, role: 'viewer' })).status).toBe(
      409,
    );
    expect((await post('threads/TH-4/members', { user_id: tom, role: 'owner' })).status).toBe(422);
    expect((await request(`threads/TH-4/members/${tom}`, 'DELETE', undefined, key())).status).toBe(
      204,
    );
    expect(
      (await request(`threads/TH-4/members/${inesId}`, 'DELETE', undefined, key())).status,
    ).toBe(409);
  });

  it('lets only the owner or an admin add people', async () => {
    asTom();
    expect((await post('threads/TH-1/members', { user_id: gwenId, role: 'viewer' })).status).toBe(
      403,
    );
  });

  it('adds and removes context refs; an unavailable ref is a 422 on /ref', async () => {
    const entry = await json<{ id: string; entity: { ref: string }; note: string }>(
      await post('threads/TH-4/context', { ref: 'T-205', note: 'Why' }),
    );
    expect(entry).toMatchObject({ entity: { ref: 'T-205' }, note: 'Why' });
    expect((await get<unknown[]>('threads/TH-4/context')).length).toBe(1);
    const bad = await post('threads/TH-4/context', { ref: 'T-99999' });
    expect(bad.status).toBe(422);
    expect((await json<Problem>(bad)).errors?.[0]?.pointer).toBe('/ref');
    expect(
      (await post('threads/TH-4/context', { ref: 'T-205', note: 'x'.repeat(1001) })).status,
    ).toBe(422);
    expect(
      (await request(`threads/TH-4/context/${entry.id}`, 'DELETE', undefined, key())).status,
    ).toBe(204);
    expect((await get<unknown[]>('threads/TH-4/context')).length).toBe(0);
  });
});

describe('events, blobs and messages', () => {
  it('pages the events by after and limit with next_from', async () => {
    const first = await get<{ events: EventDto[]; head: number; next_from?: number | null }>(
      'threads/TH-1/events?after=0&limit=5',
    );
    expect(first.events.map((e) => e.seq)).toEqual([1, 2, 3, 4, 5]);
    expect(first.next_from).toBe(6);
    const rest = await get<{ events: EventDto[]; head: number; next_from?: number | null }>(
      'threads/TH-1/events?after=5&limit=500',
    );
    expect(rest.events[0]?.seq).toBe(6);
    expect(rest.next_from ?? null).toBeNull();
    expect((await request('threads/TH-1/events?after=-1')).status).toBe(400);
  });

  it('serves a blob as text by its id, with or without the blob: prefix', async () => {
    const events = await get<{ events: EventDto[] }>('threads/TH-1/events?after=0');
    const ref = String(
      events.events.find((e) => e.kind === 'tool.completed' && e.data['output_ref'])?.data[
        'output_ref'
      ],
    );
    expect(ref).toMatch(/^blob:/);
    const response = await request(`threads/TH-1/blobs/${ref.replace('blob:', '')}`);
    expect(response.headers.get('Content-Type')).toContain('text/plain');
    expect(await response.text()).toContain('PASS');
    expect((await request(`threads/TH-1/blobs/${ref}`)).status).toBe(200);
    expect((await request('threads/TH-1/blobs/nope')).status).toBe(404);
  });

  it('appends a message.user, answers with the event and starts a turn on an idle thread', async () => {
    const posted = await post('threads/TH-2/messages', { text: 'Yes, write it up.' });
    expect(posted.status).toBe(201);
    const event = await json<{ seq: number; queued: boolean }>(posted);
    expect(event.queued).toBe(false);
    const events = await get<{ events: EventDto[] }>(
      `threads/TH-2/events?after=${String(event.seq - 1)}`,
    );
    expect(events.events[0]).toMatchObject({ kind: 'message.user', origin: 'chat' });
    expect(events.events[0]?.data).toMatchObject({ text: 'Yes, write it up.', by: maya });
    expect(events.events.map((e) => e.kind)).toEqual(['message.user', 'turn.started']);
    expect(await thread('TH-2')).toMatchObject({ status: 'running', waiting_reason: null });
  });

  it('queues a message sent during a turn behind it, and `interrupt` ends the turn first', async () => {
    const queued = await json<EventDto>(
      await post('threads/TH-1/messages', { text: 'Also cap at 10.' }),
    );
    const events = await get<{ events: EventDto[] }>(
      `threads/TH-1/events?after=${String(queued.seq - 1)}`,
    );
    expect(events.events.map((e) => e.kind)).toEqual(['message.user']);
    await post('threads/TH-4/messages', { text: 'Stop that', interrupt: true });
    const interrupted = await get<{ events: EventDto[] }>('threads/TH-4/events?after=0');
    expect(interrupted.events.slice(-3).map((e) => e.kind)).toEqual([
      'turn.completed',
      'message.user',
      'turn.started',
    ]);
  });

  it('validates the text, refuses viewers and a suspended thread', async () => {
    expect((await post('threads/TH-2/messages', { text: '  ' })).status).toBe(422);
    asTom();
    // TH-10 is Tom's own, queued: nobody to talk to yet.
    expect((await post('threads/TH-10/messages', { text: 'hi' })).status).toBe(409);
    // Tom is a viewer of nothing here but a collaborator of TH-1: he can send.
    expect((await post('threads/TH-1/messages', { text: 'hi' })).status).toBe(201);
    endMockSession();
    startMockSession(inesId);
    expect((await post('threads/TH-6/messages', { text: 'hi' })).status).toBe(403);
  });

  it('lets only the owner and collaborators talk, as the backend does (an admin who is not a member cannot)', async () => {
    // Maya is an administrator, not a member of TH-3 (Tom's).
    expect((await post('threads/TH-3/messages', { text: 'hi' })).status).toBe(403);
    expect((await post('threads/TH-3:switchDriver', { to: 'console' })).status).toBe(403);
    expect(
      (
        await post('threads/TH-3/approvals/00000000-0000-7000-8000-000000000001:resolve', {
          decision: 'approve',
        })
      ).status,
    ).toBe(403);
    expect((await post('threads/TH-3:interrupt', {})).status).toBe(403);
  });

  it('plays a scripted agent turn: a tool card, deltas, the message, turn.completed', async () => {
    const sent = await json<{ seq: number }>(await post('threads/TH-2/messages', { text: 'Go' }));
    playMockTurn('TH-2');
    const events = await get<{ events: EventDto[] }>(
      `threads/TH-2/events?after=${String(sent.seq - 1)}`,
    );
    expect(events.events.map((e) => e.kind)).toEqual([
      'message.user',
      'turn.started',
      'tool.started',
      'tool.completed',
      'message.agent',
      'turn.completed',
    ]);
    expect(await thread('TH-2')).toMatchObject({ status: 'idle', waiting_reason: 'reply' });
  });

  it('completes an open turn at once for tests', async () => {
    completeMockTurn('TH-1');
    expect(await thread('TH-1')).toMatchObject({ status: 'idle' });
  });
});

describe('approvals', () => {
  it('resolves a pending approval, appends approval.resolved and wakes the agent', async () => {
    const view = await json<{ id: string; status: string; decision: string; decided_by: string }>(
      await post('threads/TH-6/approvals/ap-2:resolve', { decision: 'deny', message: 'Not yet' }),
    );
    expect(view).toMatchObject({ status: 'resolved', decision: 'deny', decided_by: maya });
    const events = await get<{ events: EventDto[] }>('threads/TH-6/events?after=0');
    const resolved = events.events.filter((e) => e.kind === 'approval.resolved');
    expect(resolved.at(-1)?.data).toMatchObject({
      approval_id: 'ap-2',
      decision: 'deny',
      message: 'Not yet',
    });
    expect(await thread('TH-6')).toMatchObject({ status: 'running' });
    expect((await post('threads/TH-6/approvals/ap-2:resolve', { decision: 'deny' })).status).toBe(
      409,
    );
  });

  it('validates the decision and refuses viewers', async () => {
    expect((await post('threads/TH-6/approvals/ap-2:resolve', { decision: 'maybe' })).status).toBe(
      422,
    );
    expect((await post('threads/TH-6/approvals/ap-9:resolve', { decision: 'deny' })).status).toBe(
      404,
    );
    endMockSession();
    startMockSession(inesId);
    expect((await post('threads/TH-6/approvals/ap-2:resolve', { decision: 'deny' })).status).toBe(
      403,
    );
  });
});

describe('plan first (TC5)', () => {
  type View = { id: string; kind: string; status: string; decision: string | null };
  const planOf = async (k: string) =>
    (await get<View[]>(`threads/${k}/approvals`)).find((a) => a.kind === 'plan');

  it('a message with plan yields a pending plan approval and keeps the turn open', async () => {
    expect(
      (await post('threads/TH-6/messages', { text: 'Fix the docs links', plan: true })).status,
    ).toBe(201);
    const view = await planOf('TH-6');
    expect(view).toMatchObject({ kind: 'plan', status: 'pending' });
    const events = await get<{ events: EventDto[] }>('threads/TH-6/events?after=0');
    const asked = events.events.filter((e) => e.kind === 'approval.requested').at(-1);
    expect(asked?.data).toMatchObject({ kind: 'plan', approval_id: view?.id });
    expect((asked?.data as { details: { plan_md: string } }).details.plan_md).toContain(
      'Fix the docs links',
    );
    expect(await thread('TH-6')).toMatchObject({ status: 'running' });
  });

  it('a reply while the plan is pending resolves it as deny with the text', async () => {
    await post('threads/TH-6/messages', { text: 'Fix the docs links', plan: true });
    const before = await get<{ events: EventDto[] }>('threads/TH-6/events?after=0');
    const turns = before.events.filter((e) => e.kind === 'turn.started').length;
    await post('threads/TH-6/messages', { text: 'Also cover the FAQ' });
    expect(await planOf('TH-6')).toMatchObject({ status: 'resolved', decision: 'deny' });
    const events = await get<{ events: EventDto[] }>('threads/TH-6/events?after=0');
    expect(events.events.filter((e) => e.kind === 'approval.resolved').at(-1)?.data).toMatchObject({
      decision: 'deny',
      message: 'Also cover the FAQ',
    });
    // The server's order: the message is stored, then the driver resolves the plan with it, naming
    // no person.
    expect(events.events.slice(-2).map((e) => e.kind)).toEqual([
      'message.user',
      'approval.resolved',
    ]);
    expect(events.events.at(-1)?.data).not.toHaveProperty('by');
    expect(events.events.filter((e) => e.kind === 'turn.started')).toHaveLength(turns);
  });

  it('refuses allow_thread on a plan', async () => {
    await post('threads/TH-6/messages', { text: 'Fix the docs links', plan: true });
    const view = await planOf('TH-6');
    expect(
      (await post(`threads/TH-6/approvals/${view?.id ?? ''}:resolve`, { decision: 'allow_thread' }))
        .status,
    ).toBe(422);
  });
});

describe('presence and pull requests', () => {
  it('records presence and answers 204', async () => {
    expect((await post('threads/TH-4:presence', { kind: 'input' })).status).toBe(204);
    expect(mockThreads.presence).toMatchObject([{ key: 'TH-4', userId: maya }]);
  });

  it('lists and links pull requests', async () => {
    expect((await get<unknown[]>('threads/TH-1/prs')).length).toBe(1);
    const pr = await json<{ number: number; state: string }>(
      await post('threads/TH-1/prs', {
        repo: 'acme-app',
        number: 77,
        url: 'https://github.example/acme/acme-app/pull/77',
      }),
    );
    expect(pr).toMatchObject({ number: 77, state: 'open' });
    expect(
      (await post('threads/TH-1/prs', { repo: 'nope', number: 1, url: 'https://x.example/1' }))
        .status,
    ).toBe(422);
  });
});

describe('account pool', () => {
  it('lists the mockup accounts with holders and meters', async () => {
    const buckets = await get<BucketDto[]>('threads/pool/buckets');
    expect(buckets.map((b) => b.label)).toEqual([
      'claude-pool-01',
      'claude-pool-02',
      'claude-pool-03',
      'claude-pool-04',
      'codex-pool-01',
      'codex-pool-02',
      'anthropic-api-01',
    ]);
    const byLabel = Object.fromEntries(buckets.map((b) => [b.label, b]));
    expect(byLabel['claude-pool-01']).toMatchObject({ holders: [{ ref: 'TH-4' }], in_use: 1 });
    expect(byLabel['claude-pool-02']?.holders.map((h) => h.ref)).toEqual(['TH-1', 'TH-6']);
    expect(byLabel['claude-pool-03']).toMatchObject({ status: 'cooling' });
    expect(byLabel['claude-pool-03']?.cooling_until).not.toBeNull();
    expect(byLabel['claude-pool-04']).toMatchObject({ in_use: 0, holders: [] });
    expect(byLabel['codex-pool-01']?.holders[0]?.ref).toBe('TH-2');
  });

  it('shows the credential fingerprint to admins only', async () => {
    expect((await get<BucketDto[]>('threads/pool/buckets'))[0]?.credential?.fingerprint).toMatch(
      /^sha256:/,
    );
    asTom();
    expect((await get<BucketDto[]>('threads/pool/buckets'))[0]?.credential).toBeNull();
  });

  it('summarises accounts: 3 of 7 busy, 3 free, 1 cooling', async () => {
    expect(await get('threads/pool/summary')).toEqual({
      busy: 3,
      total: 7,
      unit: 'accounts',
      free: 3,
      cooling: 1,
    });
  });

  it('creates a bucket (admin only), refusing a duplicate label and a missing holder', async () => {
    const created = await json<BucketDto>(
      await post('threads/pool/buckets', {
        label: 'claude-pool-05',
        provider: 'anthropic',
        sharing: 'pooled',
        slots: 2,
      }),
    );
    expect(created).toMatchObject({ label: 'claude-pool-05', slots: 2, credential: null });
    expect(
      (
        await post('threads/pool/buckets', {
          label: 'claude-pool-05',
          provider: 'anthropic',
          sharing: 'pooled',
        })
      ).status,
    ).toBe(409);
    const personal = await post('threads/pool/buckets', {
      label: 'maya-seat',
      provider: 'anthropic',
      sharing: 'personal',
    });
    expect(personal.status).toBe(422);
    expect((await json<Problem>(personal)).errors?.[0]?.pointer).toBe('/holder_id');
    asTom();
    expect(
      (
        await post('threads/pool/buckets', {
          label: 'tom-seat',
          provider: 'anthropic',
          sharing: 'pooled',
        })
      ).status,
    ).toBe(403);
  });

  it('creates a bucket with an inline credential and reads the plan and email from it', async () => {
    const created = await json<BucketDto>(
      await post('threads/pool/buckets', {
        provider: 'anthropic',
        sharing: 'pooled',
        credential: {
          credential_type: 'claude_oauth_token',
          secret: '{"claudeAiOauth":{"email":"alice@acme.example","accessToken":"t"}}',
        },
      }),
    );
    expect(created).toMatchObject({
      label: 'Claude Max · alice@acme.example',
      plan: 'Claude Max',
      plan_source: 'credential',
      account_email: 'alice@acme.example',
    });
    expect(created.credential?.fingerprint).toBeTruthy();
    const manual = await json<BucketDto>(
      await post('threads/pool/buckets', {
        provider: 'openai',
        sharing: 'pooled',
        plan: 'ChatGPT Team',
        credential: { credential_type: 'codex_auth_json', secret: '{}' },
      }),
    );
    expect(manual).toMatchObject({
      label: 'Codex seat 3',
      plan: 'ChatGPT Team',
      plan_source: 'manual',
      account_email: null,
    });
  });

  it('warns when a rotated credential belongs to another account', async () => {
    const bucket = (await get<BucketDto[]>('threads/pool/buckets'))[3] as BucketDto;
    expect(bucket.account_email).toBeTruthy();
    const response = await json<BucketDto>(
      await post(`threads/pool/buckets/${bucket.id}/credential`, {
        credential_type: 'claude_oauth_token',
        secret: '{"email":"someone.else@acme.example"}',
      }),
    );
    expect(response.account_warning).toContain('someone.else@acme.example');
    const next = (await get<BucketDto[]>('threads/pool/buckets'))[3] as BucketDto;
    expect(next.account_email).toBe('someone.else@acme.example');
    expect(next.account_warning ?? null).toBeNull();
  });

  it('updates slots with If-Match, 412 when stale', async () => {
    const bucket = (await get<BucketDto[]>('threads/pool/buckets'))[3] as BucketDto;
    const stale = await request(
      `threads/pool/buckets/${bucket.id}`,
      'PATCH',
      { slots: 3 },
      match(5),
    );
    expect(stale.status).toBe(412);
    const ok = await json<BucketDto>(
      await request(
        `threads/pool/buckets/${bucket.id}`,
        'PATCH',
        { slots: 3 },
        match(bucket.version),
      ),
    );
    expect(ok).toMatchObject({ slots: 3, version: 2 });
    expect(
      (await request(`threads/pool/buckets/${bucket.id}`, 'PATCH', { slots: 99 }, match(2))).status,
    ).toBe(422);
  });

  it('sets a credential write-only: the secret is never echoed, the fingerprint changes', async () => {
    const bucket = (await get<BucketDto[]>('threads/pool/buckets'))[3] as BucketDto;
    const before = bucket.credential?.fingerprint;
    const response = await post(`threads/pool/buckets/${bucket.id}/credential`, {
      credential_type: 'claude_oauth_token',
      secret: 'sk-ant-very-secret-token',
    });
    const text = await response.text();
    // 200 with the PoolBucket and its ETag, as the OpenAPI and the real server answer (AG6d).
    expect(response.status).toBe(200);
    expect(response.headers.get('ETag')).toMatch(/^"\d+"$/);
    expect(text).not.toContain('very-secret');
    expect((JSON.parse(text) as BucketDto).credential?.fingerprint).not.toBe(before);
    expect(
      (
        await post(`threads/pool/buckets/${bucket.id}/credential`, {
          credential_type: 'codex_auth_json',
          secret: 'x',
        })
      ).status,
    ).toBe(422);
    mockThreads.seatStoreConfigured = false;
    const unconfigured = await post(`threads/pool/buckets/${bucket.id}/credential`, {
      credential_type: 'claude_oauth_token',
      secret: 'x',
    });
    expect(unconfigured.status).toBe(503);
    expect(await json<Problem>(unconfigured)).toMatchObject({ reason: 'seat_store_unconfigured' });
  });

  it('disables, enables, drains and checks; only admins may', async () => {
    const id = ((await get<BucketDto[]>('threads/pool/buckets'))[3] as BucketDto).id;
    expect((await json<BucketDto>(await post(`threads/pool/buckets/${id}:disable`))).status).toBe(
      'disabled',
    );
    expect((await get<{ free: number }>('threads/pool/summary')).free).toBe(2);
    expect((await json<BucketDto>(await post(`threads/pool/buckets/${id}:enable`))).status).toBe(
      'ok',
    );
    expect((await json<BucketDto>(await post(`threads/pool/buckets/${id}:drain`))).status).toBe(
      'draining',
    );
    expect((await post(`threads/pool/buckets/${id}:check`)).status).toBe(200);
    asTom();
    expect((await post(`threads/pool/buckets/${id}:disable`)).status).toBe(403);
  });

  it('records pooled acceptance for admins; step-up is demanded when the toggle says so', async () => {
    mockThreads.acceptances.length = 0;
    mockState.stepUpRequired = true;
    const refused = await post('threads/pool/pooled-acceptance', { note: 'ok' });
    expect(refused.status).toBe(403);
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
    mockState.stepUpRequired = false;
    expect(
      (await post('threads/pool/pooled-acceptance', { note: 'ok', reference: 'N-9' })).status,
    ).toBe(201);
    expect((await get<unknown[]>('threads/pool/pooled-acceptance')).length).toBe(1);
    asTom();
    expect((await post('threads/pool/pooled-acceptance', {})).status).toBe(403);
  });
});

describe('options (the start dialog)', () => {
  interface OptionsDto {
    agents: {
      agent: string;
      models: string[];
      autonomy: string[];
      disabled_reason: string | null;
      default_model: string;
      models_version?: string | null;
      unavailable?: { code: string; reason: string; detail: string; href?: string | null } | null;
      host?: {
        unavailable?: { code: string; reason: string; detail: string; href?: string | null } | null;
        default_model: string;
        models: string[];
        model_options: { id: string; label: string }[];
        models_listed_at?: string | null;
      } | null;
      model_options?: {
        id: string;
        label: string;
        default_effort: string | null;
        fast: boolean;
        context_window: number | null;
        unavailable_reason?: string | null;
      }[];
    }[];
    sizes: { size: string; label: string; default: boolean; disabled_reason: string | null }[];
    default_agent: string;
    projects: { id: string; name: string; description: string; repos: { repo: string }[] }[];
    image_channels: string[];
    capacity: Record<
      string,
      {
        bucket: string | null;
        would_queue: boolean;
        message: string;
        weekly_pct: number | null;
        reason: string | null;
      }
    >;
  }

  it('lists the runners in every state, the instance default and the project defaults (OV4e)', async () => {
    const options = await get<{
      runners: { name: string; state: string }[];
      default_runner: { name: string; state: string; allowed: boolean } | null;
      projects: { name: string; default_runner: { name: string } | null }[];
    }>('threads/options');
    expect(options.runners.map((r) => [r.name, r.state])).toEqual([
      ['lab-docker', 'online'],
      ['k8s-prod', 'online'],
      ['mac-mini', 'full'],
      ['build-box', 'offline'],
      ['spare-vm', 'never_seen'],
      ['edge-arm', 'draining'],
    ]);
    expect(options.default_runner).toEqual({ name: 'lab-docker', state: 'online', allowed: true });
    const defaultOf = (name: string) =>
      options.projects.find((p) => p.name === name)?.default_runner?.name ?? null;
    expect(defaultOf('Acme')).toBeNull();
    expect(defaultOf('Website')).toBe('k8s-prod');
  });

  it('refuses a runner the person may not name or that is draining (OV4e)', async () => {
    expect((await post('threads', { runner: 'nowhere' })).status).toBe(422);
    expect((await post('threads', { runner: 'edge-arm' })).status).toBe(422);
    expect((await post('threads', { runner: 'k8s-prod' })).status).toBe(201);
  });

  it('starts a thread queued on a full runner, with the runner it waits for (OV4e)', async () => {
    const response = await post('threads', { runner: 'mac-mini' });
    expect(response.status).toBe(201);
    const t = await json<ThreadDto>(response);
    expect(t.status).toBe('queued');
    expect(t.queue_reason).toBe('runner_busy');
    expect(t.queue_runner).toMatchObject({
      name: 'mac-mini',
      state: 'full',
      running: 2,
      max_running: 2,
    });
    expect(t.sandbox).toBeNull();
    // A later tick does not give it a lease: it waits for the runner, not for an account.
    expect(advanceMockThread(t.key)).toBe(false);
    expect((await get<ThreadDto>(`threads/${t.key}`)).status).toBe('queued');
  });

  it('starts a thread queued on an offline or never connected runner (OV4e)', async () => {
    const offline = await json<ThreadDto>(await post('threads', { runner: 'build-box' }));
    expect(offline.status).toBe('queued');
    expect(offline.queue_reason).toBe('runner_offline');
    expect(offline.queue_runner).toMatchObject({ name: 'build-box', state: 'offline' });
    const never = await json<ThreadDto>(await post('threads', { runner: 'spare-vm' }));
    expect(never.queue_reason).toBe('runner_offline');
    expect(never.queue_runner).toMatchObject({ name: 'spare-vm', state: 'never_seen' });
  });

  it('waits on a full default runner when no runner is named (OV4e)', async () => {
    const full = mockThreads.runnerChoice.runners.find((r) => r.name === 'lab-docker');
    if (!full) throw new Error('fixture lab-docker');
    full.state = 'full';
    full.running = 4;
    mockThreads.runnerChoice.instanceDefault = { name: 'lab-docker', state: 'full', allowed: true };
    const t = await json<ThreadDto>(await post('threads', {}));
    expect(t.queue_reason).toBe('runner_busy');
    expect(t.queue_runner).toMatchObject({ name: 'lab-docker', state: 'full' });
  });

  it('does not queue a thread on an online runner for the runner (OV4e)', async () => {
    const named = await json<ThreadDto>(await post('threads', { runner: 'k8s-prod' }));
    expect(named.queue_reason ?? null).toBeNull();
    expect(named.queue_runner ?? null).toBeNull();
    expect(named.status).toBe('provisioning');
    // The second thread may queue for an account (no free seat), but never for a runner.
    const byDefault = await json<ThreadDto>(await post('threads', {}));
    expect(byDefault.queue_reason ?? null).toBeNull();
    expect(byDefault.queue_runner ?? null).toBeNull();
  });

  it('offers Claude with the models it lists, and Codex last with the reason while it is off', async () => {
    mockThreads.codexEnabled = false;
    const options = await get<OptionsDto>('threads/options');
    expect(options.agents.map((a) => a.agent)).toEqual(['claude', 'opencode', 'codex']);
    expect(options.agents[0]).toMatchObject({
      agent: 'claude',
      default_model: 'claude-opus-5-5',
      models: ['claude-opus-5-5', 'claude-fable-5-1', 'claude-sonnet-5-5', 'claude-haiku-5-5'],
      autonomy: ['autonomous', 'ask', 'auto'],
      disabled_reason: null,
      models_version: '2.1.304',
    });
    // Claude Code names no default effort and no context window; only Opus 5.5 has fast mode.
    expect(
      options.agents[0]?.model_options?.map((m) => [m.id, m.label, m.default_effort, m.fast]),
    ).toEqual([
      ['claude-opus-5-5', 'Opus 5.5', null, true],
      ['claude-fable-5-1', 'Fable 5.1', null, false],
      ['claude-sonnet-5-5', 'Sonnet 5.5', null, false],
      ['claude-haiku-5-5', 'Haiku 5.5', null, false],
    ]);
    const codex = options.agents.find((a) => a.agent === 'codex');
    expect(codex?.model_options?.map((m) => m.label)).toEqual([
      'GPT-6.1-Sol',
      'GPT-6-Astra',
      'GPT-6-Sol',
      'GPT-6-Luna',
      'GPT-5.6-Sol',
      'GPT-5.6-Terra',
      'GPT-5.6-Luna',
      'GPT-5.5',
    ]);
    expect(codex?.model_options?.[0]).toMatchObject({
      id: 'gpt-6.1-sol',
      default_effort: 'low',
      fast: false,
      context_window: null,
    });
    expect(codex).toMatchObject({
      agent: 'codex',
      disabled_reason: 'An administrator has turned Codex off.',
      unavailable: {
        code: 'not_enabled',
        reason: 'Not enabled',
        detail: 'An administrator has turned Codex off.',
        href: '/admin/threads.settings',
      },
      autonomy: ['autonomous'],
    });
    mockThreads.codexEnabled = true;
    const on = await get<OptionsDto>('threads/options');
    expect(on.agents.map((a) => a.agent)).toEqual(['claude', 'codex', 'opencode']);
    expect(on.agents[1]?.disabled_reason).toBeNull();
    expect(on.agents[1]?.unavailable ?? null).toBeNull();
  });

  it('offers the four sizes with labels, 4 vCPU · 16 GB by default and the largest to admins', async () => {
    const options = await get<OptionsDto>('threads/options');
    expect(options.sizes.map((s) => s.label)).toEqual([
      '2 vCPU · 8 GB',
      '4 vCPU · 16 GB',
      '8 vCPU · 32 GB',
      '16 vCPU · 64 GB',
    ]);
    expect(options.sizes.find((s) => s.default)?.size).toBe('4x16');
    expect(options.sizes[3]?.disabled_reason).toBeNull();
    asTom();
    expect((await get<OptionsDto>('threads/options')).sizes[3]?.disabled_reason).toMatch(/admin/i);
  });

  it('offers the live projects with their repos, no sources and no repo list', async () => {
    const options = await get<OptionsDto>('threads/options');
    expect(options.projects.map((p) => [p.name, p.repos.map((r) => r.repo)])).toEqual([
      ['Acme', ['acme-app']],
      ['Website', ['acme-website', 'acme-promo']],
    ]);
    expect(options).not.toHaveProperty('sources');
    expect(options).not.toHaveProperty('repos');
    expect(options.image_channels).toEqual(['stable', 'canary']);
  });

  it('offers the admin default agent, never one that is not enabled', async () => {
    mockThreads.codexEnabled = false;
    const setting = mockState.system.settings.find((s) => s.key === 'threads.default_agent');
    if (setting) setting.effective = 'codex';
    expect((await get<OptionsDto>('threads/options')).default_agent).toBe('claude');
    mockThreads.codexEnabled = true;
    expect((await get<OptionsDto>('threads/options')).default_agent).toBe('codex');
  });

  it('says why a busy agent would queue (capacity[agent].reason)', async () => {
    for (const b of mockThreads.buckets.values())
      if (b.label.startsWith('claude')) b.status = 'disabled';
    expect((await get<OptionsDto>('threads/options')).capacity['claude']?.reason).toBe('capacity');
    mockThreads.queueReason = 'no_free_seat';
    expect((await get<OptionsDto>('threads/options')).capacity['claude']?.reason).toBe(
      'no_free_seat',
    );
  });

  it('previews a disabled agent as would_queue with the server message (options.rs)', async () => {
    mockThreads.codexEnabled = false;
    const options = await get<OptionsDto>('threads/options');
    expect(options.capacity['codex']).toMatchObject({
      would_queue: true,
      message: 'Codex is not available.',
    });
    expect(options.capacity['claude']?.message).toBe('Starts now.');
  });

  it('previews capacity per agent: starts now, and a queue message when none is free', async () => {
    mockThreads.codexEnabled = true;
    const options = await get<OptionsDto>('threads/options');
    // No pool detail reaches the dialog (ADR-0054): only whether it starts now.
    expect(options.capacity['claude']).toEqual({
      would_queue: false,
      message: 'Starts now.',
      reason: null,
    });
    expect(options.capacity['codex']).toMatchObject({ would_queue: false });
    // OpenCode's Anthropic API key is out of use here, so Codex is the only free agent.
    for (const b of mockThreads.buckets.values())
      if (b.provider === 'anthropic_api') b.status = 'disabled';
    await post('threads', { goal: 'take the last claude seat' });
    const busy = await get<OptionsDto>('threads/options');
    expect(busy.capacity['claude']).toMatchObject({ would_queue: true });
    // Codex is enabled and the only free agent, so the server names both (options.rs).
    expect(busy.capacity['claude']?.message).toBe('Claude capacity is busy (Codex is free)');
  });
});

describe('OpenCode (ADR-0118 OS5c-1)', () => {
  interface AgentDto {
    agent: string;
    label: string;
    autonomy: string[];
    default_model: string;
    model_options: { id: string; efforts: string[]; capacity?: { would_queue: boolean } | null }[];
  }

  it('offers OpenCode with models of two vendors, full access only, a line per model', async () => {
    const options = await get<{ agents: AgentDto[]; capacity: Record<string, unknown> }>(
      'threads/options',
    );
    const opencode = options.agents.find((a) => a.agent === 'opencode');
    expect(opencode).toMatchObject({
      label: 'OpenCode',
      autonomy: ['autonomous'],
      default_model: 'anthropic/claude-opus-5-5',
    });
    expect(opencode?.model_options.map((m) => m.id)).toEqual([
      'anthropic/claude-opus-5-5',
      'anthropic/claude-sonnet-5-5',
      'anthropic/claude-haiku-5-5',
      'anthropic/claude-fable-5-1',
      'openai/gpt-6.1-sol',
      'openai/gpt-6-astra',
    ]);
    expect(opencode?.model_options[0]?.efforts).toEqual(['low', 'medium', 'high', 'xhigh', 'max']);
    // The fixtures hold an Anthropic API key and no OpenAI one.
    const gpt = opencode?.model_options.find((m) => m.id === 'openai/gpt-6.1-sol');
    expect(opencode?.model_options[0]?.capacity?.would_queue).toBe(false);
    expect(gpt?.capacity?.would_queue).toBe(true);
    expect(options.capacity['opencode']).toMatchObject({ would_queue: false });
  });

  it('starts an OpenCode thread on an API key, and refuses ask', async () => {
    const created = await post('threads', {
      goal: 'fix the flaky retry',
      agent: 'opencode',
      model: 'anthropic/claude-sonnet-5-5',
    });
    expect(created.status).toBe(201);
    expect(await json<Record<string, unknown>>(created)).toMatchObject({
      agent: 'opencode',
      model: 'anthropic/claude-sonnet-5-5',
    });
    const ask = await post('threads', { goal: 'ask me', agent: 'opencode', autonomy: 'ask' });
    expect(ask.status).toBe(422);
  });

  it("keeps a thread's model with its vendor: a change to the other vendor is refused", async () => {
    const created = await json<{ key: string; version: number }>(
      await post('threads', { goal: 'vendors', agent: 'opencode' }),
    );
    const across = await request(
      `threads/${created.key}`,
      'PATCH',
      { model: 'openai/gpt-6.1-sol' },
      match(created.version),
    );
    expect(across.status).toBe(422);
    expect((await json<{ errors?: { message?: string }[] }>(across)).errors?.[0]?.message).toMatch(
      /cannot switch between Anthropic and OpenAI models/,
    );
    const same = await request(
      `threads/${created.key}`,
      'PATCH',
      { model: 'anthropic/claude-sonnet-5-5' },
      match(created.version),
    );
    expect(same.status).toBe(200);
  });

  it('adds an API-key account with its credential type, no email and the API key plan', async () => {
    const made = await post('threads/pool/buckets', {
      provider: 'openai_api',
      sharing: 'pooled',
      credential: { credential_type: 'openai_api_key', secret: 'sk-proj-example-key-0001' },
    });
    expect(made.status).toBe(201);
    expect(await json<Record<string, unknown>>(made)).toMatchObject({
      provider: 'openai_api',
      plan: 'API key',
      account_email: null,
      label: 'OpenAI API key 1',
    });
    const wrong = await post('threads/pool/buckets', {
      provider: 'anthropic_api',
      sharing: 'pooled',
      credential: { credential_type: 'claude_oauth_token', secret: 'sk-ant-api03-example' },
    });
    expect(wrong.status).toBe(422);
  });
});

describe('who can use each agent (OS5b-1)', () => {
  interface Unavailable {
    code: string;
    reason: string;
    detail: string;
    href?: string | null;
  }
  interface AgentDto {
    agent: string;
    default_model: string;
    disabled_reason: string | null;
    unavailable?: Unavailable | null;
    models: string[];
    model_options: { id: string; label: string; unavailable_reason?: string | null }[];
    host?: {
      unavailable?: Unavailable | null;
      check?: string;
      default_model: string;
      models: string[];
      model_options: { id: string; label: string; unavailable_reason?: string | null }[];
      models_listed_at?: string | null;
    } | null;
  }
  interface Options {
    agents: AgentDto[];
    default_agent: string;
  }
  const options = () => get<Options>('threads/options');
  const agentOf = (o: Options, agent: string) => o.agents.find((a) => a.agent === agent);
  const keepOnly = (providers: string[]): void => {
    for (const [id, b] of mockThreads.buckets)
      if (!providers.includes(b.provider)) mockThreads.buckets.delete(id);
  };
  const setDefault = (agent: string): void => {
    const setting = mockState.system.settings.find((s) => s.key === 'threads.default_agent');
    if (setting) setting.effective = agent;
  };
  const addLocalRunner = (): void => {
    mockThreads.runnerChoice.runners.push({
      name: 'managed-local',
      kind: 'host',
      state: 'online',
      running: 0,
      max_running: 4,
      local: true,
      guest_capabilities: ['start_from_v1'],
    });
  };

  it("the owner's case: only a ChatGPT account makes Codex the default and Claude Code last", async () => {
    seedMockOnlyCodex();
    const o = await options();
    expect(o.agents.map((a) => a.agent)).toEqual(['codex', 'claude', 'opencode']);
    expect(o.default_agent).toBe('codex');
    expect(agentOf(o, 'codex')?.unavailable ?? null).toBeNull();
    expect(agentOf(o, 'claude')).toMatchObject({
      unavailable: {
        code: 'not_connected',
        reason: 'Not connected',
        detail: 'Connect a Claude account in AI accounts.',
        href: '/admin/threads.pool',
      },
      disabled_reason: 'Connect a Claude account in AI accounts.',
    });
    // Viewer data never removes a model.
    expect(agentOf(o, 'claude')?.model_options).toHaveLength(4);
    asTom();
    const member = agentOf(await options(), 'claude')?.unavailable;
    expect(member).toMatchObject({
      code: 'not_connected',
      detail: 'Ask an administrator to connect a Claude account.',
    });
    expect(member?.href ?? null).toBeNull();
  });

  it("keeps the admin's default when it can be used, else the first usable agent", async () => {
    keepOnly(['anthropic']);
    setDefault('codex');
    expect((await options()).default_agent).toBe('claude');
    mockThreads.buckets.clear();
    // Nothing can be used: the admin's default stands, and the picker says why.
    expect((await options()).default_agent).toBe('codex');
  });

  it('says the sign-in expired when only refused accounts remain, and counts cooling ones', async () => {
    for (const b of mockThreads.buckets.values())
      if (b.provider === 'anthropic') b.status = 'unhealthy';
    expect(agentOf(await options(), 'claude')?.unavailable).toMatchObject({
      code: 'sign_in_expired',
      reason: 'Sign-in expired',
      href: '/admin/threads.pool',
    });
    for (const b of mockThreads.buckets.values())
      if (b.provider === 'anthropic') b.status = 'cooling';
    expect(agentOf(await options(), 'claude')?.unavailable ?? null).toBeNull();
  });

  it('marks the OpenCode models of a vendor without a key, and defaults to a connected one', async () => {
    const anthropicOnly = agentOf(await options(), 'opencode');
    expect(anthropicOnly?.default_model).toBe('anthropic/claude-opus-5-5');
    expect(anthropicOnly?.model_options.map((m) => [m.id, m.unavailable_reason ?? null])).toEqual([
      ['anthropic/claude-opus-5-5', null],
      ['anthropic/claude-sonnet-5-5', null],
      ['anthropic/claude-haiku-5-5', null],
      ['anthropic/claude-fable-5-1', null],
      ['openai/gpt-6.1-sol', 'No OpenAI API key is connected.'],
      ['openai/gpt-6-astra', 'No OpenAI API key is connected.'],
    ]);
    // Only an OpenAI key: an OpenAI model, never one that would wait for a key.
    const key = [...mockThreads.buckets.values()].find((b) => b.provider === 'anthropic_api');
    if (key) key.provider = 'openai_api';
    expect(agentOf(await options(), 'opencode')?.default_model).toBe('openai/gpt-6.1-sol');
  });

  it('lists the host runner only on this computer: CLI not found there, the image elsewhere', async () => {
    expect(agentOf(await options(), 'claude')?.host ?? null).toBeNull();
    addLocalRunner();
    mockThreads.hostCatalog.claude = 'missing';
    mockThreads.hostCatalog.codex = {
      default_model: 'gpt-6.2-sol',
      model_options: [
        {
          id: 'gpt-6.2-sol',
          label: 'GPT-6.2-Sol',
          efforts: ['low', 'medium'],
          default_effort: 'low',
          fast: false,
          plan_mode: false,
          context_window: null,
        },
      ],
    };
    const o = await options();
    const claude = agentOf(o, 'claude');
    expect(claude?.unavailable ?? null).toBeNull();
    expect(claude?.host?.unavailable).toMatchObject({
      code: 'cli_not_found',
      reason: 'CLI not found',
      href: '/admin/threads.runners',
    });
    expect(o.default_agent).toBe('claude');
    const codex = agentOf(o, 'codex');
    expect(codex?.host).toMatchObject({ default_model: 'gpt-6.2-sol', models: ['gpt-6.2-sol'] });
    // A host listing never changes the image catalog.
    expect(codex?.default_model).toBe('gpt-6.1-sol');
    expect(codex?.model_options).toHaveLength(8);
    // OpenCode was never listed on this computer: no host entry, the image catalog applies.
    expect(agentOf(o, 'opencode')?.host ?? null).toBeNull();
  });

  it("offers OpenCode's local models on this computer without a key, and checks them when asked (OS5d-1)", async () => {
    seedMockLocalModels();
    const o = await options();
    const opencode = agentOf(o, 'opencode');
    expect(opencode?.unavailable?.code).toBe('not_connected');
    expect(opencode?.host).toMatchObject({
      unavailable: null,
      check: 'done',
      default_model: 'ollama/qwen3.8:27b',
    });
    const reasons = (opencode?.host?.model_options ?? []).map((m) => [
      m.id,
      m.unavailable_reason ?? null,
    ]);
    expect(reasons).toContainEqual(['ollama/qwen4:latest', null]);
    expect(reasons).toContainEqual([
      'anthropic/claude-opus-5-5',
      'No Anthropic API key is connected.',
    ]);
    expect(opencode?.models).not.toContain('ollama/qwen4:latest');
    const hostCheck = async (query: string) =>
      agentOf(await get<Options>(`threads/options${query}`), 'opencode')?.host?.check;
    expect(await hostCheck('?check=opencode')).toBe('running');
    expect(await hostCheck('')).toBe('done');
    mockThreads.hostCheckFails = true;
    expect(await hostCheck('?check=opencode')).toBe('running');
    expect(await hostCheck('')).toBe('failed');
  });

  it('starts a local model on this computer without a key and refuses it elsewhere (OS5d-1)', async () => {
    seedMockLocalModels();
    const body = { goal: 'x', agent: 'opencode', model: 'ollama/qwen4:latest' };
    const here = await post('threads', { ...body, runner: 'managed-local' });
    expect(here.status).toBe(201);
    expect((await json<ThreadDto>(here)).queue_reason ?? null).toBeNull();
    expect((await post('threads', { ...body, runner: 'lab-docker' })).status).toBe(422);
  });

  it('refuses a thread on an agent the creator has no account of, and creates nothing', async () => {
    seedMockOnlyCodex();
    const before = mockThreads.threads.size;
    const refused = await post('threads', { goal: 'x', agent: 'claude' });
    expect(refused.status).toBe(422);
    const problem = await json<{ errors?: { pointer: string; code: string; message: string }[] }>(
      refused,
    );
    expect(problem.errors?.[0]).toMatchObject({
      pointer: '/agent',
      code: 'not_connected',
      message: 'Connect a Claude account in AI accounts.',
    });
    expect(mockThreads.threads.size).toBe(before);
    // With no agent named, the default is the connected one.
    const created = await json<ThreadDto>(await post('threads', { goal: 'x' }));
    expect(created.agent).toBe('codex');
  });

  it('still queues a thread whose accounts are only cooling', async () => {
    for (const b of mockThreads.buckets.values())
      if (b.provider === 'anthropic') b.status = 'cooling';
    const created = await post('threads', { goal: 'x' });
    expect(created.status).toBe(201);
    expect((await json<ThreadDto>(created)).status).toBe('queued');
  });

  it("refuses CLI not found only on this computer's runner, whose default skips that agent", async () => {
    addLocalRunner();
    mockThreads.hostCatalog.claude = 'missing';
    expect((await post('threads', { goal: 'x', agent: 'claude' })).status).toBe(201);
    const refused = await post('threads', { goal: 'x', agent: 'claude', runner: 'managed-local' });
    expect(refused.status).toBe(422);
    expect((await json<{ errors?: { code: string }[] }>(refused)).errors?.[0]?.code).toBe(
      'cli_not_found',
    );
    const local = await json<ThreadDto>(
      await post('threads', { goal: 'x', runner: 'managed-local' }),
    );
    expect(local.agent).toBe('codex');
  });
});

describe('previews (AG4 threads_previews_list)', () => {
  it('lists the ports TH-1 serves in an items wrapper and none for a thread without a server', async () => {
    const { items } = await get<{
      items: { port: number; process: string | null; url: string; first_seen_at: string }[];
    }>('threads/TH-1/previews');
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({ port: 3000, process: 'vite' });
    expect(Date.parse(items[0]?.first_seen_at ?? '')).not.toBeNaN();
    expect(await get('threads/TH-2/previews')).toEqual({ items: [] });
    expect((await request('threads/TH-999/previews')).status).toBe(404);
  });

  it('sorts the items by port', async () => {
    const seen = new Date().toISOString();
    const row = (port: number) => ({
      port,
      process: null,
      url: `https://preview.example/th-2/${String(port)}`,
      first_seen_at: seen,
      last_seen_at: seen,
    });
    mockThreads.previews.set('TH-2', [row(8080), row(3000)]);
    const { items } = await get<{ items: { port: number }[] }>('threads/TH-2/previews');
    expect(items.map((i) => i.port)).toEqual([3000, 8080]);
  });

  it('keeps no preview.opened system event in the fixtures', () => {
    const codes = [...mockThreads.threads.values()].flatMap((rec) =>
      rec.events.flatMap((e) => (e.kind === 'system' ? [(e.data as { code?: string }).code] : [])),
    );
    expect(codes).not.toContain('preview.opened');
  });
});

describe('console ticket (AG4 threads_console_ticket)', () => {
  it('issues an interactive single-use ticket to an owner and records it', async () => {
    const res = await post('threads/TH-1/console/ticket', { kind: 'console' });
    expect(res.status).toBe(200);
    const body = await json<{ mode: string; ticket: string; url: string; expires_in: number }>(res);
    expect(body).toMatchObject({ mode: 'interactive', expires_in: 60 });
    expect(body.url).toMatch(/^wss:\/\/[^/]+\.example\/console$/);
    expect(body.ticket).not.toBe('');
    expect(mockThreads.tickets).toHaveLength(1);
  });

  it('answers 404 for an unknown thread and 409 while the thread has no machine', async () => {
    expect((await post('threads/TH-999/console/ticket', { kind: 'console' })).status).toBe(404);
    const queued = [...mockThreads.threads.values()].find((r) => r.thread.status === 'queued');
    if (queued) {
      expect((await post(`threads/${queued.thread.key}/console/ticket`, {})).status).toBe(409);
    }
  });
});

describe('streams (AG6b D15)', () => {
  const open = async (): Promise<{ socket: WebSocket; frames: Record<string, unknown>[] }> => {
    const socket = new WebSocket(`${location.origin.replace(/^http/, 'ws')}/api/v1/ws`);
    const frames: Record<string, unknown>[] = [];
    socket.addEventListener('message', (e) =>
      frames.push(JSON.parse(String(e.data)) as Record<string, unknown>),
    );
    await new Promise<void>((resolve) => {
      socket.addEventListener(
        'open',
        () => {
          resolve();
        },
        { once: true },
      );
    });
    return { socket, frames };
  };

  it('replays the persisted output stream from `from` on a sub, in order', async () => {
    const { socket, frames } = await open();
    try {
      socket.send(JSON.stringify({ t: 'hello', client: 'test', subs: [] }));
      socket.send(
        JSON.stringify({ t: 'sub', id: 's1', topic: 'channel:thread:TH-1/output', from: 20 }),
      );
      const total = (await get<{ events: EventDto[] }>('threads/TH-1/events?after=0')).events
        .length;
      await vi.waitFor(() => {
        expect(frames.filter((f) => f['t'] === 'chunk')).toHaveLength(total - 19);
      });
      const chunks = frames.filter((f) => f['t'] === 'chunk') as {
        sub: string;
        offset: number;
        data: { kind: string; seq: number };
      }[];
      expect(chunks.map((c) => c.offset)).toEqual(
        Array.from({ length: total - 19 }, (_, i) => 20 + i),
      );
      expect(chunks.every((c) => c.sub === 's1' && c.data.seq === c.offset)).toBe(true);
    } finally {
      socket.close();
    }
  });

  it('replays from a `from` given in hello.subs too', async () => {
    const { socket, frames } = await open();
    try {
      socket.send(
        JSON.stringify({
          t: 'hello',
          client: 'test',
          subs: [{ id: 'h1', topic: 'channel:thread:TH-3/output', from: 1 }],
        }),
      );
      await vi.waitFor(() => {
        expect(frames.filter((f) => f['t'] === 'chunk').length).toBeGreaterThan(3);
      });
    } finally {
      socket.close();
    }
  });

  it('sends nothing replayed without `from`, and a posted message live', async () => {
    const { socket, frames } = await open();
    try {
      socket.send(JSON.stringify({ t: 'hello', client: 'test', subs: [] }));
      socket.send(JSON.stringify({ t: 'sub', id: 's2', topic: 'channel:thread:TH-2/output' }));
      await vi.waitFor(() => {
        expect(subIdsFor('channel:thread:TH-2/output')).toContain('s2');
      });
      expect(frames.filter((f) => f['t'] === 'chunk')).toHaveLength(0);
      const lastSeq = (await get<{ events: EventDto[] }>('threads/TH-2/events?after=0')).events
        .length;
      await post('threads/TH-2/messages', { text: 'Live one' });
      await vi.waitFor(() => {
        expect(frames.filter((f) => f['t'] === 'chunk')).toHaveLength(2);
      });
      const chunks = frames.filter((f) => f['t'] === 'chunk') as {
        offset: number;
        data: { kind: string };
      }[];
      expect(chunks.map((c) => c.data.kind)).toEqual(['message.user', 'turn.started']);
      expect(chunks[0]?.offset).toBe(lastSeq + 1);
    } finally {
      socket.close();
    }
  });

  it('emitChunk reaches only the subscribed ids and is not replayed', async () => {
    const { socket, frames } = await open();
    try {
      socket.send(JSON.stringify({ t: 'hello', client: 'test', subs: [] }));
      socket.send(JSON.stringify({ t: 'sub', id: 'd1', topic: 'channel:thread:TH-1/delta' }));
      socket.send(JSON.stringify({ t: 'sub', id: 'o1', topic: 'channel:thread:TH-1/output' }));
      await vi.waitFor(() => {
        expect(subIdsFor('channel:thread:TH-1/delta')).toContain('d1');
      });
      emitChunk('channel:thread:TH-1/delta', 1, {
        kind: 'message.agent.delta',
        data: { msg_id: 'm', text: 'Hel' },
      });
      await vi.waitFor(() => {
        expect(frames.filter((f) => f['t'] === 'chunk')).toHaveLength(1);
      });
      expect(frames.find((f) => f['t'] === 'chunk')).toMatchObject({ sub: 'd1', offset: 1 });
      // A late subscriber with `from` gets no delta replay: the delta channel is ephemeral.
      socket.send(
        JSON.stringify({ t: 'sub', id: 'd2', topic: 'channel:thread:TH-1/delta', from: 1 }),
      );
      await new Promise((r) => setTimeout(r, 20));
      expect(frames.filter((f) => f['t'] === 'chunk')).toHaveLength(1);
    } finally {
      socket.close();
    }
  });

  it('streams incremental deltas for a played turn: only the words added', async () => {
    const { socket, frames } = await open();
    try {
      socket.send(JSON.stringify({ t: 'hello', client: 'test', subs: [] }));
      socket.send(JSON.stringify({ t: 'sub', id: 'dd', topic: 'channel:thread:TH-2/delta' }));
      await vi.waitFor(() => {
        expect(subIdsFor('channel:thread:TH-2/delta')).toContain('dd');
      });
      await post('threads/TH-2/messages', { text: 'Go' });
      playMockTurn('TH-2');
      await vi.waitFor(() => {
        expect(frames.filter((f) => f['t'] === 'chunk')).toHaveLength(3);
      });
      const texts = (frames as { data: { data: { text: string } } }[])
        .filter((f) => (f as unknown as Record<string, unknown>)['t'] === 'chunk')
        .map((f) => f.data.data.text);
      expect(texts[1]?.startsWith(texts[0] ?? '#')).toBe(false);
      const finalText = (await get<{ events: EventDto[] }>('threads/TH-2/events?after=0')).events
        .filter((e) => e.kind === 'message.agent')
        .map((e) => (e.data as { text: string }).text)
        .at(-1);
      expect(texts.join('').trim()).toBe(finalText);
    } finally {
      socket.close();
    }
  });
});

describe('autoplay (dev:mock only)', () => {
  it('is off in tests and runs steps and a turn on timers when on', async () => {
    expect(mockThreads.autoplay).toBe(false);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      mockThreads.autoplay = true;
      const t = await json<ThreadDto>(await post('threads', { goal: 'Play along' }));
      await vi.advanceTimersByTimeAsync(1200 * 16 + 6000);
      const now = await thread(t.key);
      expect(now.status).toBe('idle');
      expect(now.steps.every((s) => s.state === 'done')).toBe(true);
      const kinds = (
        await get<{ events: EventDto[] }>(`threads/${t.key}/events?after=0`)
      ).events.map((e) => e.kind);
      expect(kinds).toEqual([
        'message.user',
        'turn.started',
        'tool.started',
        'tool.completed',
        'message.agent',
        'turn.completed',
      ]);
      // A message gets a short scripted turn as well.
      await post(`threads/${t.key}/messages`, { text: 'And now?' });
      await vi.advanceTimersByTimeAsync(5000);
      expect((await thread(t.key)).status).toBe('idle');
      const after = (await get<{ events: EventDto[] }>(`threads/${t.key}/events?after=0`)).events;
      expect(after.filter((e) => e.kind === 'message.agent')).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('the skills library (ADR-0094)', () => {
  interface SkillRow {
    id: string | null;
    name: string;
    description: string;
    source: 'built_in' | 'library';
    latest_version: number | null;
    version: number | null;
    updated_by: string | null;
  }
  interface SkillDto {
    id: string;
    name: string;
    description: string;
    version: number;
    content_version: number;
    latest_version: number;
    change_note: string;
    files: { path: string; content: string; executable?: boolean }[];
    updated_by: string;
  }
  const md = (name: string, description: string, extra = ''): string =>
    `---\nname: ${name}\ndescription: ${description}\n${extra}---\n\n# ${name}\n\nSteps.\n`;
  const create = (name: string, files?: { path: string; content: string }[]) =>
    post('threads/skills', {
      name,
      files: files ?? [{ path: 'SKILL.md', content: md(name, 'Does a thing') }],
      change_note: 'First',
    });
  const releaseNotes = async (): Promise<SkillRow> => {
    const rows = await get<SkillRow[]>('threads/skills');
    return required(rows.find((r) => r.name === 'release-notes'));
  };
  const required = <T>(value: T | undefined): T => {
    if (value === undefined) throw new Error('missing');
    return value;
  };

  it('lists the library skills and the built-ins by name; the built-ins have no id or version', async () => {
    const rows = await get<SkillRow[]>('threads/skills');
    expect(rows.map((r) => r.name)).toEqual([
      'campaigns-plan',
      'incident-summary',
      'pr-checklist',
      'release-notes',
      'wrapt-context',
      'wrapt-writes',
    ]);
    const built = required(rows.find((r) => r.name === 'wrapt-context'));
    expect(built).toMatchObject({ id: null, source: 'built_in', latest_version: null });
    const lib = required(rows.find((r) => r.name === 'release-notes'));
    expect(lib).toMatchObject({ source: 'library', latest_version: 3 });
    expect(lib.description).toBe('Turn merged pull requests into customer-facing release notes');
    expect(lib.updated_by).toBeTruthy();
  });

  it('lets a member read and refuses a member’s write with 403', async () => {
    asTom();
    expect((await request('threads/skills')).status).toBe(200);
    const row = await releaseNotes();
    expect((await request(`threads/skills/${row.id ?? ''}`)).status).toBe(200);
    expect((await create('x-skill')).status).toBe(403);
    const patch = await request(
      `threads/skills/${row.id ?? ''}`,
      'PATCH',
      { files: [] },
      match(row.version ?? 1),
    );
    expect(patch.status).toBe(403);
    const del = await request(`threads/skills/${row.id ?? ''}`, 'DELETE', undefined, key());
    expect(del.status).toBe(403);
  });

  it('reads one skill with its files and the history, newest first', async () => {
    const row = await releaseNotes();
    const skill = await get<SkillDto>(`threads/skills/${row.id ?? ''}`);
    expect(skill.files.map((f) => f.path)).toEqual([
      'SKILL.md',
      'scripts/merged-prs.sh',
      'templates/release-notes.md',
    ]);
    expect(skill.files.find((f) => f.path === 'scripts/merged-prs.sh')?.executable).toBe(true);
    const history = await get<{ version: number; change_note: string }[]>(
      `threads/skills/${row.id ?? ''}/versions`,
    );
    expect(history.map((h) => h.version)).toEqual([3, 2, 1]);
    const v1 = await get<SkillDto & { version: number }>(
      `threads/skills/${row.id ?? ''}/versions/1`,
    );
    expect(v1.files.length).toBeGreaterThan(0);
  });

  it('creates a skill and answers 422 with the server’s pointers', async () => {
    const made = await create('weekly-digest');
    expect(made.status).toBe(201);
    expect(await json<SkillDto>(made)).toMatchObject({
      name: 'weekly-digest',
      latest_version: 1,
      description: 'Does a thing',
    });
    const cases: [string, Parameters<typeof create>[1], string][] = [
      ['Bad Name', undefined, '/name'],
      ['no-files', [], '/files'],
      ['wrong-name', [{ path: 'SKILL.md', content: md('other', 'x') }], '/files/0/content'],
      [
        'bad-key',
        [{ path: 'SKILL.md', content: md('bad-key', 'x', 'allowed-tools: Bash\n') }],
        '/files/0/content',
      ],
      [
        'bad-path',
        [
          { path: 'SKILL.md', content: md('bad-path', 'x') },
          { path: '../evil.sh', content: '' },
        ],
        '/files/1/path',
      ],
    ];
    for (const [name, files, pointer] of cases) {
      const response = await create(name, files);
      expect(response.status, name).toBe(422);
      expect((await json<Problem>(response)).errors?.[0]?.pointer, name).toBe(pointer);
    }
  });

  it('answers 409 skill_name_taken for a live name', async () => {
    const response = await create('release-notes');
    expect(response.status).toBe(409);
    expect((await json<Problem>(response)).reason).toBe('skill_name_taken');
  });

  it('saves a new version with If-Match; a stale one is 412 and none is 428', async () => {
    const row = await releaseNotes();
    const path = `threads/skills/${row.id ?? ''}`;
    const files = [{ path: 'SKILL.md', content: md('release-notes', 'Newer words') }];
    expect((await request(path, 'PATCH', { files }, key())).status).toBe(428);
    expect((await request(path, 'PATCH', { files }, match(99))).status).toBe(412);
    const ok = await request(
      path,
      'PATCH',
      { files, change_note: 'Reworded' },
      match(row.version ?? 1),
    );
    expect(ok.status).toBe(200);
    const saved = await json<SkillDto>(ok);
    expect(saved).toMatchObject({
      latest_version: 4,
      description: 'Newer words',
      change_note: 'Reworded',
    });
    expect(saved.version).toBe((row.version ?? 0) + 1);
    expect(saved.updated_by).toBe('Maya Lind');
    // The name cannot change: the frontmatter must keep it.
    const renamed = await request(
      path,
      'PATCH',
      { files: [{ path: 'SKILL.md', content: md('other-name', 'x') }] },
      match(saved.version),
    );
    expect(renamed.status).toBe(422);
  });

  it('restores an old version as a new one', async () => {
    const row = await releaseNotes();
    const path = `threads/skills/${row.id ?? ''}`;
    const restored = await post(`${path}/versions/1:restore`, undefined, match(row.version ?? 1));
    expect(restored.status).toBe(200);
    const skill = await json<SkillDto>(restored);
    expect(skill.latest_version).toBe(4);
    expect(skill.change_note).toBe('Restored v1: First version');
    expect((await post(`${path}/versions/9:restore`, undefined, match(skill.version))).status).toBe(
      404,
    );
  });

  it('deletes a skill: it leaves the list and every project skillset', async () => {
    const row = await releaseNotes();
    const del = await request(`threads/skills/${row.id ?? ''}`, 'DELETE', undefined, key());
    expect(del.status).toBe(204);
    expect((await get<SkillRow[]>('threads/skills')).some((r) => r.name === 'release-notes')).toBe(
      false,
    );
    const names = async (slug: string) =>
      (await get<{ skills: { name: string }[] }>(`threads/skillsets/${slug}`)).skills.map(
        (k) => k.name,
      );
    expect(await names('default')).toEqual(['pr-checklist']);
    expect(await names('halcyon')).toEqual([]);
    asTom();
    expect((await request(`threads/skills/${row.id ?? ''}`)).status).toBe(404);
  });

  it('imports a zip of a folder (stored entries, one top folder)', async () => {
    const zip = storedZip([
      ['weekly-digest/SKILL.md', md('weekly-digest', 'Post the digest')],
      ['weekly-digest/templates/digest.md', '# Digest\n'],
    ]);
    const response = await post('threads/skills:import', { zip_base64: zip });
    expect(response.status).toBe(201);
    const skill = await json<SkillDto>(response);
    expect(skill.name).toBe('weekly-digest');
    expect(skill.files.map((f) => f.path)).toEqual(['SKILL.md', 'templates/digest.md']);
    expect((await post('threads/skills:import', { zip_base64: btoa('nope') })).status).toBe(422);
  });

  it('puts the skillsets and slugs in the options', async () => {
    const options = await get<{
      projects: { name: string; slug: string; skills?: string[]; include_builtins?: boolean }[];
      skills?: { name: string; latest_version: number }[];
    }>('threads/options');
    expect(options.projects.find((p) => p.name === 'Acme')).toMatchObject({
      skills: ['release-notes', 'pr-checklist'],
      include_builtins: true,
    });
    expect(options.skills?.map((s) => [s.name, s.latest_version])).toEqual([
      ['incident-summary', 1],
      ['pr-checklist', 2],
      ['release-notes', 3],
    ]);
    expect(options.projects.map((p) => p.slug)).toEqual(['default', 'halcyon']);
  });

  it('reads and patches a project skillset by slug, with If-Match', async () => {
    const before = await get<{
      project: { slug: string; name: string };
      skills: { id: string; name: string }[];
      include_builtins: boolean;
      version: number;
    }>('threads/skillsets/default');
    expect(before.project).toMatchObject({ slug: 'default', name: 'Acme' });
    expect(before.skills.map((k) => k.name)).toEqual(['release-notes', 'pr-checklist']);
    const [first, second] = before.skills;
    const reply = await request(
      'threads/skillsets/default',
      'PATCH',
      { skills: [required(second).id, required(first).id], include_builtins: false },
      match(before.version),
    );
    expect(reply.status).toBe(200);
    const after = await json<typeof before>(reply);
    expect(after.skills.map((k) => k.name)).toEqual(['pr-checklist', 'release-notes']);
    expect(after).toMatchObject({ include_builtins: false, version: before.version + 1 });
    const stale = await request(
      'threads/skillsets/default',
      'PATCH',
      { include_builtins: true },
      match(before.version),
    );
    expect(stale.status).toBe(412);
    expect((await request('threads/skillsets/default', 'PATCH', {}, key())).status).toBe(428);
    expect((await request('threads/skillsets/nope')).status).toBe(404);
    asTom();
    const refused = await request(
      'threads/skillsets/default',
      'PATCH',
      { include_builtins: true },
      match(after.version),
    );
    expect(refused.status).toBe(403);
  });

  it('marks the repos a project binds when the repo list is asked with ?project=', async () => {
    resetMockProjects();
    seedMockupProjects();
    const all = await get<{ repo: string; bound: boolean; base_branch: string | null }[]>(
      'threads/repos?project=halcyon',
    );
    expect(all.filter((r) => r.bound).map((r) => [r.repo, r.base_branch])).toEqual([
      ['acme/halcyon', 'main'],
    ]);
    expect(all.find((r) => r.repo === 'acme/halcyon-docs')).toMatchObject({ bound: false });
    const plain = await get<{ repo: string; bound: boolean }[]>('threads/repos');
    expect(plain.some((r) => r.bound)).toBe(false);
    expect((await request('threads/repos?project=nope')).status).toBe(404);
    asTom();
    expect((await request('threads/repos')).status).toBe(403);
    resetMockProjects();
  });

  it('pages and searches the repos an admin may bind, from the allow-list or the GitHub connection', async () => {
    resetMockProjects();
    seedMockupProjects();
    type Page = {
      source: string;
      items: { repo: string; private: boolean | null; bound: boolean }[];
      next_cursor: string | null;
    };
    const list = await get<Page>('threads/repos/available?project=halcyon&limit=3');
    expect(list.source).toBe('allow_list');
    expect(list.items).toHaveLength(3);
    expect(list.items.every((r) => r.private === null)).toBe(true);
    expect(list.next_cursor).not.toBeNull();
    const next = await get<Page>(
      `threads/repos/available?project=halcyon&limit=3&cursor=${list.next_cursor ?? ''}`,
    );
    expect(next.items.map((r) => r.repo)).not.toContain(list.items[0]?.repo);
    mockGithubRepos.push(
      { repo: 'Acme/Halcyon', private: true, default_branch: 'trunk' },
      { repo: 'acme/other', private: false, default_branch: 'main' },
    );
    const github = await get<Page>('threads/repos/available?project=halcyon&q=halcyon');
    expect(github.source).toBe('github');
    expect(github.items.find((r) => r.repo === 'Acme/Halcyon')).toMatchObject({
      private: true,
      bound: true,
    });
    expect(github.items.find((r) => r.repo === 'acme/halcyon-docs')).toMatchObject({
      private: null,
    });
    expect((await request('threads/repos/available?project=nope')).status).toBe(404);
    expect((await request('threads/repos/available?limit=0')).status).toBe(400);
    asTom();
    expect((await request('threads/repos/available')).status).toBe(403);
    mockGithubRepos.length = 0;
    resetMockProjects();
  });

  it('starts a thread with the project’s skillset or the request’s, pinned by version', async () => {
    const acme = required(FIXTURE_PROJECTS[0]).id;
    const plain = await json<
      ThreadDto & { skills: { name: string; version: number | null; builtin: boolean }[] }
    >(await post('threads', { project: acme }));
    expect(plain.skills.filter((s) => !s.builtin)).toEqual([
      { name: 'release-notes', version: 3, builtin: false },
      { name: 'pr-checklist', version: 2, builtin: false },
    ]);
    expect(plain.skills.filter((s) => s.builtin)).toHaveLength(3);
    const custom = await json<typeof plain>(
      await post('threads', {
        project: acme,
        skills: ['incident-summary'],
        include_builtins: false,
      }),
    );
    expect(custom.skills).toEqual([{ name: 'incident-summary', version: 1, builtin: false }]);
    const refused = await post('threads', {
      project: acme,
      skills: ['pr-checklist', 'pr-checklist'],
    });
    expect(refused.status).toBe(422);
    expect((await json<Problem>(refused)).errors?.[0]?.pointer).toBe('/skills/1');
  });
});

describe(':continueOnRunner (OV4e)', () => {
  interface ContinueResult {
    outcome: 'moved' | 'continued';
    thread: ThreadDto;
  }
  const wait = (pinned: boolean, branch?: string): void => {
    const rec = mockThreads.threads.get('TH-9');
    if (!rec) throw new Error('fixture TH-9');
    waitingOnRunner(rec.thread, { pinned, ...(branch ? { branch } : {}) });
  };
  const events = async (k: string) =>
    (await get<{ events: EventDto[] }>(`threads/${k}/events?after=0`)).events;
  const systemText = (list: EventDto[]) =>
    list.filter((e) => e.kind === 'system').map((e) => String(e.data['text']));

  it('moves a thread that has not started: the same thread, a new version, a system line', async () => {
    wait(false);
    asTom();
    const before = await thread('TH-9');
    const response = await post(
      'threads/TH-9:continueOnRunner',
      { runner: 'lab-docker' },
      match(before.version),
    );
    expect(response.status).toBe(200);
    const result = await json<ContinueResult>(response);
    expect(result.outcome).toBe('moved');
    expect(result.thread.key).toBe('TH-9');
    expect(result.thread.version).toBeGreaterThan(before.version);
    expect(systemText(await events('TH-9'))).toContain(
      'Moved from mac-mini to lab-docker by Tom Becker. It had not started.',
    );
  });

  it('keeps a moved thread queued when the picked runner is offline', async () => {
    wait(false);
    asTom();
    const before = await thread('TH-9');
    const result = await json<ContinueResult>(
      await post('threads/TH-9:continueOnRunner', { runner: 'build-box' }, match(before.version)),
    );
    expect(result.thread.status).toBe('queued');
  });

  it('continues a pinned thread as a new one, with a line in both', async () => {
    wait(true, 'th-9/fix');
    asTom();
    const before = await thread('TH-9');
    const response = await post(
      'threads/TH-9:continueOnRunner',
      { runner: 'lab-docker' },
      match(before.version),
    );
    expect(response.status).toBe(200);
    const result = await json<ContinueResult>(response);
    expect(result.outcome).toBe('continued');
    const created = result.thread.key;
    expect(created).not.toBe('TH-9');
    expect(result.thread.owner_id).toBe(tom);
    expect((await thread(created)).repos[0]?.branch).toBe('th-9/fix');
    expect(systemText(await events('TH-9'))).toContain(
      `Continued as ${created} on lab-docker by Tom Becker.`,
    );
    expect(systemText(await events(created))).toContain(
      `Continued from TH-9 on lab-docker by Tom Becker, from branch \`th-9/fix\` where it was pushed, else from the base branch.`,
    );
    // The old thread is untouched otherwise: still waiting.
    expect((await thread('TH-9')).status).toBe('queued');
  });

  it('refuses: not the owner (an admin too), a thread that does not wait, a stale version', async () => {
    wait(false);
    const before = await thread('TH-9');
    expect(
      (await post('threads/TH-9:continueOnRunner', { runner: 'lab-docker' }, match(before.version)))
        .status,
    ).toBe(403);
    asTom();
    const stale = await post(
      'threads/TH-9:continueOnRunner',
      { runner: 'lab-docker' },
      match(before.version + 1),
    );
    expect(stale.status).toBe(412);
    const running = await post('threads/TH-1:continueOnRunner', { runner: 'lab-docker' });
    expect([403, 409]).toContain(running.status);
    const rec = mockThreads.threads.get('TH-9');
    if (rec) rec.thread.status = 'running';
    const conflict = await post(
      'threads/TH-9:continueOnRunner',
      { runner: 'lab-docker' },
      match(rec?.thread.version ?? 1),
    );
    expect(conflict.status).toBe(409);
    expect((await json<Problem>(conflict)).reason).toBe('not_waiting_for_runner');
  });

  it.each([
    ['nowhere', 'That runner is not available.'],
    ['edge-arm', 'edge-arm is draining and takes no new threads.'],
    ['mac-mini', 'The thread already waits for mac-mini. Pick another runner.'],
  ])('refuses the runner %s with a message at /runner', async (runner, message) => {
    wait(false);
    asTom();
    const before = await thread('TH-9');
    const response = await post('threads/TH-9:continueOnRunner', { runner }, match(before.version));
    expect(response.status).toBe(422);
    const problem = await json<Problem & { errors: { pointer: string; message: string }[] }>(
      response,
    );
    expect(problem.errors[0]).toMatchObject({ pointer: '/runner', message });
  });
});
