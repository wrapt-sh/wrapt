import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createSeenTracker } from './seen';
beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(0);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
describe('seen tracking @SHL-FR-55', () => {
  it('calls default browser timers with the global receiver', () => {
    const timeout = globalThis.setTimeout;
    vi.stubGlobal('setTimeout', function (this: unknown, callback: () => void, ms?: number) {
      if (this !== globalThis) throw new TypeError('Illegal invocation');
      return timeout(callback, ms);
    });
    const tracker = createSeenTracker({ send: () => undefined });
    expect(() => {
      tracker.visible('row', 'item');
    }).not.toThrow();
    tracker.dispose();
  });
  it('requires one continuous second, ignores seen items and cancels rows hidden before the dwell', async () => {
    const send = vi.fn();
    const tracker = createSeenTracker({
      send,
      alreadySeen: (id) => id === 'old',
      clock: { now: () => Date.now(), setTimeout, clearTimeout },
    });
    tracker.visible('a', 'a');
    tracker.visible('b', 'b');
    tracker.visible('old', 'old');
    await vi.advanceTimersByTimeAsync(999);
    expect(send).not.toHaveBeenCalled();
    tracker.hidden('b');
    tracker.visible('a', 'a'); // repeated visibility does not restart the dwell
    await vi.advanceTimersByTimeAsync(1);
    expect(send).toHaveBeenCalledWith(['a']);
    tracker.visible('b', 'b');
    await vi.advanceTimersByTimeAsync(999);
    expect(send).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(send).toHaveBeenLastCalledWith(['b']);
    tracker.opened('old');
    expect(send).toHaveBeenCalledTimes(2);
    tracker.dispose();
  });
  it('marks opened items without dwell and sends at most 200 per one-second batch', async () => {
    const send = vi.fn();
    const tracker = createSeenTracker({ send });
    for (let n = 0; n < 450; n++) tracker.opened(String(n));
    await vi.advanceTimersByTimeAsync(1000);
    expect(send.mock.calls.map(([ids]) => (ids as string[]).length)).toEqual([200]);
    await vi.advanceTimersByTimeAsync(2000);
    expect(send.mock.calls.map(([ids]) => (ids as string[]).length)).toEqual([200, 200, 50]);
    expect(new Set(send.mock.calls.flatMap(([ids]) => ids as string[])).size).toBe(450);
    tracker.dispose();
    expect(vi.getTimerCount()).toBe(0);
  });
  it('mark unread cancels pending seen and suppresses dwell until hidden then visible or opened', async () => {
    const send = vi.fn();
    const tracker = createSeenTracker({ send });
    tracker.visible('key', 'a');
    await vi.advanceTimersByTimeAsync(900);
    tracker.suppress('a');
    await vi.advanceTimersByTimeAsync(3000);
    expect(send).not.toHaveBeenCalled();
    tracker.visible('key', 'a');
    await vi.advanceTimersByTimeAsync(1100);
    expect(send).not.toHaveBeenCalled();
    tracker.hidden('key');
    tracker.visible('key', 'a');
    await vi.advanceTimersByTimeAsync(1000);
    expect(send).toHaveBeenCalledWith(['a']);
    tracker.suppress('a');
    tracker.opened('a');
    tracker.suppress('a');
    await vi.advanceTimersByTimeAsync(1000);
    expect(send).toHaveBeenCalledTimes(1);
    tracker.opened('a');
    await vi.advanceTimersByTimeAsync(1000);
    expect(send).toHaveBeenCalledTimes(2);
    tracker.dispose();
  });
  it('restarts dwell when a stable group key receives a different representative', async () => {
    const send = vi.fn();
    const tracker = createSeenTracker({ send });
    tracker.visible('g:thread', 'a');
    await vi.advanceTimersByTimeAsync(900);
    tracker.visible('g:thread', 'b');
    await vi.advanceTimersByTimeAsync(100);
    expect(send).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(900);
    expect(send).toHaveBeenCalledWith(['b']);
    tracker.dispose();
  });
});
