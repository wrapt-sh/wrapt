import { describe, expect, it } from 'vitest';
import { addBurstFixtures } from './runner-servers';
import { mockRunners, resetMockRunners } from './runners';
import { endMockSession, mockState, startMockSession } from './state';
import { mockServer, request, tom } from './test-helpers';

mockServer(resetMockRunners);

interface Server {
  id: string;
  name: string;
  provider: string;
  state: string;
  aws_link?: string | null;
  stack_url?: string | null;
  public_ipv4?: string | null;
  created_by?: string | null;
  connection?: { scope: string; owner_name?: string | null; label?: string | null } | null;
  pairing?: { state: string; fingerprint: string } | null;
  profiles: string[];
}
interface Check {
  allowed: boolean;
  purgeable: number;
  profiles: {
    name: string;
    remaining: { thread: string; kind: string; owner?: string | null; holds: string[] }[];
    hidden: { count: number; kind: string }[];
  }[];
}
interface Problem {
  code: string;
  status: number;
  reason?: string;
  detail?: string;
  check?: Check;
  errors?: { pointer: string }[];
}
interface Profile {
  name: string;
  enabled: boolean;
  state: string;
  server?: { id: string; provider: string; state: string } | null;
}

let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `s-${String((counter += 1))}` });
const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const post = (path: string, body: unknown = {}) => request(path, 'POST', body, key());
const servers = async () =>
  (await json<{ servers: Server[] }>(await request('admin/runner-servers'))).servers;
const get = async (id: string) => json<Server>(await request(`admin/runner-servers/${id}`));
const idOf = async (name: string) => (await servers()).find((s) => s.name === name)?.id ?? '';
const profiles = async () =>
  (await json<{ items: Profile[] }>(await request('admin/runners'))).items;

const DO = { provider: 'digitalocean', region: 'fra1', size: 's-2vcpu-4gb' };
const CONNECTION = '019b0000-0000-7000-8000-0000000000c1';

describe('mock runner servers: options and choices', () => {
  it('offers all five choices, a stable address and the two DigitalOcean accounts', async () => {
    const options = await json<{
      choices: { choice: string; available: boolean }[];
      stable_address: boolean;
      digitalocean: { connections: { scope: string; label: string; state: string }[] };
    }>(await request('admin/runner-servers/options'));
    expect(options.choices.map((c) => [c.choice, c.available])).toEqual([
      ['machine', true],
      ['digitalocean', true],
      ['aws', true],
      ['other_provider', true],
      ['kubernetes', true],
    ]);
    expect(options.stable_address).toBe(true);
    expect(options.digitalocean.connections).toMatchObject([
      { scope: 'org', label: 'Example Team (ops@example.com)', state: 'active' },
      { scope: 'user', label: 'Maya Lind (maya@wrapt.example)', state: 'active' },
    ]);
  });

  it('offers three clouds and no other provider when Wrapt has no stable address', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const none = await json<{
      choices: { choice: string; available: boolean; code?: string; reason?: string }[];
      stable_address: boolean;
    }>(await request('admin/runner-servers/options'));
    expect(none.stable_address).toBe(false);
    expect(none.choices.map((c) => [c.choice, c.available])).toEqual([
      ['machine', true],
      ['digitalocean', true],
      ['aws', true],
      ['other_provider', false],
      ['kubernetes', true],
    ]);
    expect(none.choices.find((c) => c.choice === 'other_provider')).toMatchObject({
      code: 'stable_address_needed',
      reason: 'Needs Wrapt on a server with its own address.',
    });
  });

  it('says what the operator still has to set, on this computer or on a server', async () => {
    mockRunners.cloudAvailability = 'no_address_not_set_up';
    const laptop = await json<{
      choices: { choice: string; available: boolean; code?: string; reason?: string }[];
    }>(await request('admin/runner-servers/options'));
    expect(laptop.choices.find((c) => c.choice === 'aws')).toMatchObject({
      available: false,
      code: 'installer_missing',
      reason: 'Not set up on this computer: the operator still has to set aws_installer_url.',
    });
    expect(laptop.choices.find((c) => c.choice === 'digitalocean')?.reason).toBe(
      'Not set up on this computer: the operator still has to set seat_key.',
    );
    mockRunners.cloudAvailability = 'not_set_up';
    const unset = await json<{ choices: { choice: string; available: boolean; code?: string }[] }>(
      await request('admin/runner-servers/options'),
    );
    expect(unset.choices.find((c) => c.choice === 'aws')).toMatchObject({
      available: false,
      code: 'not_set_up',
    });
    expect(unset.choices.find((c) => c.choice === 'other_provider')?.available).toBe(true);
  });

  it('serves the regions and sizes of the mockup', async () => {
    const choices = await json<{
      regions: { slug: string; name: string }[];
      sizes: { slug: string; vcpus: number; memory_mb: number; disk_gb: number }[];
    }>(await request(`admin/runner-servers/digitalocean/choices?connection=${CONNECTION}`));
    expect(choices.regions.map((r) => r.slug)).toEqual(['nyc3', 'sfo3', 'ams3', 'fra1']);
    expect(choices.sizes.map((s) => [s.slug, s.vcpus, s.memory_mb, s.disk_gb])).toEqual([
      ['s-2vcpu-4gb', 2, 4096, 80],
      ['s-4vcpu-8gb', 4, 8192, 160],
      ['s-8vcpu-16gb', 8, 16384, 320],
    ]);
  });

  it('keeps the servers from people who are not administrators', async () => {
    endMockSession();
    startMockSession(tom);
    expect((await request('admin/runner-servers')).status).toBe(403);
    expect((await post('admin/runner-servers', { name: 'x-1', ...DO })).status).toBe(403);
  });
});

