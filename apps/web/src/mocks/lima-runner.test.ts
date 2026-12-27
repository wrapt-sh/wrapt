import type { LimaRunnerStatus } from '@wrapt/api-client/platform';
import { afterEach, describe, expect, it } from 'vitest';
import { MOCK_LIMA_RUNNER_KEY } from './lima-runner';
import { mockRunners, resetMockRunners } from './runners';
import { endMockSession, mockState, startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

mockServer(resetMockRunners);
afterEach(() => {
  localStorage.removeItem(MOCK_LIMA_RUNNER_KEY);
});

interface Problem {
  code: string;
  reason?: string;
  errors?: { pointer: string }[];
}

let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `lima-${String((counter += 1))}` });
const status = async () => (await request('admin/lima-runner')).json() as Promise<LimaRunnerStatus>;
const setup = (body: unknown = { acknowledge: true }) =>
  request('admin/lima-runner:setup', 'POST', body, key());
const disable = () => request('admin/lima-runner:disable', 'POST', {}, key());
const profiles = async () => {
  const list = (await (await request('admin/runners')).json()) as { items: { name: string }[] };
  return list.items.map((r) => r.name);
};
const scenario = (name: string) => {
  localStorage.setItem(MOCK_LIMA_RUNNER_KEY, name);
};

describe('mock Lima runner: the state machine', () => {
  it('starts off and available, with the default sizes and the source image', async () => {
    const read = await status();
    expect(read).toMatchObject({
      available: true,
      state: 'off',
      profile: 'managed-lima',
      vm: 'wrapt-lima',
      image_source: 'source',
      sizes: { cpus: 4, memory_gib: 8, disk_gib: 60 },
    });
    expect(read.reasons).toEqual([]);
    expect(read.steps.map((s) => s.id)).toEqual([
      'lima',
      'vm',
      'guard',
      'plane',
      'image',
      'runner',
    ]);
    expect(await profiles()).not.toContain('managed-lima');
  });

  it('moves one step on each read, then starting, then running', async () => {
    const accepted = await setup({ acknowledge: true, cpus: 6, memory_gib: 12, disk_gib: 80 });
    expect(accepted.status).toBe(202);
    const first = (await accepted.json()) as LimaRunnerStatus;
    expect(first.state).toBe('setting_up');
    expect(first.steps.map((s) => s.state)).toEqual([
      'running',
      'todo',
      'todo',
      'todo',
      'todo',
      'todo',
    ]);
    expect(first.sizes).toEqual({ cpus: 6, memory_gib: 12, disk_gib: 80 });
    const second = await status();
    expect(second.steps.map((s) => s.state).slice(0, 3)).toEqual(['done', 'running', 'todo']);
    for (let i = 0; i < 3; i += 1) await status();
    const last = await status();
    expect(last.state).toBe('setting_up');
    expect(last.steps.map((s) => s.state).slice(4)).toEqual(['done', 'running']);
    expect((await status()).state).toBe('starting');
    expect(await profiles()).toContain('managed-lima');
    expect((await status()).state).toBe('running');
  });

  it('adds the managed-lima runner while it exists, never seen while starting, then online', async () => {
    await setup();
    for (let i = 0; i < 6; i += 1) await status();
    const starting = mockRunners.runners.find((r) => r.name === 'managed-lima');
    expect(starting).toMatchObject({ health: 'never_seen', enabled: true, kind: 'docker' });
    await status();
    expect(mockRunners.runners.find((r) => r.name === 'managed-lima')?.health).toBe('online');
  });

  it('turns off through stopping, and the runner leaves the list', async () => {
    scenario('running');
    const before = await status();
    expect(before.state).toBe('running');
    const stopping = await disable();
    expect(stopping.status).toBe(202);
    expect(((await stopping.json()) as LimaRunnerStatus).state).toBe('stopping');
    expect(await profiles()).toContain('managed-lima');
    expect((await status()).state).toBe('off');
    expect(await profiles()).not.toContain('managed-lima');
  });

  it('answers 200 when it is already off', async () => {
    expect((await disable()).status).toBe(200);
  });

  it('refuses a second setup while one runs, with lima_runner_busy', async () => {
    await setup();
    const busy = await setup();
    expect(busy.status).toBe(409);
    expect(((await busy.json()) as Problem).reason).toBe('lima_runner_busy');
  });

  it('refuses a setup while the runner is on, with lima_runner_on', async () => {
    scenario('running');
    const on = await setup();
    expect(on.status).toBe(409);
    expect(((await on.json()) as Problem).reason).toBe('lima_runner_on');
  });

  it('needs the acknowledgement and sizes in range', async () => {
    const unacknowledged = await setup({});
    expect(unacknowledged.status).toBe(422);
    expect(((await unacknowledged.json()) as Problem).errors?.[0]?.pointer).toBe('/acknowledge');
    const big = await setup({ acknowledge: true, cpus: 65 });
    expect(big.status).toBe(422);
    expect(((await big.json()) as Problem).errors?.[0]?.pointer).toBe('/cpus');
    expect((await setup({ acknowledge: true, disk_gib: 10 })).status).toBe(422);
    expect((await setup({ acknowledge: true, memory_gib: 1 })).status).toBe(422);
    expect((await status()).state).toBe('off');
  });

  it('answers 403 step_up_required while a recent sign-in is missing', async () => {
    mockState.stepUpRequired = true;
    const refused = await setup();
    expect(refused.status).toBe(403);
    expect(((await refused.json()) as Problem).code).toBe('step_up_required');
    expect((await disable()).status).toBe(403);
    expect((await status()).state).toBe('off');
  });

  it('answers 404 to a member', async () => {
    endMockSession();
    startMockSession(tom);
    expect((await request('admin/lima-runner')).status).toBe(404);
    expect((await setup()).status).toBe(404);
    expect((await disable()).status).toBe(404);
  });
});

