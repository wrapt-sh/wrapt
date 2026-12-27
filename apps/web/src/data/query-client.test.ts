import { ApiError, type ApiErrorKind } from '@wrapt/api-client/query';
import { MutationObserver, onlineManager, type QueryClient } from '@tanstack/react-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createMaintenanceStore } from '@/shell/system/maintenance-store';
import { createAppQueryClient, isRetryableMutationError } from './query-client';
import { guardedMutationFn } from './write-guard';

const err = (kind: ApiErrorKind, status = 0, retryAfterMs?: number) =>
  new ApiError({ kind, status, ...(retryAfterMs === undefined ? {} : { retryAfterMs }) });

let client: QueryClient;

beforeEach(() => {
  vi.useFakeTimers();
  client = createAppQueryClient();
});

afterEach(() => {
  client.clear();
  onlineManager.setOnline(true);
  vi.useRealTimers();
});

describe('isRetryableMutationError', () => {
  it.each(['rate_limited', 'server', 'network'] as const)('retries %s', (kind) => {
    expect(isRetryableMutationError(err(kind))).toBe(true);
  });
  it.each([
    'offline',
    'maintenance',
    'unauthenticated',
    'forbidden',
    'step_up_required',
    'not_found',
    'conflict',
    'version_conflict',
    'proposal_stale',
    'suggestion_edited',
    'validation',
  ] as const)('does not retry %s', (kind) => {
    expect(isRetryableMutationError(err(kind))).toBe(false);
  });
  it('does not retry what is not an ApiError', () => {
    expect(isRetryableMutationError(new TypeError('Failed to fetch'))).toBe(false);
    expect(isRetryableMutationError(undefined)).toBe(false);
  });
});

describe('mutation defaults', () => {
  it('uses networkMode always, so TanStack never pauses a mutation', () => {
    expect(client.getDefaultOptions().mutations?.networkMode).toBe('always');
  });

  it('retries a server error at most twice, with the same variables', async () => {
    const fn = vi.fn<(vars: { key: string }) => Promise<never>>(() =>
      Promise.reject(err('server', 503)),
    );
    const observer = new MutationObserver(client, { mutationFn: fn });
    const settled = observer.mutate({ key: 'k1' }).catch((e: unknown) => e);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(await settled).toMatchObject({ kind: 'server' });
    expect(fn).toHaveBeenCalledTimes(3);
    expect(fn.mock.calls.map((c) => c[0])).toEqual([{ key: 'k1' }, { key: 'k1' }, { key: 'k1' }]);
  });

  it('succeeds when a retry works', async () => {
    const fn = vi
      .fn<() => Promise<string>>()
      .mockRejectedValueOnce(err('network'))
      .mockResolvedValueOnce('done');
    const observer = new MutationObserver(client, { mutationFn: fn });
    const settled = observer.mutate();
    await vi.advanceTimersByTimeAsync(5_000);
    await expect(settled).resolves.toBe('done');
    expect(fn).toHaveBeenCalledTimes(2);
  });

  it.each(['validation', 'forbidden', 'version_conflict', 'offline', 'maintenance'] as const)(
    'never retries %s',
    async (kind) => {
      const fn = vi.fn(() => Promise.reject(err(kind, 400)));
      const settled = new MutationObserver(client, { mutationFn: fn })
        .mutate()
        .catch((e: unknown) => e);
      await vi.advanceTimersByTimeAsync(60_000);
      await settled;
      expect(fn).toHaveBeenCalledTimes(1);
    },
  );

  it('waits Retry-After before the retry, else backs off from one second', async () => {
    const fn = vi
      .fn<() => Promise<string>>()
      .mockRejectedValueOnce(err('rate_limited', 429, 7_000))
      .mockResolvedValueOnce('ok');
    const settled = new MutationObserver(client, { mutationFn: fn }).mutate();
    await vi.advanceTimersByTimeAsync(6_900);
    expect(fn).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(200);
    await expect(settled).resolves.toBe('ok');
    expect(fn).toHaveBeenCalledTimes(2);

    const slow = vi
      .fn<() => Promise<string>>()
      .mockRejectedValueOnce(err('server', 503))
      .mockResolvedValueOnce('ok');
    const second = new MutationObserver(client, { mutationFn: slow }).mutate();
    await vi.advanceTimersByTimeAsync(900);
    expect(slow).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(200);
    await expect(second).resolves.toBe('ok');
  });

  it('does not send a mutation started offline when the browser comes back online', async () => {
    const send = vi.fn(() => Promise.resolve('sent'));
    const mutationFn = guardedMutationFn<undefined, string>(send, {
      maintenance: createMaintenanceStore(),
    });
    onlineManager.setOnline(false);
    const settled = new MutationObserver(client, { mutationFn })
      .mutate(undefined)
      .catch((e: unknown) => e);
    await vi.advanceTimersByTimeAsync(0);
    expect(await settled).toMatchObject({ kind: 'offline' });
    onlineManager.setOnline(true);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(send).not.toHaveBeenCalled();
    expect(
      client
        .getMutationCache()
        .getAll()
        .every((m) => m.state.status === 'error'),
    ).toBe(true);
  });
});

describe('query defaults', () => {
  it('keep the existing rule: no retry on 4xx except 429, two retries otherwise', () => {
    const retry = client.getDefaultOptions().queries?.retry;
    if (typeof retry !== 'function') throw new Error('queries.retry must be a function');
    expect(retry(0, err('not_found', 404))).toBe(false);
    expect(retry(0, err('validation', 422))).toBe(false);
    expect(retry(0, err('rate_limited', 429))).toBe(true);
    expect(retry(0, err('server', 503))).toBe(true);
    expect(retry(2, err('server', 503))).toBe(false);
  });
});
