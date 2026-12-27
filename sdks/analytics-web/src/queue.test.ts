import { describe, expect, it } from 'vitest';
import type { Message } from '@wrapt/analytics-core';
import type { Env } from './env.ts';
import { createSender, newEntry } from './queue.ts';

describe('sender destroy', () => {
  it('does not arm timers or send when a request settles after destroy()', async () => {
    let timers = 0;
    const rejects: Array<(e: Error) => void> = [];
    let fetches = 0;
    const env = {
      now: () => 1_000,
      random: () => 0.5,
      setTimeout: () => {
        timers += 1;
        return timers;
      },
      clearTimeout: () => undefined,
      sendBeacon: undefined,
      fetch: () => {
        fetches += 1;
        return new Promise<Response>((_, reject) => rejects.push(reject));
      },
    } as unknown as Env;
    const s = createSender({
      _env: env,
      _key: 'wk_test_example',
      _url: 'https://analytics.example/v1/b',
      _debug: () => false,
      _log: () => undefined,
      _finalise: () => undefined,
    });
    s._add(newEntry({ type: 'track', event: 'e', messageId: 'm1' } as unknown as Message));
    const flushed = s._flush(); // request now in flight
    s._destroy();
    const timersAtDestroy = timers;
    rejects[0]?.(new Error('network down'));
    await flushed;
    expect(timers).toBe(timersAtDestroy);
    s._add(newEntry({ type: 'track', event: 'e2', messageId: 'm2' } as unknown as Message));
    await s._flush();
    expect(fetches).toBe(1);
  });
});
