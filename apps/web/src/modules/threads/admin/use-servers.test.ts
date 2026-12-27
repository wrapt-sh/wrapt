import type { RunnerServer, ServerUsage } from '@wrapt/api-client/platform';
import { QueryClient, QueryObserver } from '@tanstack/react-query';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { costShort, usageText } from './burst-format';
import {
  BURST_POLL_MS,
  SERVER_POLL_MS,
  burstListInterval,
  serverPollInterval,
} from './use-servers';

const server = (over: Partial<RunnerServer>): RunnerServer => ({
  id: 's-1',
  name: 'do-build-3',
  provider: 'digitalocean',
  region: 'fra1',
  size: 's-2vcpu-4gb',
  state: 'running',
  profiles: ['do-build-3'],
  created_at: '2026-12-04T09:00:00.000Z',
  ...over,
});

describe('serverPollInterval', () => {
  it('polls every three seconds while a server is on its way up or down', () => {
    expect(SERVER_POLL_MS).toBe(3000);
    for (const state of ['requested', 'creating', 'destroying'] as const)
      expect(serverPollInterval(server({ state }))).toBe(SERVER_POLL_MS);
  });

  it('polls a running server until its machine has made a pairing', () => {
    expect(serverPollInterval(server({ state: 'running' }))).toBe(SERVER_POLL_MS);
    expect(serverPollInterval(server({ state: 'running', pairing: null }))).toBe(SERVER_POLL_MS);
    expect(
      serverPollInterval(
        server({ state: 'running', pairing: { state: 'pending', fingerprint: 'SHA256:x' } }),
      ),
    ).toBe(false);
  });

  it('stops for every other state, and before the first answer', () => {
    for (const state of ['gone', 'failed', 'destroyed', 'released'] as const)
      expect(serverPollInterval(server({ state }))).toBe(false);
    expect(serverPollInterval(undefined)).toBe(false);
  });
});

const confirmed = { state: 'confirmed', fingerprint: 'SHA256:x' } as const;

describe('a temporary runner is read again while it runs', () => {
  it('polls every 30 seconds once paired, where a permanent server stops', () => {
    expect(BURST_POLL_MS).toBe(30_000);
    expect(serverPollInterval(server({ burst: true, pairing: confirmed }))).toBe(BURST_POLL_MS);
    expect(serverPollInterval(server({ burst: false, pairing: confirmed }))).toBe(false);
    expect(serverPollInterval(server({ pairing: confirmed }))).toBe(false);
  });

  it('keeps the fast poll while it is coming up, and stops when it has ended', () => {
    expect(serverPollInterval(server({ burst: true, state: 'creating' }))).toBe(SERVER_POLL_MS);
    expect(serverPollInterval(server({ burst: true, state: 'running', pairing: null }))).toBe(
      SERVER_POLL_MS,
    );
    for (const state of ['gone', 'failed', 'destroyed', 'released'] as const)
      expect(serverPollInterval(server({ burst: true, state, pairing: confirmed }))).toBe(false);
  });

  it('asks the list for more only when a temporary runner is in it', () => {
    expect(burstListInterval(undefined)).toBe(false);
    expect(
      burstListInterval([server({ pairing: confirmed }), server({ state: 'destroyed' })]),
    ).toBe(false);
    expect(
      burstListInterval([
        server({ pairing: confirmed }),
        server({ burst: true, pairing: confirmed }),
      ]),
    ).toBe(BURST_POLL_MS);
    expect(
      burstListInterval([
        server({ burst: true, pairing: confirmed }),
        server({ burst: true, state: 'creating' }),
      ]),
    ).toBe(SERVER_POLL_MS);
    expect(burstListInterval([server({ burst: true, state: 'destroyed' })])).toBe(false);
  });
});

describe('the clock of a temporary runner', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  const reading = (over: Partial<ServerUsage>): RunnerServer =>
    server({
      burst: true,
      pairing: confirmed,
      price_hourly: 0.071,
      usage: { as_of: '2026-12-05T15:14:00.000Z', ...over },
    });

  it('moves the idle time and the cost on, then shows a busy turn, without reopening', async () => {
    vi.useFakeTimers();
    const answers = [
      reading({
        idle_since: '2026-12-05T12:02:00.000Z',
        busy_threads: 0,
        cost_so_far: 0.43,
        cost_state: 'growing',
      }),
      reading({
        as_of: '2026-12-05T15:44:00.000Z',
        idle_since: '2026-12-05T12:02:00.000Z',
        busy_threads: 0,
        cost_so_far: 0.47,
        cost_state: 'growing',
      }),
      reading({
        as_of: '2026-12-05T16:14:00.000Z',
        busy_threads: 2,
        cost_so_far: 0.51,
        cost_state: 'growing',
      }),
    ];
    let reads = 0;
    const queryFn = vi.fn(() => {
      const answer = answers[Math.min(reads, answers.length - 1)];
      reads += 1;
      return answer === undefined
        ? Promise.reject(new Error('no answer'))
        : Promise.resolve(answer);
    });
    const client = new QueryClient();
    const observer = new QueryObserver(client, {
      queryKey: ['burst-server'],
      queryFn,
      refetchInterval: (query) => serverPollInterval(query.state.data),
    });
    const unsubscribe = observer.subscribe(() => undefined);
    const now = (): RunnerServer => {
      const data = observer.getCurrentResult().data;
      if (data === undefined) throw new Error('not read yet');
      return data;
    };

    await vi.advanceTimersByTimeAsync(0);
    expect(queryFn).toHaveBeenCalledTimes(1);
    expect(usageText(now())).toBe('Idle for 3 h 12 min');
    expect(costShort(now())).toBe('About $0.43 so far');

    await vi.advanceTimersByTimeAsync(BURST_POLL_MS - 1);
    expect(queryFn).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(queryFn).toHaveBeenCalledTimes(2);
    expect(usageText(now())).toBe('Idle for 3 h 42 min');
    expect(costShort(now())).toBe('About $0.47 so far');

    await vi.advanceTimersByTimeAsync(BURST_POLL_MS);
    expect(queryFn).toHaveBeenCalledTimes(3);
    expect(usageText(now())).toBe('Busy: 2 threads');
    expect(costShort(now())).toBe('About $0.51 so far');
    unsubscribe();
  });
});