describe('mock runner servers: the servers of the mockup', () => {
  it('lists the four servers with the runners each serves', async () => {
    const all = await servers();
    expect(all.map((s) => [s.name, s.provider, s.state, s.profiles])).toEqual([
      ['do-build-1', 'digitalocean', 'running', ['do-build-1', 'do-build-2']],
      ['aws-ci-1', 'aws', 'running', ['aws-ci-1']],
      ['do-ann-1', 'digitalocean', 'running', ['do-ann-1']],
      ['do-old-1', 'digitalocean', 'destroyed', ['do-old-1']],
    ]);
    expect(all[0]).toMatchObject({
      created_by: 'Tom Becker',
      connection: { scope: 'org' },
      pairing: { state: 'confirmed' },
    });
    expect(all[1]?.stack_url).toMatch(/^https:\/\/console\.aws\.example\//);
    expect(all[2]?.connection).toMatchObject({ scope: 'user', owner_name: 'Ines Moreau' });
  });

  it('reads one server and answers 404 for another', async () => {
    expect((await get(await idOf('do-ann-1'))).name).toBe('do-ann-1');
    const missing = await request('admin/runner-servers/019b0000-0000-7000-8000-00000000ffff');
    expect(missing.status).toBe(404);
  });

  it('puts the served runners in the runner list with their server', async () => {
    const all = await profiles();
    const by = Object.fromEntries(all.map((p) => [p.name, p]));
    expect(by['do-build-1']?.server).toMatchObject({ provider: 'digitalocean', state: 'running' });
    expect(by['do-build-2']?.server?.id).toBe(by['do-build-1']?.server?.id);
    expect(by['aws-ci-1']?.server?.provider).toBe('aws');
    expect(by['do-old-1']).toMatchObject({ enabled: false, state: 'retired' });
    expect(by['do-old-1']?.server?.state).toBe('destroyed');
    expect(by['default']?.server ?? null).toBeNull();
  });
});

describe('mock runner servers: creating', () => {
  it('answers 202 requested, then each read moves the server one state on, to a pending pairing', async () => {
    const created = await post('admin/runner-servers', {
      ...DO,
      name: 'do-build-3',
      connection: CONNECTION,
    });
    expect(created.status).toBe(202);
    const server = await json<Server>(created);
    expect(server).toMatchObject({
      name: 'do-build-3',
      state: 'requested',
      provider: 'digitalocean',
    });
    expect(server.aws_link ?? null).toBeNull();
    // A profile joins a server only when its machine pairs (plan D7, `cloud_server_member`), so
    // until then the list has it with no profile and Admin > Runners shows its note.
    expect(server.profiles).toEqual([]);
    expect((await servers()).find((s) => s.name === 'do-build-3')?.profiles).toEqual([]);
    expect((await get(server.id)).state).toBe('creating');
    const running = await get(server.id);
    expect(running.state).toBe('running');
    expect(running.profiles).toEqual([]);
    expect(running.pairing ?? null).toBeNull();
    expect(running.public_ipv4).toMatch(/^203\.0\.113\./);
    const paired = await get(server.id);
    expect(paired).toMatchObject({ state: 'running', profiles: ['do-build-3'] });
    expect(paired.pairing).toMatchObject({ state: 'pending' });
    expect(paired.pairing?.fingerprint).toMatch(/^SHA256:/);
    expect((await get(server.id)).pairing?.state).toBe('pending');
    // The pairing is a real one: the pairings list has it for a new, disabled runner.
    const pairings = await json<{
      pairings: { profile: string; state: string; fingerprint: string }[];
    }>(await request('admin/runner-pairings'));
    expect(pairings.pairings.find((p) => p.profile === 'do-build-3')).toMatchObject({
      state: 'pending',
      fingerprint: paired.pairing?.fingerprint,
    });
    const runner = (await profiles()).find((p) => p.name === 'do-build-3');
    expect(runner).toMatchObject({ enabled: false, server: { id: server.id, state: 'running' } });
    const check = await json<Check>(
      await request(`admin/runner-servers/${server.id}/destroy-check`),
    );
    expect(check.profiles.map((p) => p.name)).toEqual(['do-build-3']);
  });

  it('a server that has not paired has nothing on it to check before it is destroyed', async () => {
    const created = await post('admin/runner-servers', {
      ...DO,
      name: 'do-build-3',
      connection: CONNECTION,
    });
    const server = await json<Server>(created);
    const check = await json<Check>(
      await request(`admin/runner-servers/${server.id}/destroy-check`),
    );
    expect(check).toMatchObject({ allowed: true, purgeable: 0, profiles: [] });
  });

  it('refuses a name a runner or a live server already has, with 409', async () => {
    const taken = await post('admin/runner-servers', {
      ...DO,
      name: 'lab-docker',
      connection: CONNECTION,
    });
    expect(taken.status).toBe(409);
    expect((await json<Problem>(taken)).code).toBe('conflict');
    await post('admin/runner-servers', { ...DO, name: 'once-1', connection: CONNECTION });
    const twice = await post('admin/runner-servers', {
      ...DO,
      name: 'once-1',
      connection: CONNECTION,
    });
    expect(twice.status).toBe(409);
  });

  it('refuses a bad name or a missing account with 422 pointers', async () => {
    const bad = await post('admin/runner-servers', {
      ...DO,
      name: 'Bad Name',
      connection: CONNECTION,
    });
    expect(bad.status).toBe(422);
    expect((await json<Problem>(bad)).errors?.[0]?.pointer).toBe('/name');
    const none = await post('admin/runner-servers', { ...DO, name: 'no-account-1' });
    expect((await json<Problem>(none)).errors?.[0]?.pointer).toBe('/connection');
  });

  it('refuses the size DigitalOcean does not offer in New York, in the provider’s words', async () => {
    const refused = await post('admin/runner-servers', {
      provider: 'digitalocean',
      name: 'big-1',
      region: 'nyc3',
      size: 's-8vcpu-16gb',
      connection: CONNECTION,
    });
    expect(refused.status).toBe(422);
    expect(await json<Problem>(refused)).toMatchObject({
      reason: 'cloud_refused',
      detail: 'DigitalOcean does not offer this size in this region.',
    });
    expect((await servers()).some((s) => s.name === 'big-1')).toBe(false);
  });

  it('answers the other cloud errors a test asks for, and creates nothing', async () => {
    for (const [error, status, reason] of [
      ['reauth', 409, 'cloud_reauth_needed'],
      ['rate_limited', 429, 'cloud_rate_limited'],
      ['unreachable', 502, 'cloud_unreachable'],
    ] as const) {
      mockRunners.cloudError = error;
      const refused = await post('admin/runner-servers', {
        ...DO,
        name: 'err-1',
        connection: CONNECTION,
      });
      expect([refused.status, (await json<Problem>(refused)).reason]).toEqual([status, reason]);
    }
    expect((await servers()).some((s) => s.name === 'err-1')).toBe(false);
  });

  it('settles a server that was asked to fail as failed, with its error', async () => {
    mockRunners.cloudError = 'failed';
    const created = await json<Server>(
      await post('admin/runner-servers', { ...DO, name: 'bad-1', connection: CONNECTION }),
    );
    const failed = await json<Server & { error?: string }>(
      await request(`admin/runner-servers/${created.id}`),
    );
    expect(failed.state).toBe('failed');
    expect(failed.error).toBe('DigitalOcean did not create the server.');
  });

  it('answers AWS with 201 and a link that is shown once', async () => {
    const created = await post('admin/runner-servers', {
      provider: 'aws',
      name: 'aws-ci-2',
      region: 'eu-west-1',
      instance_type: 't3.large',
    });
    expect(created.status).toBe(201);
    expect(created.headers.get('Cache-Control')).toBe('no-store');
    const server = await json<Server>(created);
    expect(server.state).toBe('requested');
    expect(server.profiles).toEqual([]);
    expect(server.aws_link).toMatch(/^https:\/\/console\.aws\.example\//);
    expect(server.aws_link).toContain('aws-ci-2');
    expect((await get(server.id)).aws_link ?? null).toBeNull();
  });

  it('serves the Helm line with the token in a file, never in the line', async () => {
    const token = await json<{ token: string; helm_command: string; expires_at: string }>(
      await post('admin/runner-pairing-tokens:helm', { name: 'k8s-build' }),
    );
    expect(token.helm_command).toContain('--set-file pairingToken=wrapt-pairing-token');
    expect(token.helm_command).toContain('helm install wrapt-runner-k8s-build');
    expect(token.helm_command).not.toContain(token.token);
    expect(token.token).toMatch(/^wrpt_pair_/);
    mockState.stepUpRequired = true;
    const refused = await post('admin/runner-pairing-tokens:helm', {});
    expect((await json<Problem>(refused)).code).toBe('step_up_required');
  });

  it('records the writes, with the keys that were sent', async () => {
    await post('admin/runner-servers', { ...DO, name: 'logged-1', connection: CONNECTION });
    const last = mockRunners.writes.at(-1);
    expect(last).toMatchObject({ method: 'POST', path: '/api/v1/admin/runner-servers' });
    expect(last?.idempotencyKey).toMatch(/^s-/);
  });
});

describe('mock runner servers: what a server still holds', () => {
  it('lists, per runner, the threads and the work they keep, with the ones nobody may open counted', async () => {
    const check = await json<Check>(
      await request(`admin/runner-servers/${await idOf('do-build-1')}/destroy-check`),
    );
    expect(check.allowed).toBe(false);
    const first = check.profiles.find((p) => p.name === 'do-build-1');
    expect(
      first?.remaining.filter((r) => r.kind === 'active').map((r) => [r.thread, r.owner]),
    ).toEqual([
      ['TH-212', 'Maya Lind'],
      ['TH-208', 'Tom Becker'],
    ]);
    expect(first?.remaining.filter((r) => r.kind === 'held').map((r) => r.thread)).toEqual([
      'TH-190',
    ]);
    expect(first?.hidden).toEqual([{ count: 2, kind: 'kept' }]);
    expect(check.purgeable).toBeGreaterThan(0);
  });

  it('turns kept work into purging, and the next check clears it while held work and threads stay', async () => {
    const id = await idOf('do-build-1');
    const before = await json<Check>(await request(`admin/runner-servers/${id}/destroy-check`));
    expect(before.purgeable).toBe(6);
    const purged = await json<Check>(await post(`admin/runner-servers/${id}:purge`));
    expect(purged.allowed).toBe(false);
    expect(purged.purgeable).toBe(0);
    expect(
      purged.profiles.find((p) => p.name === 'do-build-2')?.remaining.map((r) => r.kind),
    ).toEqual(['purging']);
    const after = await json<Check>(await request(`admin/runner-servers/${id}/destroy-check`));
    expect(after.allowed).toBe(false);
    expect(after.profiles.find((p) => p.name === 'do-build-2')?.remaining).toEqual([]);
    expect(
      after.profiles.find((p) => p.name === 'do-build-1')?.remaining.map((r) => r.kind),
    ).toEqual(['active', 'active', 'held']);
  });

  it('refuses to destroy while anything remains, with the check in the answer', async () => {
    const refused = await post(`admin/runner-servers/${await idOf('aws-ci-1')}:destroy`, {
      mode: 'manual',
    });
    expect(refused.status).toBe(409);
    const problem = await json<Problem>(refused);
    expect(problem.reason).toBe('server_in_use');
    expect(problem.check?.allowed).toBe(false);
    expect(problem.check?.profiles[0]?.name).toBe('aws-ci-1');
  });

  it('refuses another person’s DigitalOcean account for a destroy at the provider, with 403', async () => {
    const refused = await post(`admin/runner-servers/${await idOf('do-ann-1')}:destroy`, {
      mode: 'provider',
    });
    expect(refused.status).toBe(403);
    expect((await json<Problem>(refused)).reason).toBe('cloud_connection_not_yours');
  });

  it('refuses a destroy at AWS, which the person does in AWS', async () => {
    const refused = await post(`admin/runner-servers/${await idOf('aws-ci-1')}:destroy`, {
      mode: 'provider',
    });
    expect(refused.status).toBe(422);
    expect((await json<Problem>(refused)).errors?.[0]?.pointer).toBe('/mode');
  });

  it('destroys a clear server at the provider, retires its runners, and answers again with the same server', async () => {
    const created = await json<Server>(
      await post('admin/runner-servers', { ...DO, name: 'tidy-1', connection: CONNECTION }),
    );
    for (let i = 0; i < 3; i += 1) await get(created.id);
    const destroyed = await json<Server & { destroyed_by?: string | null }>(
      await post(`admin/runner-servers/${created.id}:destroy`, { mode: 'provider' }),
    );
    expect(destroyed).toMatchObject({ state: 'destroyed', destroyed_by: 'Maya Lind' });
    const runner = (await profiles()).find((p) => p.name === 'tidy-1');
    expect(runner).toMatchObject({
      state: 'retired',
      enabled: false,
      server: { state: 'destroyed' },
    });
    const again = await post(`admin/runner-servers/${created.id}:destroy`, { mode: 'provider' });
    expect(again.status).toBe(200);
    expect((await json<Server>(again)).state).toBe('destroyed');
  });

  it('releases a clear server the person deletes themselves', async () => {
    const created = await json<Server>(
      await post('admin/runner-servers', { ...DO, name: 'mine-1', connection: CONNECTION }),
    );
    for (let i = 0; i < 3; i += 1) await get(created.id);
    const released = await json<Server>(
      await post(`admin/runner-servers/${created.id}:destroy`, { mode: 'manual' }),
    );
    expect(released.state).toBe('released');
    expect((await get(created.id)).state).toBe('released');
  });

  it('leaves a server that is already being destroyed as it is for a provider destroy, and releases it for a manual one', async () => {
    const held = mockRunners.servers.find((s) => s.view.name === 'do-build-1');
    if (!held) throw new Error('do-build-1');
    held.work = held.view.profiles.map((name) => ({ name, remaining: [], hidden: [] }));
    held.view = { ...held.view, state: 'destroying', error: 'DigitalOcean did not answer.' };
    const path = `admin/runner-servers/${held.view.id}:destroy`;
    const same = await post(path, { mode: 'provider' });
    expect(same.status).toBe(200);
    expect((await json<Server>(same)).state).toBe('destroying');
    expect((await profiles()).find((p) => p.name === 'do-build-1')?.state).not.toBe('retired');
    const released = await post(path, { mode: 'manual' });
    expect((await json<Server>(released)).state).toBe('released');
    expect((await profiles()).find((p) => p.name === 'do-build-1')?.state).toBe('retired');
  });

  it('destroys the server of a runner that was unpaired and left it running', async () => {
    const left = mockRunners.servers.find((s) => s.view.name === 'do-old-1');
    if (!left) throw new Error('do-old-1');
    left.view = { ...left.view, state: 'running', destroyed_at: null, destroyed_by: null };
    const destroyed = await post(`admin/runner-servers/${left.view.id}:destroy`, {
      mode: 'provider',
    });
    expect((await json<Server>(destroyed)).state).toBe('destroyed');
    expect((await profiles()).find((p) => p.name === 'do-old-1')?.state).toBe('retired');
  });

  it('answers a check for a server it does not have with 404, and a bad mode with 422', async () => {
    const id = '019b0000-0000-7000-8000-00000000ffff';
    expect((await request(`admin/runner-servers/${id}/destroy-check`)).status).toBe(404);
    expect((await post(`admin/runner-servers/${id}:purge`)).status).toBe(404);
    const bad = await post(`admin/runner-servers/${await idOf('do-ann-1')}:destroy`, { mode: 'x' });
    expect(bad.status).toBe(422);
  });
});

describe('mock runner servers: unpairing a runner whose server holds work', () => {
  it('refuses with 409 server_in_use for a runner on a server that still holds work', async () => {
    const refused = await post('admin/runners/do-build-2:unpair');
    expect(refused.status).toBe(409);
    expect((await json<Problem>(refused)).reason).toBe('server_in_use');
    expect((await profiles()).find((p) => p.name === 'do-build-2')?.state).not.toBe('retired');
  });

  it('lets a runner go once its server holds nothing for it, and leaves other runners to the runner mock', async () => {
    const id = await idOf('do-build-1');
    await post(`admin/runner-servers/${id}:purge`);
    await request(`admin/runner-servers/${id}/destroy-check`);
    const done = await post('admin/runners/do-build-2:unpair');
    expect(done.status).toBe(200);
    expect((await json<Profile>(done)).state).toBe('retired');
    const staging = await post('admin/runners/k8s-staging:unpair');
    expect((await json<Profile>(staging)).state).toBe('retired');
  });

  it('still asks for a recent sign-in first', async () => {
    mockState.stepUpRequired = true;
    const asked = await post('admin/runners/do-build-1:unpair');
    expect((await json<Problem>(asked)).code).toBe('step_up_required');
  });
});

describe('mock runner servers: without a stable address', () => {
  interface Join {
    token_id: string;
    address?: string | null;
    state: string;
    expires_at: string;
  }
  const AWS = { provider: 'aws', region: 'eu-west-1', instance_type: 't3.large' };

  it('gives a DigitalOcean server its firewall port and an AWS server a join', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const made = await json<Server & { firewall_port?: number; join?: Join }>(
      await post('admin/runner-servers', { ...DO, name: 'do-lap-1', connection: CONNECTION }),
    );
    expect(made.firewall_port).toBe(8097);
    expect(made.join).toBeUndefined();
    const aws = await json<Server & { join?: Join }>(
      await post('admin/runner-servers', { ...AWS, name: 'aws-lap-1' }),
    );
    expect(aws.join).toMatchObject({ state: 'waiting' });
    expect(aws.join?.address ?? null).toBeNull();
  });

  it('sets the address of a join, with port 8097 when none is typed, and reads it back', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const aws = await json<Server & { join?: Join }>(
      await post('admin/runner-servers', { ...AWS, name: 'aws-lap-2' }),
    );
    const id = aws.join?.token_id ?? '';
    const set = await post(`admin/runner-pairing-tokens/${id}:address`, {
      address: ' 198.51.100.20 ',
    });
    expect(await json<Join>(set)).toMatchObject({
      token_id: id,
      address: '198.51.100.20:8097',
      state: 'waiting',
    });
    const read = await json<Join>(await request(`admin/runner-pairing-tokens/${id}/join`));
    expect(read.address).toBe('198.51.100.20:8097');
    const again = await json<Join>(
      await post(`admin/runner-pairing-tokens/${id}:address`, { address: 'box.example:9000' }),
    );
    expect(again.address).toBe('box.example:9000');
    // Setting the address leaves the server where it was (a read would move it on: `advance`).
    expect(mockRunners.servers.find((s) => s.view.id === aws.id)?.view.state).toBe('requested');
  });

  it('refuses an address that is not a host, a token that is unknown or used, and no sign-in', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const aws = await json<Server & { join?: Join }>(
      await post('admin/runner-servers', { ...AWS, name: 'aws-lap-3' }),
    );
    const id = aws.join?.token_id ?? '';
    const bad = await post(`admin/runner-pairing-tokens/${id}:address`, { address: 'not a host' });
    expect(bad.status).toBe(422);
    expect((await json<Problem>(bad)).errors?.[0]?.pointer).toBe('/address');
    const missing = await post(
      'admin/runner-pairing-tokens/019b0000-0000-7000-8000-00000000ffff:address',
      { address: '198.51.100.20' },
    );
    expect(missing.status).toBe(404);
    const held = mockRunners.joins.get(id);
    if (held) mockRunners.joins.set(id, { ...held, state: 'expired' });
    const used = await post(`admin/runner-pairing-tokens/${id}:address`, {
      address: '198.51.100.20',
    });
    expect(used.status).toBe(409);
    mockState.stepUpRequired = true;
    const stepUp = await post(`admin/runner-pairing-tokens/${id}:address`, {
      address: '198.51.100.20',
    });
    expect((await json<Problem>(stepUp)).code).toBe('step_up_required');
  });

  it('gives the Helm token an id and the laptop line, with no server in it', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const token = await json<{ id?: string; helm_command: string }>(
      await post('admin/runner-pairing-tokens:helm', { name: 'k8s-lap' }),
    );
    expect(token.id).toBeTruthy();
    expect(token.helm_command).toContain('--set linkService=LoadBalancer');
    expect(token.helm_command).not.toContain('--set server=');
    expect(mockRunners.joins.has(token.id ?? '')).toBe(true);
  });
});

