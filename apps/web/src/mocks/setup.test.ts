import { afterEach, describe, expect, it } from 'vitest';
import type { EnvironmentView, PresetApplied, ProviderView } from '@/shell/setup/panel-api';
import type { ChecklistView, InstanceView, SetupStepList } from '@/shell/setup/api';
import type { LocalRunnerStatus } from '@/shell/setup/local-runner-types';
import { MOCK_AUTH_KEY } from './auth';
import { endMockSession, mockState, startMockSession } from './state';
import { resetMockThreads } from './threads';
import { BASE, maya, mockServer, request, tom } from './test-helpers';

mockServer(() => {
  resetMockThreads();
});

const get = async <T>(path: string): Promise<T> => (await (await request(path)).json()) as T;
const post = (path: string, body?: unknown) => request(path, 'POST', body ?? undefined);
const instance = () => get<InstanceView>('admin/instance');
const environment = () => get<EnvironmentView>('admin/instance/environment');
const runner = () => get<LocalRunnerStatus>('admin/local-runner');

describe('mock setup: presets and preset_applied', () => {
  it('lists local, personal and company with the new titles', async () => {
    const presets = await get<{ items: { id: string; title: string }[] }>('admin/instance/presets');
    expect(presets.items.map((p) => [p.id, p.title])).toEqual([
      ['local', 'Just me, on this computer'],
      ['personal', 'Just me, on a server'],
      ['company', 'My team'],
    ]);
  });

  it('turns preset_applied on with the first apply and changes nothing on the second', async () => {
    expect(await instance()).toMatchObject({ preset: null, preset_applied: false });
    const first = await post('admin/instance/presets/local:apply');
    expect(first.status).toBe(200);
    const applied = (await first.json()) as PresetApplied;
    expect(applied.plugins.map((p) => p.id)).toEqual(['tasks', 'notes']);
    expect(applied.plugins.every((p) => p.outcome === 'enabled')).toBe(true);
    expect(await instance()).toMatchObject({ preset: 'local', preset_applied: true });
    const again = (await (
      await post('admin/instance/presets/local:apply')
    ).json()) as PresetApplied;
    expect(again.plugins.every((p) => p.outcome === 'unchanged')).toBe(true);
    expect(await instance()).toMatchObject({ preset: 'local', preset_applied: true });
  });

  it('refuses an unknown preset', async () => {
    expect((await post('admin/instance/presets/nonsense:apply')).status).toBe(404);
  });

  it('records the preset of the first administrator without applying it', async () => {
    const response = await fetch(`${BASE}/auth/setup/admin`, {
      method: 'POST',
      redirect: 'manual',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: 'Maya Lind',
        email: 'maya@wrapt.example',
        password: 'a-long-example-password',
        preset: 'local',
      }),
    });
    expect(response.status).toBeLessThan(400);
    expect(mockState.setup.preset).toBe('local');
    expect(mockState.setup.presetApplied).toBe(false);
  });
});

describe('mock setup: the sign-in step in local mode', () => {
  const steps = async () => (await get<SetupStepList>('admin/instance/steps')).items;
  afterEach(() => {
    globalThis.localStorage.removeItem(MOCK_AUTH_KEY);
  });

  it('is done in local mode, so setup completes without a sign-in method', async () => {
    globalThis.localStorage.setItem(MOCK_AUTH_KEY, 'wizard-local');
    expect((await steps()).find((s) => s.id === 'sign_in')).toMatchObject({
      required: true,
      state: 'done',
    });
    expect((await instance()).local_mode).toBe(true);
    const open = (await get<ChecklistView>('admin/instance/checklist')).items.map((s) => s.id);
    expect(open).not.toContain('sign_in');
    expect((await post('admin/instance/steps/instance:complete')).status).toBe(200);
    expect((await post('admin/instance/setup:complete')).status).toBe(200);
  });

  it('stays open outside local mode', async () => {
    globalThis.localStorage.setItem(MOCK_AUTH_KEY, 'wizard');
    expect((await steps()).find((s) => s.id === 'sign_in')?.state).toBe('todo');
    expect((await instance()).local_mode).toBe(false);
    expect((await post('admin/instance/setup:complete')).status).toBe(409);
  });
});

