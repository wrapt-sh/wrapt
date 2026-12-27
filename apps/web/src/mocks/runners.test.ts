import { describe, expect, it } from 'vitest';
import { resetMockProjects, seedMockupProjects } from './projects';
import {
  MOCK_LIMITED_CODE,
  MOCK_PAIRING_CODE,
  PAIRING_FINGERPRINTS,
  mockRunners,
  resetMockRunners,
  seedRunnerStates,
} from './runners';
import { endMockSession, mockState, startMockSession } from './state';
import { maya, mockServer, request, tom } from './test-helpers';

mockServer(resetMockRunners);

interface Runner {
  name: string;
  kind: string;
  enabled: boolean;
  is_default: boolean;
  project_override_count: number;
  cross_thread: string;
  acknowledged: boolean;
  acknowledged_by: string | null;
  acknowledgement_missing: boolean;
  egress_badge: string;
  config: Record<string, unknown>;
  secret_refs: Record<string, string>;
  version: number;
}
interface Problem {
  code: string;
  status: number;
  reason?: string;
  errors?: { pointer: string }[];
  current_version?: number;
}

let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `k-${String((counter += 1))}` });
const match = (version: number): Record<string, string> => ({
  ...key(),
  'If-Match': `"${String(version)}"`,
});
const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const list = async () =>
  json<{ items: Runner[]; instance_default: string | null }>(await request('admin/runners'));
const one = async (name: string) => json<Runner>(await request(`admin/runners/${name}`));
const post = (path: string, body: unknown = {}) => request(path, 'POST', body, key());

