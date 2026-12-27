import { ApiError } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import type { LocalRunnerStatus } from './local-runner-types';
import {
  readLocalRunner,
  turnOnWorktrees,
  worktreesFailureText,
  WorktreesError,
} from './local-runner';
import { fakeSetupApi, type FakeAnswer, type FakeCall } from './test-support';

const GET = 'GET /api/v1/admin/local-runner';
const ENABLE = 'POST /api/v1/admin/local-runner:enable';
const DISABLE = 'POST /api/v1/admin/local-runner:disable';

const status = (over: Partial<LocalRunnerStatus> = {}): LocalRunnerStatus => ({
  available: true,
  reasons: [],
  enabled: false,
  state: 'off',
  last_error: null,
  profile: 'managed-local',
  ...over,
});

/** A clock that only moves when the code under test sleeps. */
function clock() {
  let at = 0;
  const slept: number[] = [];
  return {
    now: () => at,
    sleep: (ms: number) => {
      slept.push(ms);
      at += ms;
      return Promise.resolve();
    },
    slept,
  };
}

/** A runner whose reads answer from `reads` in turn (the last one repeats), and writes as given. */
function runner(
  reads: readonly (LocalRunnerStatus | FakeAnswer)[],
  writes: Partial<Record<string, FakeAnswer>> = {},
) {
  let at = 0;
  const answer = (value: LocalRunnerStatus | FakeAnswer): FakeAnswer =>
    'data' in value || 'status' in value ? value : { data: value };
  const { api, calls } = fakeSetupApi({
    [GET]: () => {
      const value = reads[Math.min(at, reads.length - 1)];
      at += 1;
      if (value === undefined) throw new Error('no read');
      return answer(value);
    },
    [ENABLE]: writes[ENABLE] ?? { data: status({ enabled: true, state: 'starting' }) },
    [DISABLE]: writes[DISABLE] ?? { data: status({ enabled: false, state: 'off' }) },
  });
  return { api, calls };
}

const keys = (calls: FakeCall[]) => calls.map((c) => c.key);
const options = (c: ReturnType<typeof clock>) => ({
  pollMs: 1000,
  availableWithinMs: 0,
  settleWithinMs: 120_000,
  sleep: c.sleep,
  now: c.now,
});

describe('readLocalRunner', () => {
  it('is null when the server has no local runner (404)', async () => {
    const { api } = fakeSetupApi({});
    await expect(readLocalRunner(api)).resolves.toBeNull();
  });

  it('throws any other failure', async () => {
    const { api } = fakeSetupApi({ [GET]: { status: 500 } });
    await expect(readLocalRunner(api)).rejects.toBeInstanceOf(ApiError);
  });
});