describe('mock setup: the AI accounts step', () => {
  const steps = async () => (await get<SetupStepList>('admin/instance/steps')).items;

  it('lists ai between the runner and mail, done while the pool has a working account', async () => {
    const items = await steps();
    expect(items.map((s) => s.id)).toEqual([
      'admin',
      'instance',
      'sign_in',
      'plugins',
      'runner',
      'ai',
    ]);
    expect(items.find((s) => s.id === 'ai')).toMatchObject({
      title: 'AI accounts',
      required: false,
      state: 'done',
    });
    expect((await instance()).first_thread.missing).toEqual(['runner']);
  });

  it('with no AI account: ai is todo, the checklist lists it and provider is missing', async () => {
    mockState.setup.aiScenario = 'none';
    expect((await steps()).find((s) => s.id === 'ai')?.state).toBe('todo');
    expect((await get<ChecklistView>('admin/instance/checklist')).items.map((s) => s.id)).toContain(
      'ai',
    );
    expect((await instance()).first_thread).toEqual({
      ready: false,
      missing: ['runner', 'provider'],
    });
  });

  it('turns done once a bucket has a credential, and provider leaves first_thread', async () => {
    mockState.setup.aiScenario = 'none';
    await instance();
    const made = await post('threads/pool/buckets', {
      provider: 'anthropic',
      sharing: 'personal',
      holder_id: maya,
    });
    expect(made.status).toBe(201);
    const bucket = (await made.json()) as { id: string };
    expect((await steps()).find((s) => s.id === 'ai')?.state).toBe('todo');
    const set = await post(`threads/pool/buckets/${bucket.id}/credential`, {
      credential_type: 'claude_oauth_token',
      secret: 'sk-ant-oat01-example',
    });
    expect(set.status).toBe(200);
    expect((await steps()).find((s) => s.id === 'ai')?.state).toBe('done');
    expect((await instance()).first_thread.missing).toEqual(['runner']);
  });

  it('keeps a dismissed ai step dismissed', async () => {
    mockState.setup.aiScenario = 'none';
    const step = mockState.setup.steps.find((s) => s.id === 'ai');
    if (step) step.state = 'dismissed';
    expect((await steps()).find((s) => s.id === 'ai')?.state).toBe('dismissed');
  });
});

describe('mock setup: the environment check', () => {
  it('local-ready (the default): a Mac on localhost with the tools', async () => {
    expect(await environment()).toMatchObject({
      os: 'macos',
      in_container: false,
      as_root: false,
      origin_loopback: true,
      public_origin_loopback: true,
      members: 1,
      runners: [],
      tools: { git: { found: true }, claude: { found: true } },
    });
  });

  it('local-missing-claude: no Claude Code and no Codex', async () => {
    mockState.setup.environment = 'local-missing-claude';
    const env = await environment();
    expect(env.tools.claude.found).toBe(false);
    expect(env.tools.codex.found).toBe(false);
    expect(env.tools.git.found).toBe(true);
  });

  it('server: a public address and three members', async () => {
    mockState.setup.environment = 'server';
    expect(await environment()).toMatchObject({
      os: 'linux',
      origin_loopback: false,
      public_origin_loopback: false,
      members: 3,
    });
  });

  it('container: in a container as root, in_container true', async () => {
    mockState.setup.environment = 'container';
    expect(await environment()).toMatchObject({
      in_container: true,
      as_root: true,
      docker_daemon: { reachable: false },
    });
  });

  it('is an admin route: a member gets 404', async () => {
    startMockSession(tom);
    expect((await request('admin/instance/environment')).status).toBe(404);
    endMockSession();
  });
});