describe('mock Lima runner: fixed scenarios', () => {
  it('does not advance a fixed scenario on reads', async () => {
    scenario('setting_up');
    const first = await status();
    const again = await status();
    expect(first.state).toBe('setting_up');
    expect(again.steps.map((s) => s.state)).toEqual(first.steps.map((s) => s.state));
    expect(first.steps.map((s) => s.state)).toEqual([
      'done',
      'done',
      'done',
      'done',
      'running',
      'todo',
    ]);
    const image = first.steps[4];
    expect(Date.now() - Date.parse(image?.started_at ?? '')).toBeGreaterThanOrEqual(4 * 60_000);
  });

  it('shows the failed step and the last error', async () => {
    scenario('failed');
    const read = await status();
    expect(read.state).toBe('failed');
    expect(read.steps[4]?.state).toBe('failed');
    expect(read.last_error).toMatchObject({ code: 'image_build_failed', step: 'image' });
    expect(read.last_error?.message).toMatch(/^The VM has 9 GB free/);
  });

  it('shows a runner that stopped: failed with the controller code, every step done, the runner listed', async () => {
    scenario('controller_failed');
    const read = await status();
    expect(read.state).toBe('failed');
    expect(read.last_error).toMatchObject({ code: 'controller', step: null });
    expect(read.steps).toHaveLength(6);
    expect(read.steps.every((s) => s.state === 'done')).toBe(true);
    expect(await profiles()).toContain('managed-lima');
  });

  it('refuses a setup from a stopped runner with lima_runner_on, and turns it off with :disable', async () => {
    scenario('controller_failed');
    const refused = await setup();
    expect(refused.status).toBe(409);
    expect(((await refused.json()) as Problem).reason).toBe('lima_runner_on');
    expect((await disable()).status).toBe(202);
    const off = await status();
    expect(off.state).toBe('off');
    expect(off.last_error).toBeNull();
    expect(await profiles()).not.toContain('managed-lima');
  });

  it('keeps a running scenario running and lists its runner', async () => {
    scenario('running');
    expect((await status()).state).toBe('running');
    expect((await status()).state).toBe('running');
    expect(await profiles()).toContain('managed-lima');
  });

  it('lets a failed scenario try again, which starts the machine', async () => {
    scenario('failed');
    expect((await setup()).status).toBe(202);
    expect((await status()).steps[1]?.state).toBe('running');
  });

  it('picks the published image', async () => {
    scenario('published');
    const read = await status();
    expect(read).toMatchObject({ state: 'off', available: true, image_source: 'published' });
  });

  it.each([
    ['unsupported_os', /^A Lima VM on this computer is for Macs\./],
    ['unsupported_mac', /Apple silicon/],
    ['no_virtualization', /cannot run virtual machines/],
    ['lima_missing', /Lima is not installed/],
    ['lima_version', /^Wrapt needs Lima 2\.2 or later \(before 3\)\. This Mac has 1\.2\.1\.$/],
    ['thread_image_unavailable', /no thread image/],
  ])('says why it is not possible: %s', async (code, message) => {
    scenario(code);
    const read = await status();
    expect(read).toMatchObject({ available: false, state: 'off' });
    expect(read.reasons).toHaveLength(1);
    expect(read.reasons[0]?.code).toBe(code);
    expect(read.reasons[0]?.message).toMatch(message);
    const refused = await setup();
    expect(refused.status).toBe(409);
    expect(((await refused.json()) as Problem).reason).toBe(code);
  });

  it('has no thread image to show for thread_image_unavailable', async () => {
    scenario('thread_image_unavailable');
    expect((await status()).image_source).toBe('none');
  });
});
