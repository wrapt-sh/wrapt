import { describe, expect, it } from 'vitest';
import { QueryClient } from '@tanstack/react-query';
import { createQueryClient, socketIsLive } from '@/query-client';
import { statusStore } from '@/shell/system/status-store';

describe('createQueryClient', () => {
  const options = createQueryClient().getDefaultOptions().queries;
  const retry = options?.retry;
  if (typeof retry !== 'function') throw new Error('retry must be a function');

  it('uses the ADR-0021 stale and gc times', () => {
    expect(options?.staleTime).toBe(30_000);
    expect(options?.gcTime).toBe(600_000);
  });

  it.each([400, 401, 403, 404])('does not retry a %i', (status) => {
    expect(retry(0, Object.assign(new Error('x'), { status }))).toBe(false);
  });

  it('retries a 429 twice, then gives up', () => {
    const error = Object.assign(new Error('x'), { status: 429 });
    expect(retry(0, error)).toBe(true);
    expect(retry(1, error)).toBe(true);
    expect(retry(2, error)).toBe(false);
  });

  it('retries a 503', () => {
    expect(retry(0, Object.assign(new Error('x'), { status: 503 }))).toBe(true);
  });

  it('retries a plain error twice, then gives up', () => {
    expect(retry(0, new Error('network'))).toBe(true);
    expect(retry(1, new Error('network'))).toBe(true);
    expect(retry(2, new Error('network'))).toBe(false);
  });

  describe('focus refetch (PF-18)', () => {
    const focusRefetch = (live: boolean, queryKey: readonly unknown[]): unknown => {
      const qc = createQueryClient(() => live);
      const fn = qc.getDefaultOptions().queries?.refetchOnWindowFocus;
      if (typeof fn !== 'function') throw new Error('refetchOnWindowFocus must be a function');
      const query = qc.getQueryCache().build(qc, { queryKey });
      return fn(query);
    };

    it('skips topic-covered keys while the socket is live', () => {
      expect(focusRefetch(true, ['tasks', 'entity', 'T-1'])).toBe(false);
      expect(focusRefetch(true, ['tasks', 'list', 'tasks', { q: 1 }])).toBe(false);
      expect(focusRefetch(true, ['threads', 'aux', 'counts'])).toBe(false);
    });

    it('still refetches topic-covered keys while the socket is down', () => {
      expect(focusRefetch(false, ['tasks', 'entity', 'T-1'])).toBe(true);
    });

    it('still refetches keys without a topic', () => {
      expect(focusRefetch(true, ['boards', 'aux', 'templates'])).toBe(true);
      expect(focusRefetch(true, ['analytics', 'q', {}])).toBe(true);
    });

    it('does not treat the status store default as a live socket', () => {
      const before = statusStore.getState().connection;
      expect(socketIsLive(before)).toBe(false);
      expect(socketIsLive({ state: 'open', downSince: null })).toBe(true);
      expect(socketIsLive({ state: 'connecting', downSince: null })).toBe(false);
    });

    it('is a plain QueryClient option', () => {
      expect(createQueryClient()).toBeInstanceOf(QueryClient);
    });
  });
});