describe('mock runners: reads', () => {
  it('serves the runners of the mockup and the pairing fixtures with the instance default', async () => {
    const all = await list();
    expect(all.instance_default).toBe('default');
    expect(all.items.map((r) => [r.name, r.kind, r.enabled, r.is_default])).toEqual([
      ['default', 'docker', true, true],
      ['k8s-prod', 'k8s', true, false],
      ['lab-docker', 'docker', false, false],
      ['k8s-staging', 'k8s', true, false],
      ['attic-server', 'docker', false, false],
      ['build-docker', 'docker', false, false],
      ['studio-mini', 'docker', true, false],
      ['do-build-1', 'docker', true, false],
      ['do-build-2', 'docker', true, false],
      ['aws-ci-1', 'docker', true, false],
      ['do-ann-1', 'docker', true, false],
      ['do-old-1', 'docker', false, false],
      ['edge-arm', 'docker', true, false],
      ['garage-nuc', 'docker', true, false],
    ]);
    expect(all.items.map((r) => r.project_override_count)).toEqual([
      0, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    expect(all.items.map((r) => r.egress_badge)).toEqual([
      'open',
      'provider-allowlist',
      'open',
      'proxy',
      'open',
      'open',
      'open',
      'open',
      'open',
      'open',
      'open',
      'open',
      'open',
      'open',
    ]);
    expect(all.items[0]).toMatchObject({ cross_thread: 'shared', acknowledged: true });
    expect(all.items[0]?.acknowledged_by).toBe(maya);
  });

  it('reads one runner and answers 404 for another', async () => {
    expect((await one('k8s-prod')).secret_refs).toEqual({ kubeconfig: 'file:k8s-prod.kubeconfig' });
    const missing = await request('admin/runners/nope');
    expect(missing.status).toBe(404);
  });

  it('is for administrators only', async () => {
    endMockSession();
    startMockSession(tom);
    expect((await request('admin/runners')).status).toBe(403);
    expect((await post('admin/runners:setDefault', { name: null })).status).toBe(403);
  });
});

describe('mock runners: enable and disable', () => {
  it('refuses a shared, unacknowledged profile without acknowledge', async () => {
    const refused = await post('admin/runners/lab-docker:enable', {});
    expect(refused.status).toBe(409);
    expect((await json<Problem>(refused)).reason).toBe('acknowledgement_required');
    expect((await one('lab-docker')).enabled).toBe(false);
  });

  it('enables it with acknowledge and records who acknowledged', async () => {
    const done = await post('admin/runners/lab-docker:enable', { acknowledge: true });
    expect(done.status).toBe(200);
    const after = await json<Runner>(done);
    expect(after).toMatchObject({
      enabled: true,
      acknowledged: true,
      acknowledged_by: maya,
      acknowledgement_missing: false,
      version: 2,
    });
  });

  it('asks for a recent sign-in to enable a shared profile', async () => {
    mockState.stepUpRequired = true;
    const refused = await post('admin/runners/lab-docker:enable', { acknowledge: true });
    expect(refused.status).toBe(403);
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
    mockState.stepUpRequired = false;
    expect((await one('lab-docker')).enabled).toBe(false);
  });

  it('enables an isolated profile without acknowledge, but asks for a sign-in (plan D5)', async () => {
    await post('admin/runners/k8s-prod:disable');
    expect((await post('admin/runners/k8s-prod:enable')).status).toBe(200);
    await post('admin/runners/k8s-prod:disable');
    mockState.stepUpRequired = true;
    const refused = await post('admin/runners/k8s-prod:enable');
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
  });

  it('disables a derived default, which leaves none', async () => {
    const done = await post('admin/runners/default:disable');
    expect((await json<Runner>(done)).enabled).toBe(false);
    expect((await list()).instance_default).toBeNull();
  });

  it('keeps a chosen default when it is disabled (the server leaves the setting alone)', async () => {
    await post('admin/runners:setDefault', { name: 'k8s-prod' });
    const done = await post('admin/runners/k8s-prod:disable');
    expect((await json<Runner>(done)).is_default).toBe(true);
    expect((await list()).instance_default).toBe('k8s-prod');
  });

  it('replays a success for the same Idempotency-Key', async () => {
    const headers = { 'Idempotency-Key': 'same' };
    const first = await request('admin/runners/k8s-prod:disable', 'POST', {}, headers);
    const second = await request('admin/runners/k8s-prod:disable', 'POST', {}, headers);
    expect(first.status).toBe(200);
    expect((await json<Runner>(second)).version).toBe((await json<Runner>(first)).version);
    expect(mockRunners.writes.map((w) => w.idempotencyKey)).toEqual(['same', 'same']);
  });
});

describe('mock runners: defaults', () => {
  it('sets the instance default, and clears it with null', async () => {
    const set = await post('admin/runners:setDefault', { name: 'k8s-prod' });
    expect(await json<{ name: string }>(set)).toEqual({ name: 'k8s-prod' });
    expect((await list()).instance_default).toBe('k8s-prod');
    await post('admin/runners:setDefault', { name: null });
    expect((await list()).instance_default).toBeNull();
  });

  it('refuses an unknown runner as the default, and asks for a sign-in', async () => {
    expect((await post('admin/runners:setDefault', { name: 'lab-docker' })).status).toBe(200);
    expect((await post('admin/runners:setDefault', { name: 'nope' })).status).toBe(422);
    mockState.stepUpRequired = true;
    const refused = await post('admin/runners:setDefault', { name: 'k8s-prod' });
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
  });

  it('sets and removes a project default, changing the override count', async () => {
    const set = await post('admin/runners:setProjectDefault', {
      project: 'default',
      name: 'k8s-staging',
    });
    expect(set.status).toBe(200);
    expect((await one('k8s-staging')).project_override_count).toBe(2);
    await post('admin/runners:setProjectDefault', { project: 'default', name: null });
    expect((await one('k8s-staging')).project_override_count).toBe(1);
    const invalid = await post('admin/runners:setProjectDefault', { name: 'k8s-prod' });
    expect(invalid.status).toBe(422);
  });
});

describe('mock runners: create and patch', () => {
  it('creates a runner disabled with a reference name', async () => {
    const created = await post('admin/runners', {
      name: 'k8s-eu',
      kind: 'k8s',
      config: { image_stable: 'registry.example/threads:1' },
      secret_refs: { kubeconfig: 'file:k8s-eu.kubeconfig' },
    });
    expect(created.status).toBe(201);
    expect(await json<Runner>(created)).toMatchObject({
      name: 'k8s-eu',
      enabled: false,
      version: 1,
      cross_thread: 'isolated',
      secret_refs: { kubeconfig: 'file:k8s-eu.kubeconfig' },
    });
    expect((await list()).items).toHaveLength(15);
  });

  it('validates the name, the kind and the reference', async () => {
    const bad = await post('admin/runners', { name: 'Bad Name', kind: 'docker' });
    expect(bad.status).toBe(422);
    expect((await json<Problem>(bad)).errors?.[0]?.pointer).toBe('/name');
    const host = await post('admin/runners', { name: 'box', kind: 'host' });
    expect((await json<Problem>(host)).errors?.[0]?.pointer).toBe('/kind');
    const secret = await post('admin/runners', {
      name: 'box',
      kind: 'docker',
      secret_refs: { host: 'tcp://user:pass@host.example:2376' },
    });
    expect(secret.status).toBe(422);
    expect((await json<Problem>(secret)).errors?.[0]?.pointer).toBe('/secret_refs/host');
  });

  it('refuses a duplicate name', async () => {
    const dup = await post('admin/runners', { name: 'default', kind: 'docker' });
    expect(dup.status).toBe(409);
  });

  it('patches with If-Match, and answers 412 for an old version', async () => {
    const ok = await request(
      'admin/runners/k8s-prod',
      'PATCH',
      { config: { storage_class: null } },
      match(5),
    );
    expect(ok.status).toBe(200);
    expect((await json<Runner>(ok)).version).toBe(6);
    const stale = await request('admin/runners/k8s-prod', 'PATCH', { config: {} }, match(5));
    expect(stale.status).toBe(412);
    const problem = await json<Problem>(stale);
    expect(problem.code).toBe('version_conflict');
    expect(problem.current_version).toBe(6);
    const none = await request('admin/runners/k8s-prod', 'PATCH', { config: {} }, key());
    expect(none.status).toBe(428);
  });

  it('refuses to change the backend of a runner with a pinned sandbox', async () => {
    const refused = await request(
      'admin/runners/default',
      'PATCH',
      { config: { context: 'other' } },
      match(3),
    );
    expect(refused.status).toBe(409);
    expect((await json<Problem>(refused)).reason).toBe('runner_identity_changed');
  });
});

describe('mock runners: what the server requires', () => {
  const pointer = async (res: Response) => (await json<Problem>(res)).errors?.[0]?.pointer;

  it('needs image_stable for k8s and a host, socket or host reference for docker', async () => {
    const k8s = await post('admin/runners', { name: 'k8s-eu', kind: 'k8s' });
    expect(k8s.status).toBe(422);
    expect(await pointer(k8s)).toBe('/config/image_stable');
    const docker = await post('admin/runners', { name: 'box', kind: 'docker' });
    expect(await pointer(docker)).toBe('/config/host');
    const ok = await post('admin/runners', {
      name: 'box',
      kind: 'docker',
      config: { socket: '/var/run/docker.sock' },
    });
    expect(ok.status).toBe(201);
  });

  it('takes counts as positive whole numbers and refuses unknown settings', async () => {
    const base = { name: 'box', kind: 'docker', secret_refs: { host: 'env:BOX_HOST' } };
    const text = await post('admin/runners', { ...base, config: { max_running: '8' } });
    expect(await pointer(text)).toBe('/config/max_running');
    const unknown = await post('admin/runners', { ...base, config: { nope: 'x' } });
    expect(await pointer(unknown)).toBe('/config/nope');
    const ok = await post('admin/runners', { ...base, config: { max_running: 8 } });
    expect(ok.status).toBe(201);
    expect((await json<Runner>(ok)).config).toEqual({ max_running: 8 });
  });

  it('accepts a nested file reference', async () => {
    const ok = await post('admin/runners', {
      name: 'k8s-eu',
      kind: 'k8s',
      config: { image_stable: 'registry.example/threads:1' },
      secret_refs: { kubeconfig: 'file:clusters/eu.kubeconfig' },
    });
    expect(ok.status).toBe(201);
  });
});

describe('mock runners: secrets (OS4b-5)', () => {
  const names = async (name: string) =>
    json<{ names: string[] }>(await request(`admin/runners/${name}/secrets`));
  const put = (name: string, secret: string, value: unknown) =>
    request(`admin/runners/${name}/secrets/${secret}`, 'PATCH', { value }, key());
  const del = (name: string, secret: string) =>
    request(`admin/runners/${name}/secrets/${secret}`, 'DELETE', undefined, key());

  it('lists the names sorted and never a value', async () => {
    const staging = await names('k8s-staging');
    expect(staging).toEqual({ names: ['previous-kubeconfig', 'staging-kubeconfig'] });
    expect(JSON.stringify(staging)).not.toContain('value');
    expect(await names('lab-docker')).toEqual({ names: [] });
  });

  it('references store names in the fixtures', async () => {
    expect((await one('k8s-staging')).secret_refs).toEqual({
      kubeconfig: 'store:staging-kubeconfig',
    });
    expect((await one('lab-docker')).secret_refs).toEqual({ host: 'store:lab-docker-host' });
    expect((await one('k8s-prod')).secret_refs).toEqual({ kubeconfig: 'file:k8s-prod.kubeconfig' });
  });

  it('creates and rotates a secret with 204', async () => {
    expect((await put('lab-docker', 'lab-docker-host', 'tcp://lab.example:2376')).status).toBe(204);
    expect(await names('lab-docker')).toEqual({ names: ['lab-docker-host'] });
    expect((await put('lab-docker', 'lab-docker-host', 'tcp://lab.example:2377')).status).toBe(204);
    expect(await names('lab-docker')).toEqual({ names: ['lab-docker-host'] });
  });

  it('deletes with 204, also when none was set', async () => {
    expect((await del('k8s-staging', 'previous-kubeconfig')).status).toBe(204);
    expect(await names('k8s-staging')).toEqual({ names: ['staging-kubeconfig'] });
    expect((await del('k8s-staging', 'previous-kubeconfig')).status).toBe(204);
  });

  it('answers 404 for an unknown runner', async () => {
    expect((await request('admin/runners/nope/secrets')).status).toBe(404);
    expect((await put('nope', 'a', 'x')).status).toBe(404);
    expect((await del('nope', 'a')).status).toBe(404);
  });

  it('is for administrators only', async () => {
    endMockSession();
    startMockSession(tom);
    expect((await request('admin/runners/k8s-staging/secrets')).status).toBe(403);
    expect((await put('k8s-staging', 'a', 'x')).status).toBe(403);
    expect((await del('k8s-staging', 'previous-kubeconfig')).status).toBe(403);
  });

  it('asks for a recent sign-in on a write', async () => {
    mockState.stepUpRequired = true;
    const refused = await put('lab-docker', 'lab-docker-host', 'x');
    expect(refused.status).toBe(403);
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
    expect((await del('k8s-staging', 'previous-kubeconfig')).status).toBe(403);
    expect(await names('lab-docker')).toEqual({ names: [] });
    expect(await names('k8s-staging')).toEqual({
      names: ['previous-kubeconfig', 'staging-kubeconfig'],
    });
  });

  it('refuses an empty value, an oversized value and a bad name with 422', async () => {
    expect((await put('lab-docker', 'a', '')).status).toBe(422);
    expect((await put('lab-docker', 'a', 'x'.repeat(65537))).status).toBe(422);
    expect((await put('lab-docker', 'a', 5)).status).toBe(422);
    expect((await put('lab-docker', 'Bad_Name', 'x')).status).toBe(422);
    expect(await names('lab-docker')).toEqual({ names: [] });
  });

  it('logs the path of a write but never the value', async () => {
    await put('lab-docker', 'lab-docker-host', 'tcp://lab.example:2376');
    const last = mockRunners.writes.at(-1);
    expect(last).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/admin/runners/lab-docker/secrets/lab-docker-host',
      body: { value: '<redacted>' },
    });
    expect(JSON.stringify(mockRunners.writes)).not.toContain('lab.example:2376');
  });

  it('accepts store:NAME as a reference and refuses a bad one', async () => {
    const base = { name: 'box', kind: 'docker' };
    const bad = await post('admin/runners', { ...base, secret_refs: { host: 'store:Bad Name' } });
    expect(bad.status).toBe(422);
    const ok = await post('admin/runners', { ...base, secret_refs: { host: 'store:box-host' } });
    expect(ok.status).toBe(201);
  });
});