describe('mock setup: the local runner (OV2)', () => {
  it('is available on a local-ready instance and off', async () => {
    expect(await runner()).toEqual({
      available: true,
      reasons: [],
      enabled: false,
      state: 'off',
      last_error: null,
      profile: 'managed-local',
    });
    expect((await environment()).local_runner).toEqual({ state: 'ready' });
  });

  it('says why it is not available, by stable code', async () => {
    mockState.setup.environment = 'container';
    const status = await runner();
    expect(status.available).toBe(false);
    expect(status.reasons.map((r) => r.code)).toEqual(
      expect.arrayContaining(['not_local_instance', 'server_is_root', 'server_in_container']),
    );
    expect(status.reasons.every((r) => r.message !== '')).toBe(true);
    mockState.setup.environment = 'server';
    expect((await runner()).reasons.map((r) => r.code)).toEqual(
      expect.arrayContaining(['more_than_one_person', 'not_local_instance']),
    );
    mockState.setup.environment = 'local-missing-claude';
    expect((await runner()).reasons.map((r) => r.code)).toEqual(['tools_missing']);
  });

  it('enable needs the acknowledgement', async () => {
    const refused = await post('admin/local-runner:enable', { acknowledge: false });
    expect(refused.status).toBe(409);
    expect(await refused.json()).toMatchObject({ reason: 'acknowledgement_required' });
    expect((await runner()).enabled).toBe(false);
  });

  it('enable starts it, a later read shows running and the runner step is done', async () => {
    const enabled = await post('admin/local-runner:enable', { acknowledge: true });
    expect(enabled.status).toBe(200);
    expect(await enabled.json()).toMatchObject({ enabled: true, state: 'starting' });
    expect(await runner()).toMatchObject({ state: 'starting' });
    expect(await runner()).toMatchObject({ state: 'running', profile: 'managed-local' });
    const env = await environment();
    expect(env.runners).toEqual([
      { name: 'managed-local', kind: 'host', enabled: true, default: true, announced: true },
    ]);
    expect(env.local_runner).toEqual({ state: 'running' });
    const steps = await get<SetupStepList>('admin/instance/steps');
    expect(steps.items.find((s) => s.id === 'runner')?.state).toBe('done');
  });

  it('enable is refused where it is not available, with the first reason', async () => {
    mockState.setup.environment = 'server';
    const refused = await post('admin/local-runner:enable', { acknowledge: true });
    expect(refused.status).toBe(409);
    expect(await refused.json()).toMatchObject({
      reason: 'more_than_one_person',
      detail: 'More than one person uses this instance.',
      reasons: [
        { code: 'more_than_one_person', message: 'More than one person uses this instance.' },
        {
          code: 'not_local_instance',
          message: 'This instance is not running on the computer you are using.',
        },
        { code: 'tools_missing', message: 'Missing tools: tmux.' },
      ],
    });
  });

  it('shows a failure with its reason', async () => {
    mockState.setup.localRunner.failWith = 'The toolchain bundle is missing.';
    await post('admin/local-runner:enable', { acknowledge: true });
    expect(await runner()).toMatchObject({
      state: 'failed',
      last_error: 'The toolchain bundle is missing.',
    });
    expect((await environment()).local_runner).toEqual({
      state: 'failed',
      reason: 'The toolchain bundle is missing.',
    });
  });

  it('disable stops it: stopping, then off, and the runner step is open again', async () => {
    await post('admin/local-runner:enable', { acknowledge: true });
    await runner();
    await runner();
    const disabled = await post('admin/local-runner:disable');
    expect(await disabled.json()).toMatchObject({ enabled: false, state: 'stopping' });
    expect(await runner()).toMatchObject({ state: 'off', enabled: false });
    const steps = await get<SetupStepList>('admin/instance/steps');
    expect(steps.items.find((s) => s.id === 'runner')?.state).toBe('todo');
  });

  it('asks for a recent sign-in when step-up is required', async () => {
    mockState.stepUpRequired = true;
    const refused = await post('admin/local-runner:enable', { acknowledge: true });
    expect(refused.status).toBe(403);
    expect(await refused.json()).toMatchObject({ code: 'step_up_required' });
  });

  it('is absent without OV2: 404 on every route and null in the environment', async () => {
    mockState.setup.localRunnerApi = 'absent';
    expect((await request('admin/local-runner')).status).toBe(404);
    expect((await post('admin/local-runner:enable', { acknowledge: true })).status).toBe(404);
    expect((await post('admin/local-runner:disable')).status).toBe(404);
    expect((await environment()).local_runner ?? null).toBeNull();
  });

  it('is an admin route: a member gets 404', async () => {
    startMockSession(tom);
    expect((await request('admin/local-runner')).status).toBe(404);
    endMockSession();
  });
});

describe('mock setup: what stays', () => {
  it('still serves the sign-in providers', async () => {
    const list = await get<{ items: ProviderView[] }>('admin/auth-providers');
    expect(list.items.length).toBeGreaterThan(0);
  });
});
