import type { RunnerJoin, RunnerServer, ServerDestroyCheck } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import { seedMockLaptopWrapt } from './laptop-runners';
import { mockRunners, resetMockRunners } from './runners';
import { mockServer, request } from './test-helpers';

/*
 * The switches of the laptop visual captures (`visual/laptop-runners.visual.ts`): `startMockWorker`
 * passes `localStorage['wrapt.mock.cloud']` and `['wrapt.mock.join']` here. Without them the mock
 * world stays as every other capture and screen test knows it.
 */

mockServer(resetMockRunners);

let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `l-${String((counter += 1))}` });
const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const post = (path: string, body: unknown = {}) => request(path, 'POST', body, key());
const stored = (name: string) => mockRunners.servers.find((s) => s.view.name === name);
const remaining = (name: string) => stored(name)?.work.flatMap((w) => w.remaining) ?? [];

const DO = {
  provider: 'digitalocean',
  region: 'fra1',
  size: 's-2vcpu-4gb',
  connection: '019b0000-0000-7000-8000-0000000000c1',
};
const AWS = { provider: 'aws', region: 'eu-west-1', instance_type: 't3.large' };

/** Reads the server `times` times: each read moves a created server one state on. */
const readTimes = async (id: string, times: number): Promise<RunnerServer> => {
  let last: RunnerServer | undefined;
  for (let i = 0; i < times; i += 1)
    last = await json<RunnerServer>(await request(`admin/runner-servers/${id}`));
  if (!last) throw new Error('no read');
  return last;
};

describe('mock laptop switches', () => {
  it('leaves the mock world as it is without a switch, or with one it does not know', () => {
    seedMockLaptopWrapt(null, null);
    seedMockLaptopWrapt('everywhere', 'connected');
    seedMockLaptopWrapt(null, 'unreachable');
    expect(mockRunners.cloudAvailability).toBe('all');
    expect(mockRunners.joinDial).toBeNull();
    expect(stored('do-build-1')?.view.firewall_port).toBeUndefined();
    expect(stored('do-ann-1')?.view.firewall_port).toBeUndefined();
    expect(remaining('do-ann-1')).not.toHaveLength(0);
  });

  it('puts Wrapt on a computer: do-build-1 and do-ann-1 were made from it, do-ann-1 holds nothing', async () => {
    seedMockLaptopWrapt('no_address', null);
    expect(mockRunners.cloudAvailability).toBe('no_address');
    expect(mockRunners.joinDial).toBeNull();
    const { servers } = await json<{ servers: RunnerServer[] }>(
      await request('admin/runner-servers'),
    );
    expect(servers.find((s) => s.name === 'do-build-1')?.firewall_port).toBe(8097);
    expect(servers.find((s) => s.name === 'do-ann-1')?.firewall_port).toBe(8097);
    expect(servers.find((s) => s.name === 'do-build-2')?.firewall_port).toBeUndefined();
    expect(servers.find((s) => s.name === 'aws-ci-1')?.firewall_port).toBeUndefined();
    // do-build-1 keeps its threads; do-ann-1 can be destroyed, so its dialog shows the manual text.
    expect(remaining('do-build-1')).not.toHaveLength(0);
    const ann = stored('do-ann-1')?.view.id ?? '';
    const check = await json<ServerDestroyCheck>(
      await request(`admin/runner-servers/${ann}/destroy-check`),
    );
    expect(check.allowed).toBe(true);
  });

  it('ignores a dial it does not know', () => {
    seedMockLaptopWrapt('no_address', 'connected');
    expect(mockRunners.cloudAvailability).toBe('no_address');
    expect(mockRunners.joinDial).toBeNull();
  });

  it('takes the variant where the operator has set nothing up on the computer', () => {
    seedMockLaptopWrapt('no_address_not_set_up', null);
    expect(mockRunners.cloudAvailability).toBe('no_address_not_set_up');
    expect(stored('do-build-1')?.view.firewall_port).toBe(8097);
  });

  it('still pairs a DigitalOcean server made from the computer when no dial is held', async () => {
    seedMockLaptopWrapt('no_address', null);
    const made = await json<RunnerServer>(
      await post('admin/runner-servers', { ...DO, name: 'do-lap-8' }),
    );
    expect(made.firewall_port).toBe(8097);
    expect((await readTimes(made.id, 3)).pairing?.state).toBe('pending');
  });

  it('holds a DigitalOcean server made from the computer on Connecting while the dial is held', async () => {
    seedMockLaptopWrapt('no_address', 'waiting');
    expect(mockRunners.joinDial).toBe('waiting');
    const made = await json<RunnerServer>(
      await post('admin/runner-servers', { ...DO, name: 'do-lap-9' }),
    );
    const now = await readTimes(made.id, 6);
    expect(now.state).toBe('running');
    expect(now.pairing ?? null).toBeNull();
    expect(mockRunners.pairings.some((p) => p.profile === 'do-lap-9')).toBe(false);
    expect(mockRunners.runners.some((r) => r.name === 'do-lap-9')).toBe(false);
  });

  it('lists the runner of a DigitalOcean server from the create on when the dial gets through', async () => {
    seedMockLaptopWrapt('no_address', 'joined');
    expect(mockRunners.joinDial).toBe('joined');
    const made = await json<RunnerServer>(
      await post('admin/runner-servers', { ...DO, name: 'do-lap-7' }),
    );
    // The fingerprint step finds the runner in the list read when the server was created.
    expect(mockRunners.runners.filter((r) => r.name === 'do-lap-7')).toHaveLength(1);
    expect((await readTimes(made.id, 3)).pairing?.state).toBe('pending');
    expect(mockRunners.runners.filter((r) => r.name === 'do-lap-7')).toHaveLength(1);
    expect(mockRunners.pairings.filter((p) => p.profile === 'do-lap-7')).toHaveLength(1);
  });

  it('lists no runner before the pairing when no dial is set or the dial is held', async () => {
    seedMockLaptopWrapt('no_address', 'waiting');
    await post('admin/runner-servers', { ...DO, name: 'do-lap-6' });
    expect(mockRunners.runners.some((r) => r.name === 'do-lap-6')).toBe(false);
  });

  it.each(['unreachable', 'refused', 'expired', 'joined'] as const)(
    'reads a pasted address back as %s once Wrapt has tried it',
    async (dial) => {
      seedMockLaptopWrapt('no_address', dial);
      const aws = await json<RunnerServer>(
        await post('admin/runner-servers', { ...AWS, name: `aws-lap-${dial}` }),
      );
      const id = aws.join?.token_id ?? '';
      const set = await json<RunnerJoin>(
        await post(`admin/runner-pairing-tokens/${id}:address`, { address: '198.51.100.20' }),
      );
      // The answer is the join as it stands when the address is taken: nothing is dialled yet.
      expect(set).toMatchObject({ address: '198.51.100.20:8097', state: 'waiting' });
      const read = await json<RunnerJoin>(await request(`admin/runner-pairing-tokens/${id}/join`));
      expect(read).toMatchObject({ address: '198.51.100.20:8097', state: dial });
    },
  );

  it('reads a pasted address back as waiting without a held dial', async () => {
    seedMockLaptopWrapt('no_address', null);
    const aws = await json<RunnerServer>(
      await post('admin/runner-servers', { ...AWS, name: 'aws-lap-w' }),
    );
    const id = aws.join?.token_id ?? '';
    await post(`admin/runner-pairing-tokens/${id}:address`, { address: '198.51.100.20' });
    const read = await json<RunnerJoin>(await request(`admin/runner-pairing-tokens/${id}/join`));
    expect(read.state).toBe('waiting');
  });
});