interface Pairing {
  id: string;
  state: string;
  profile: string;
  adopting: boolean;
  fingerprint: string;
  hostname: string;
  address: string | null;
  confirmed_by: string | null;
}
interface WithPairing extends Runner {
  pairing: { id: string; state: string; fingerprint: string; hostname: string } | null;
}
const PAIRINGS = 'admin/runner-pairings';
const pair = (body: Record<string, unknown>) =>
  post(PAIRINGS, { address: '192.168.1.40', code: MOCK_PAIRING_CODE, ...body });

describe('mock runner pairing (OV4b)', () => {
  it('shows the pairing of a runner: pending, adopting and confirmed', async () => {
    const attic = await json<WithPairing>(await request('admin/runners/attic-server'));
    expect(attic.pairing).toMatchObject({
      state: 'pending',
      hostname: 'attic-server',
      fingerprint: PAIRING_FINGERPRINTS.b,
    });
    const studio = await json<WithPairing>(await request('admin/runners/studio-mini'));
    expect(studio.pairing).toMatchObject({
      state: 'confirmed',
      fingerprint: PAIRING_FINGERPRINTS.c,
    });
    const lab = await json<WithPairing>(await request('admin/runners/lab-docker'));
    expect(lab.pairing).toBeNull();
    const all = await json<{ pairings: Pairing[] }>(await request(PAIRINGS));
    expect(all.pairings.map((p) => [p.profile, p.state, p.adopting])).toEqual([
      ['attic-server', 'pending', false],
      ['build-docker', 'pending', true],
      ['studio-mini', 'confirmed', false],
      ['edge-arm', 'confirmed', false],
      ['garage-nuc', 'confirmed', false],
    ]);
    expect(all.pairings[2]?.confirmed_by).toBe(maya);
  });

  it('discovers the two machines of the mockup', async () => {
    const found = await json<{ machines: { hostname: string; address: string }[] }>(
      await post(`${PAIRINGS}:discover`),
    );
    expect(found.machines.map((m) => [m.hostname, m.address])).toEqual([
      ['build-box', '192.168.1.40'],
      ['attic-server', '192.168.1.52'],
    ]);
  });

  it('pairs a new machine as a disabled runner with a pending pairing', async () => {
    const created = await pair({ name: 'build-box' });
    expect(created.status).toBe(201);
    const pairing = await json<Pairing>(created);
    expect(pairing).toMatchObject({
      state: 'pending',
      profile: 'build-box',
      adopting: false,
      hostname: 'build-box',
      fingerprint: PAIRING_FINGERPRINTS.a,
    });
    const runner = await json<WithPairing>(await request('admin/runners/build-box'));
    expect(runner).toMatchObject({ enabled: false, pairing: { id: pairing.id } });
  });

  it('takes the name from the hostname, and accepts the code however it is typed', async () => {
    const created = await post(PAIRINGS, {
      address: '192.168.1.40',
      code: ` ${MOCK_PAIRING_CODE.toLowerCase().replace('-', ' ')} `,
    });
    expect(created.status).toBe(201);
    expect((await json<Pairing>(created)).profile).toBe('build-box');
  });

  it('adopts an existing docker runner without touching it', async () => {
    const created = await pair({ adopt: 'lab-docker' });
    expect(created.status).toBe(201);
    expect(await json<Pairing>(created)).toMatchObject({ profile: 'lab-docker', adopting: true });
    expect((await list()).items).toHaveLength(14);
  });

  it('refuses a wrong code with the reason, a limited code with 429, a missing machine with 502', async () => {
    const wrong = await pair({ code: 'AAAAA-BBBBB' });
    expect(wrong.status).toBe(422);
    expect((await json<Problem>(wrong)).reason).toBe('pairing_code_invalid');
    const limited = await pair({ code: MOCK_LIMITED_CODE });
    expect(limited.status).toBe(429);
    expect((await json<Problem>(limited)).code).toBe('rate_limited');
    const away = await post(PAIRINGS, { address: 'down.example', code: MOCK_PAIRING_CODE });
    expect((await json<Problem>(away)).reason).toBe('machine_unreachable');
    expect((await list()).items).toHaveLength(14);
  });

  it('refuses a taken name and an unreachable core address', async () => {
    const taken = await pair({ name: 'lab-docker' });
    expect(taken.status).toBe(409);
    mockRunners.pairingUnavailable = true;
    const off = await pair({ name: 'fresh-box' });
    expect(off.status).toBe(503);
    expect((await json<Problem>(off)).reason).toBe('pairing_unavailable');
  });

  it('refuses a name together with a runner to adopt, as the server does', async () => {
    const both = await pair({ name: 'fresh-box', adopt: 'lab-docker' });
    expect(both.status).toBe(422);
    const problem = await json<Problem>(both);
    expect(problem.errors?.[0]?.pointer).toBe('/adopt');
    expect(mockRunners.pairings).toHaveLength(5);
    expect((await pair({ adopt: 'lab-docker' })).status).toBe(201);
  });

  it('refuses to adopt an unpaired runner (OV4e)', async () => {
    seedRunnerStates();
    const refused = await pair({ adopt: 'old-lab' });
    expect(refused.status).toBe(409);
    expect((await json<Problem>(refused)).reason).toBe('runner_retired');
  });

  it('asks for a recent sign-in', async () => {
    mockState.stepUpRequired = true;
    const refused = await pair({ name: 'fresh-box' });
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
    mockState.stepUpRequired = false;
  });

  it('confirms with the shown fingerprint only, and does not enable the runner', async () => {
    const id = mockRunners.pairings[0]?.id ?? '';
    const wrong = await post(`${PAIRINGS}/${id}:confirm`, { fingerprint: PAIRING_FINGERPRINTS.a });
    expect(wrong.status).toBe(409);
    expect((await json<Problem>(wrong)).reason).toBe('fingerprint_mismatch');
    const done = await post(`${PAIRINGS}/${id}:confirm`, { fingerprint: PAIRING_FINGERPRINTS.b });
    expect(await json<Pairing>(done)).toMatchObject({ state: 'confirmed', confirmed_by: maya });
    const runner = await one('attic-server');
    expect(runner.enabled).toBe(false);
    const again = await post(`${PAIRINGS}/${id}:confirm`, { fingerprint: PAIRING_FINGERPRINTS.b });
    expect((await json<Problem>(again)).reason).toBe('pairing_not_pending');
  });

  it('refuses to enable a runner whose pairing is waiting, until it is confirmed', async () => {
    const refused = await post('admin/runners/attic-server:enable', { acknowledge: true });
    expect(refused.status).toBe(409);
    expect((await json<Problem>(refused)).reason).toBe('runner_unconfirmed');
    const id = mockRunners.pairings[0]?.id ?? '';
    await post(`${PAIRINGS}/${id}:confirm`, { fingerprint: PAIRING_FINGERPRINTS.b });
    expect((await post('admin/runners/attic-server:enable', { acknowledge: true })).status).toBe(
      200,
    );
  });

  it('cancels a pairing: a new runner goes, an adopted one stays', async () => {
    const [attic, build] = mockRunners.pairings;
    const gone = await post(`${PAIRINGS}/${attic?.id ?? ''}:cancel`);
    expect((await json<Pairing>(gone)).state).toBe('cancelled');
    expect((await request('admin/runners/attic-server')).status).toBe(404);
    await post(`${PAIRINGS}/${build?.id ?? ''}:cancel`);
    expect(
      (await json<WithPairing>(await request('admin/runners/build-docker'))).pairing,
    ).toBeNull();
  });

  it('creates a one-time token with the cloud-init block and the install command', async () => {
    const made = await post('admin/runner-pairing-tokens', {});
    expect(made.status).toBe(201);
    const token = await json<{
      token: string;
      expires_at: string;
      cloud_init: string;
      install_command: string;
    }>(made);
    expect(token.token).toMatch(/^wrpt_pair_/);
    expect(Date.parse(token.expires_at) - Date.now()).toBeGreaterThan(59 * 60 * 1000);
    expect(token.cloud_init).toContain('#cloud-config');
    expect(token.cloud_init).toContain(token.token);
    expect(token.install_command).toContain('wrapt-install.sh');
  });

  it('serves the installer command, or null when the server lacks its artifacts', async () => {
    const shown = await json<{ install_command: string | null }>(
      await request('admin/runner-pairing-installer'),
    );
    expect(shown.install_command).toMatch(/^curl -fsSL https:\/\/wrapt\.example\/.* --runner /);
    expect(shown.install_command).toMatch(/--sandbox-sha256 [0-9a-f]{64} /);
    expect(shown.install_command).toMatch(
      /--thread-image registry\.example\/.*@sha256:[0-9a-f]{64}$/,
    );
    mockRunners.installerUnavailable = true;
    const none = await json<{ install_command: string | null }>(
      await request('admin/runner-pairing-installer'),
    );
    expect(none.install_command).toBeNull();
  });

  it('is for administrators only', async () => {
    endMockSession();
    startMockSession(tom);
    expect((await request('admin/runner-pairing-installer')).status).toBe(403);
    expect((await request(PAIRINGS)).status).toBe(403);
    expect((await post(`${PAIRINGS}:discover`)).status).toBe(403);
    expect((await pair({})).status).toBe(403);
  });
});