describe('mock runner servers: temporary runners', () => {
  interface Usage {
    as_of: string;
    busy_threads?: number | null;
    idle_since?: string | null;
    cost_so_far?: number | null;
    cost_state?: string | null;
  }
  type Burst = Server & { burst?: boolean; usage?: Usage | null };

  it('has none in the default world, so the permanent servers keep their shape', async () => {
    const list = (await servers()) as Burst[];
    expect(list.some((s) => s.burst === true)).toBe(false);
    expect(list.some((s) => s.usage !== undefined)).toBe(false);
  });

  it('adds six temporary servers, with usage, and their runners with the server ref', async () => {
    addBurstFixtures();
    const list = (await servers()) as Burst[];
    const burst = list.filter((s) => s.burst === true);
    expect(burst.map((s) => [s.name, s.state])).toEqual([
      ['burst-1', 'running'],
      ['burst-2', 'running'],
      ['burst-3', 'running'],
      ['burst-aws-1', 'running'],
      ['burst-rel-1', 'released'],
      ['burst-old', 'destroyed'],
    ]);
    expect(burst.find((s) => s.name === 'burst-2')?.usage).toMatchObject({ busy_threads: 2 });
    expect(burst.find((s) => s.name === 'burst-rel-1')?.usage).toMatchObject({
      cost_state: 'at_least',
    });
    expect(burst.find((s) => s.name === 'burst-aws-1')?.usage?.cost_so_far).toBeUndefined();
    const runner = (await profiles()).find((p) => p.name === 'burst-1') as
      (Profile & { server?: { burst?: boolean } | null }) | undefined;
    expect(runner?.server?.burst).toBe(true);
    resetMockRunners();
    expect(((await servers()) as Burst[]).some((s) => s.burst === true)).toBe(false);
  });

  it('marks a server created with burst: true, and leaves others unmarked', async () => {
    const made = await post('admin/runner-servers', {
      ...DO,
      name: 'burst-1',
      connection: CONNECTION,
      burst: true,
    });
    expect(made.status).toBe(202);
    const created = await json<Burst>(made);
    expect(created.burst).toBe(true);
    expect(created.usage).toMatchObject({ cost_so_far: 0, cost_state: 'growing' });
    const plain = await json<Burst>(
      await post('admin/runner-servers', { ...DO, name: 'do-new-9', connection: CONNECTION }),
    );
    expect(plain.burst).toBeUndefined();
    expect(plain.usage).toBeUndefined();
  });
});
