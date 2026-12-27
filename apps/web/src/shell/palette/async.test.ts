import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createAsyncRunner } from './async';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const tick = () => new Promise<void>((r) => setTimeout(r, 0));

describe('async runner without debounce', () => {
  it('applies the current result', async () => {
    const runner = createAsyncRunner();
    const applied: string[] = [];
    runner.run(
      () => Promise.resolve('a'),
      (v) => applied.push(v),
    );
    await tick();
    expect(applied).toEqual(['a']);
  });

  it('drops a stale result when two lookups complete in reverse order (signal honoured)', async () => {
    const runner = createAsyncRunner();
    const first = deferred<string>();
    const second = deferred<string>();
    const applied: string[] = [];
    const signals: AbortSignal[] = [];
    runner.run(
      (signal) => {
        signals.push(signal);
        signal.addEventListener('abort', () => {
          first.reject(new DOMException('aborted', 'AbortError'));
        });
        return first.promise;
      },
      (v) => applied.push(v),
    );
    runner.run(
      () => second.promise,
      (v) => applied.push(v),
    );
    expect(signals[0]?.aborted).toBe(true);
    second.resolve('second');
    await tick();
    expect(applied).toEqual(['second']);
  });

  it('drops a stale result when the provider ignores the signal', async () => {
    const runner = createAsyncRunner();
    const first = deferred<string>();
    const second = deferred<string>();
    const applied: string[] = [];
    runner.run(
      () => first.promise,
      (v) => applied.push(v),
    );
    runner.run(
      () => second.promise,
      (v) => applied.push(v),
    );
    second.resolve('second');
    await tick();
    first.resolve('first (late)');
    await tick();
    expect(applied).toEqual(['second']);
  });

  it('reports errors of the current run, not abort errors or stale ones', async () => {
    const runner = createAsyncRunner();
    const failures: unknown[] = [];
    runner.run(
      () => Promise.reject(new Error('stale')),
      () => undefined,
      (e) => failures.push(e),
    );
    runner.run(
      () => Promise.reject(new DOMException('x', 'AbortError')),
      () => undefined,
      (e) => failures.push(e),
    );
    await tick();
    expect(failures).toEqual([]);
    runner.run(
      () => Promise.reject(new Error('boom')),
      () => undefined,
      (e) => failures.push((e as Error).message),
    );
    await tick();
    expect(failures).toEqual(['boom']);
  });

  it('cancel drops what is running', async () => {
    const runner = createAsyncRunner();
    const d = deferred<string>();
    const applied: string[] = [];
    runner.run(
      () => d.promise,
      (v) => applied.push(v),
    );
    runner.cancel();
    d.resolve('x');
    await tick();
    expect(applied).toEqual([]);
  });
});

describe('async runner with debounce', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('starts the task once, 80 ms after the last keystroke', async () => {
    const runner = createAsyncRunner({ debounceMs: 80 });
    const task = vi.fn(() => Promise.resolve('x'));
    const applied: string[] = [];
    for (let typed = 0; typed < 3; typed += 1) {
      runner.run(task, (v) => applied.push(v));
      await vi.advanceTimersByTimeAsync(30);
    }
    expect(task).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(80);
    expect(task).toHaveBeenCalledTimes(1);
    expect(applied).toEqual(['x']);
  });

  it('aborts the running request on the next keystroke', async () => {
    const runner = createAsyncRunner({ debounceMs: 80 });
    const signals: AbortSignal[] = [];
    const never = (signal: AbortSignal) => {
      signals.push(signal);
      return new Promise<string>(() => undefined);
    };
    runner.run(never, () => undefined);
    await vi.advanceTimersByTimeAsync(80);
    expect(signals[0]?.aborted).toBe(false);
    runner.run(never, () => undefined);
    expect(signals[0]?.aborted).toBe(true);
  });

  it('cancel inside the debounce window never starts the task', async () => {
    const runner = createAsyncRunner({ debounceMs: 80 });
    const task = vi.fn(() => Promise.resolve('x'));
    runner.run(task, () => undefined);
    runner.cancel();
    await vi.advanceTimersByTimeAsync(200);
    expect(task).not.toHaveBeenCalled();
  });
});