describe('mock runners: state, drain and unpair (OV4e)', () => {
  interface Profile extends Runner {
    state: string;
    draining_since?: string | null;
    retired_at?: string | null;
    signout_pending?: boolean;
  }
  const profile = async (name: string) => json<Profile>(await request(`admin/runners/${name}`));

  it('reads one state per runner, seeded for every state of the mockup', async () => {
    seedRunnerStates();
    const states = Object.fromEntries(
      (await json<{ items: Profile[] }>(await request('admin/runners'))).items.map((r) => [
        r.name,
        r.state,
      ]),
    );
    expect(states).toEqual({
      default: 'online',
      'k8s-prod': 'online',
      'lab-docker': 'disabled',
      'k8s-staging': 'offline',
      'attic-server': 'disabled',
      'build-docker': 'disabled',
      'studio-mini': 'online',
      'garage-nuc': 'offline',
      'mac-mini': 'draining',
      'build-box': 'full',
      'edge-arm': 'never_seen',
      'old-lab': 'retired',
      // The cloud runners' servers (OV4d): three live ones and the retired one.
      'do-build-1': 'online',
      'do-build-2': 'online',
      'aws-ci-1': 'online',
      'do-ann-1': 'online',
      'do-old-1': 'retired',
    });
    expect((await profile('old-lab')).signout_pending).toBe(true);
    expect((await profile('mac-mini')).draining_since).toBe('2026-12-02T14:02:00.000Z');
  });

  it('drains an enabled runner, idempotently, and :enable ends the drain', async () => {
    const first = await json<Profile>(await post('admin/runners/k8s-prod:drain'));
    expect(first.state).toBe('draining');
    expect(first.draining_since).toBeTruthy();
    const second = await json<Profile>(await post('admin/runners/k8s-prod:drain'));
    expect(second.draining_since).toBe(first.draining_since);
    const ended = await json<Profile>(await post('admin/runners/k8s-prod:enable'));
    expect(ended.state).toBe('online');
    expect(ended.draining_since).toBeNull();
  });

  it('refuses to drain a disabled or an unpaired runner, and asks for a sign-in', async () => {
    seedRunnerStates();
    const disabled = await post('admin/runners/lab-docker:drain');
    expect(disabled.status).toBe(409);
    expect((await json<Problem>(disabled)).reason).toBe('runner_not_enabled');
    const retired = await post('admin/runners/old-lab:drain');
    expect((await json<Problem>(retired)).reason).toBe('runner_retired');
    mockState.stepUpRequired = true;
    const refused = await post('admin/runners/k8s-prod:drain');
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
  });

  it('refuses to unpair while threads run on it, and names the count', async () => {
    const refused = await post('admin/runners/default:unpair');
    expect(refused.status).toBe(409);
    const problem = await json<Problem & { detail: string }>(refused);
    expect(problem.reason).toBe('runner_in_use');
    expect(problem.detail).toBe('Drain it first: 2 threads are running');
  });

  it('retires an idle runner for good, and every later change is refused', async () => {
    const done = await json<Profile>(await post('admin/runners/k8s-staging:unpair'));
    expect(done).toMatchObject({ state: 'retired', enabled: false, signout_pending: false });
    expect(done.retired_at).toBeTruthy();
    for (const path of ['k8s-staging:enable', 'k8s-staging:drain', 'k8s-staging:disable']) {
      const refused = await post(`admin/runners/${path}`);
      expect((await json<Problem>(refused)).reason).toBe('runner_retired');
    }
    const asDefault = await post('admin/runners:setDefault', { name: 'k8s-staging' });
    expect((await json<Problem>(asDefault)).reason).toBe('runner_retired');
  });

  it('leaves the sign-out pending when it fails, and :unpair again retries it', async () => {
    mockRunners.signoutFails = true;
    expect(
      (await json<Profile>(await post('admin/runners/k8s-staging:unpair'))).signout_pending,
    ).toBe(true);
    expect(
      (await json<Profile>(await post('admin/runners/k8s-staging:unpair'))).signout_pending,
    ).toBe(true);
    mockRunners.signoutFails = false;
    expect(
      (await json<Profile>(await post('admin/runners/k8s-staging:unpair'))).signout_pending,
    ).toBe(false);
  });

  it('refuses a draining runner as a default, 422 on /name', async () => {
    await post('admin/runners/k8s-prod:drain');
    const refused = await post('admin/runners:setDefault', { name: 'k8s-prod' });
    expect(refused.status).toBe(422);
    expect((await json<Problem>(refused)).errors?.[0]?.pointer).toBe('/name');
  });

  it('serves the choices of a project: open runners and the two defaults', async () => {
    resetMockProjects();
    seedMockupProjects();
    seedRunnerStates();
    await post('admin/runners:setDefault', { name: 'k8s-prod' });
    mockRunners.projectDefaults.set('fernhill', 'mac-mini');
    const choices = await json<{
      items: { name: string; state: string }[];
      instance_default: { name: string; state: string; allowed: boolean } | null;
      project_default: { name: string; state: string } | null;
    }>(await request('threads/runners?project=fernhill'));
    expect(choices.items.map((i) => i.name)).toEqual([
      'default',
      'k8s-prod',
      'k8s-staging',
      'studio-mini',
      'do-build-1',
      'do-build-2',
      'aws-ci-1',
      'do-ann-1',
      'edge-arm',
      'garage-nuc',
      'mac-mini',
      'build-box',
    ]);
    expect(choices.instance_default).toMatchObject({ name: 'k8s-prod', state: 'online' });
    expect(choices.project_default).toMatchObject({ name: 'mac-mini', state: 'draining' });
    const none = await json<{ project_default: unknown }>(
      await request('threads/runners?project=halcyon'),
    );
    expect(none.project_default).toMatchObject({ name: 'k8s-prod' });
  });
});
