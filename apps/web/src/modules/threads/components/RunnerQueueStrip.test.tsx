import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Thread } from '../types';
import { RunnerQueueStrip } from './RunnerQueueStrip';

const request = vi.hoisted(() => vi.fn());
vi.mock('@/shell/sdk', async (original) => ({
  ...(await original()),
  moduleRequest: request,
  useCurrentUser: () => ({ id: 'u-owner', role: 'member' }),
}));

const starting = () => new Date(Date.now() + 14 * 60_000 - 5_000).toISOString();
const thread = (extra: Record<string, unknown>): Thread =>
  ({ key: 'TH-3', owner_id: 'u-owner', agent: 'claude', status: 'idle', ...extra }) as Thread;
const show = (t: Thread) =>
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RunnerQueueStrip thread={t} />
    </QueryClientProvider>,
  );

afterEach(() => {
  vi.useRealTimers();
  request.mockReset();
});

describe('RunnerQueueStrip while the runner starts', () => {
  const runner = (until: string | null) => ({
    name: 'lab-docker',
    state: 'offline',
    starting_until: until,
  });

  it.each(['idle', 'running', 'provisioning', 'resuming'])(
    'tells the people of a thread that is %s when their messages arrive',
    (status) => {
      show(thread({ status, runner: runner(starting()) }));
      expect(screen.getByRole('status')).toHaveTextContent(
        'lab-docker is starting (about 14 min). Messages reach the agent when it is ready.',
      );
    },
  );

  it('says nothing for a runner that does not start, or a thread that needs none', () => {
    const { rerender } = show(thread({ runner: runner(null) }));
    expect(screen.queryByRole('status')).toBeNull();
    for (const status of ['suspended', 'finished', 'failed']) {
      rerender(
        <QueryClientProvider client={new QueryClient()}>
          <RunnerQueueStrip thread={thread({ status, runner: runner(starting()) })} />
        </QueryClientProvider>,
      );
      expect(screen.queryByRole('status')).toBeNull();
    }
  });

  it('reads the thread again while it waits, because no event says that the runner is ready', async () => {
    vi.useFakeTimers();
    request.mockResolvedValue(thread({ runner: runner(starting()) }));
    show(thread({ status: 'idle', runner: runner(starting()) }));
    await vi.advanceTimersByTimeAsync(0);
    const before = request.mock.calls.length;
    await vi.advanceTimersByTimeAsync(60_000);
    expect(request.mock.calls.length).toBeGreaterThan(before);
  });
});