describe('turnOnWorktrees', () => {
  it('enables an available runner with the acknowledgement and waits until it runs', async () => {
    const c = clock();
    const { api, calls } = runner([
      status(),
      status({ enabled: true, state: 'starting' }),
      status({ enabled: true, state: 'running' }),
    ]);
    await expect(turnOnWorktrees(api, options(c))).resolves.toMatchObject({ state: 'running' });
    expect(keys(calls)).toEqual([GET, ENABLE, GET, GET]);
    expect(calls.find((call) => call.key === ENABLE)?.body).toEqual({ acknowledge: true });
    expect(c.slept).toEqual([1000]);
  });

  it('writes nothing when the runner already runs', async () => {
    const c = clock();
    const { api, calls } = runner([status({ enabled: true, state: 'running' })]);
    await turnOnWorktrees(api, options(c));
    expect(keys(calls)).toEqual([GET]);
  });

  it('does not enable a runner that is already starting, and waits for it', async () => {
    const c = clock();
    const { api, calls } = runner([
      status({ enabled: true, state: 'starting' }),
      status({ enabled: true, state: 'running' }),
    ]);
    await turnOnWorktrees(api, options(c));
    expect(keys(calls)).toEqual([GET, GET]);
  });

  it('recovers a runner that is enabled but failed: disable, wait for off, then enable (M4)', async () => {
    const c = clock();
    const { api, calls } = runner([
      status({ enabled: true, state: 'failed', last_error: 'tmux exited' }),
      status({ enabled: false, state: 'stopping' }),
      status({ enabled: false, state: 'off' }),
      status({ enabled: true, state: 'running' }),
    ]);
    await expect(turnOnWorktrees(api, options(c))).resolves.toMatchObject({ state: 'running' });
    expect(keys(calls)).toEqual([GET, DISABLE, GET, GET, ENABLE, GET]);
  });

  it('reports a failure while waiting for running at once, without waiting it out (M4)', async () => {
    const c = clock();
    const { api, calls } = runner([
      status(),
      status({ enabled: true, state: 'failed', last_error: 'The agent tools did not install.' }),
    ]);
    const failure = await turnOnWorktrees(api, options(c)).catch((e: unknown) => e);
    expect(failure).toBeInstanceOf(WorktreesError);
    expect(worktreesFailureText(failure)).toBe(
      'The worktree runner did not start: The agent tools did not install.',
    );
    expect(keys(calls)).toEqual([GET, ENABLE, GET]);
    expect(c.slept).toEqual([]);
  });

  it('waits until the runner is available, then enables it', async () => {
    const c = clock();
    const missing = status({
      available: false,
      reasons: [{ code: 'tools_missing', message: 'Missing tools: claude.' }],
    });
    const { api, calls } = runner([
      missing,
      missing,
      status(),
      status({ enabled: true, state: 'running' }),
    ]);
    await turnOnWorktrees(api, { ...options(c), availableWithinMs: 120_000 });
    expect(keys(calls)).toEqual([GET, GET, GET, ENABLE, GET]);
    expect(c.slept).toEqual([1000, 1000]);
  });

  it('gives up waiting for available after the limit, with the reason, and enables nothing', async () => {
    const c = clock();
    const { api, calls } = runner([
      status({
        available: false,
        reasons: [{ code: 'tools_missing', message: 'Missing tools: claude.' }],
      }),
    ]);
    const failure = await turnOnWorktrees(api, { ...options(c), availableWithinMs: 120_000 }).catch(
      (e: unknown) => e,
    );
    expect(worktreesFailureText(failure)).toBe('Missing tools: claude.');
    expect(keys(calls)).not.toContain(ENABLE);
    expect(c.now()).toBeGreaterThanOrEqual(120_000);
    expect(c.now()).toBeLessThan(122_000);
  });

  it.each([
    ['server_is_root', 'The server runs as root.'],
    ['server_in_container', 'The server runs in a container.'],
    ['toolchain_missing', 'No toolchain here.'],
  ])('does not wait for %s, which no wait changes', async (code, said) => {
    const c = clock();
    const { api, calls } = runner([
      status({
        available: false,
        reasons: [
          { code: 'tools_missing', message: 'Missing tools: claude.' },
          { code, message: 'No toolchain here.' },
        ],
      }),
    ]);
    const failure = await turnOnWorktrees(api, { ...options(c), availableWithinMs: 120_000 }).catch(
      (e: unknown) => e,
    );
    expect(worktreesFailureText(failure)).toBe(`Missing tools: claude. ${said}`);
    expect(keys(calls)).toEqual([GET]);
    expect(c.slept).toEqual([]);
  });

  it('says so when the server has no local runner', async () => {
    const c = clock();
    const { api } = fakeSetupApi({});
    const failure = await turnOnWorktrees(api, options(c)).catch((e: unknown) => e);
    expect(failure).toBeInstanceOf(WorktreesError);
    expect(worktreesFailureText(failure)).toBe('This version of Wrapt has no worktrees.');
  });

  it('gives up when the runner does not start within the limit', async () => {
    const c = clock();
    const { api } = runner([status(), status({ enabled: true, state: 'starting' })]);
    const failure = await turnOnWorktrees(api, { ...options(c), settleWithinMs: 5000 }).catch(
      (e: unknown) => e,
    );
    expect(worktreesFailureText(failure)).toBe('The worktree runner did not start in time.');
  });

  it('throws a refused enable as the API error, with its reason for people', async () => {
    const c = clock();
    const { api } = runner([status()], {
      [ENABLE]: {
        status: 409,
        code: 'conflict',
        extension: { reason: 'more_than_one_person', detail: 'Two people.' },
      },
    });
    const failure = await turnOnWorktrees(api, options(c)).catch((e: unknown) => e);
    expect(failure).toBeInstanceOf(ApiError);
    expect(worktreesFailureText(failure)).toBe('More than one person uses this instance.');
  });
});
