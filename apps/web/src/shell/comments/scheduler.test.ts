import { describe, expect, it, vi } from 'vitest';
import { deferred } from '@/test/data-layer';
import { CommentScheduler } from './scheduler';

const tick = async () => {
  await Promise.resolve(undefined);
  await Promise.resolve(undefined);
  await Promise.resolve(undefined);
};

describe('comments scheduler @SHL-FR-30 @SHL-FR-32', () => {
  it('calls the browser microtask API without binding it to the scheduler', async () => {
    const nativeQueue = globalThis.queueMicrotask;
    vi.stubGlobal('queueMicrotask', function (this: unknown, callback: () => void) {
      if (this instanceof CommentScheduler) throw new TypeError('Illegal invocation');
      nativeQueue(callback);
    });
    try {
      const scheduler = new CommentScheduler();
      await expect(
        scheduler.fetch('T-1', null, new AbortController().signal, () =>
          Promise.resolve('browser result'),
        ),
      ).resolves.toBe('browser result');
    } finally {
      vi.unstubAllGlobals();
    }
  });
  it('starts the tail first and history newest first, with one slot per lane and two overall', async () => {
    const scheduler = new CommentScheduler();
    scheduler.setPages('T-1', [null, 'a', 'b', 'c']);
    const starts: (string | null)[] = [],
      gates = Array.from({ length: 4 }, () => deferred<undefined>());
    let active = 0,
      maximum = 0;
    const pending = [null, 'a', 'b', 'c'].map((after, i) =>
      scheduler.fetch('T-1', after, new AbortController().signal, async () => {
        starts.push(after);
        maximum = Math.max(maximum, ++active);
        await gates[i]?.promise;
        active--;
        return after;
      }),
    );
    await tick();
    expect(starts).toEqual(['c', 'b']);
    gates[2]?.resolve(undefined);
    await tick();
    await tick();
    expect(starts).toEqual(['c', 'b', 'a']);
    gates[1]?.resolve(undefined);
    await tick();
    await tick();
    expect(starts).toEqual(['c', 'b', 'a', null]);
    for (const g of gates) g.resolve(undefined);
    await Promise.all(pending);
    expect(maximum).toBe(2);
  });

  it('keeps a promotion when the promoted fetch is cancelled, so the next fetch of the page gets it', async () => {
    // A notice promotes page `a` while a fetch of `a` from the previous sweep is still queued; the
    // notice's invalidation then cancels that fetch and enqueues a fresh one. The fresh fetch must
    // run in the priority lane, not behind the rest of the history.
    const scheduler = new CommentScheduler();
    scheduler.setPages('T-1', [null, 'a', 'b', 'c', 'd']);
    const starts: (string | null)[] = [];
    const history = deferred<undefined>();
    const blocker = scheduler.fetch('T-1', 'c', new AbortController().signal, async () => {
      starts.push('c');
      await history.promise;
      return 'c';
    });
    const stale = new AbortController();
    const old = scheduler
      .fetch('T-1', 'a', stale.signal, () => new Promise<string>(() => undefined))
      .catch((error: unknown) => error);
    await tick();
    expect(starts).toEqual(['c']);
    scheduler.promote('T-1', 'a');
    await tick();
    // The stale fetch took the priority slot with the promotion; the invalidation cancels it.
    stale.abort();
    await tick();
    const queuedHistory = scheduler.fetch('T-1', 'b', new AbortController().signal, () => {
      starts.push('b');
      return Promise.resolve('b');
    });
    const fresh = scheduler.fetch('T-1', 'a', new AbortController().signal, () => {
      starts.push('a');
      return Promise.resolve('a');
    });
    await tick();
    await tick();
    expect(starts).toEqual(['c', 'a']);
    await expect(fresh).resolves.toBe('a');
    await expect(old).resolves.toBeInstanceOf(DOMException);
    history.resolve(undefined);
    await Promise.all([blocker, queuedHistory]);
    expect(starts).toEqual(['c', 'a', 'b']);
  });

  it('keeps a promotion across a discarded answer until the page data settles after it', async () => {
    // The data layer discards an answer whose read epoch moved and sends it again: the re-send of
    // a promoted page must still run in the priority lane while older history is running.
    let clock = 100;
    const scheduler = new CommentScheduler(undefined, () => clock);
    scheduler.setPages('T-1', [null, 'a', 'b', 'c']);
    const starts: (string | null)[] = [];
    const history = deferred<undefined>();
    const blocker = scheduler.fetch('T-1', 'b', new AbortController().signal, async () => {
      starts.push('b');
      await history.promise;
    });
    await tick();
    scheduler.promote('T-1', null);
    const read = () =>
      scheduler.fetch('T-1', null, new AbortController().signal, () => {
        starts.push(null);
        return Promise.resolve();
      });
    await read();
    // The answer was discarded (no data update yet), so the re-send keeps the priority lane.
    await read();
    expect(starts).toEqual(['b', null, null]);
    // Data from before the promotion does not end it; data from after it does.
    scheduler.settled('T-1', null, 100);
    await read();
    expect(starts).toEqual(['b', null, null, null]);
    clock = 200;
    scheduler.settled('T-1', null, 150);
    const later = read();
    await tick();
    await tick();
    expect(starts).toEqual(['b', null, null, null]);
    history.resolve(undefined);
    await Promise.all([blocker, later]);
    expect(starts).toEqual(['b', null, null, null, null]);
  });

  it('promotes an old queued page while unrelated history is running', async () => {
    const scheduler = new CommentScheduler();
    scheduler.setPages('T-1', [null, 'a', 'b']);
    const history = deferred<undefined>(),
      starts: (string | null)[] = [];
    const jobs = [null, 'a', 'b'].map((after) =>
      scheduler.fetch('T-1', after, new AbortController().signal, async () => {
        starts.push(after);
        if (after === 'a') await history.promise;
      }),
    );
    await tick();
    await tick();
    scheduler.promote('T-1', null);
    await tick();
    await tick();
    expect(starts).toEqual(['b', 'a', null]);
    history.resolve(undefined);
    await Promise.all(jobs);
  });

  it('never starts aborted queued reads and frees a running slot even if its transport ignores abort', async () => {
    const scheduler = new CommentScheduler();
    scheduler.setPages('T-1', [null, 'a', 'b']);
    const a = new AbortController(),
      b = new AbortController(),
      queued = new AbortController();
    const ignored = deferred<undefined>(),
      starts: string[] = [];
    const first = scheduler
      .fetch('T-1', 'b', a.signal, () => ignored.promise)
      .catch((e: unknown) => e);
    const second = scheduler
      .fetch('T-1', 'a', b.signal, () => ignored.promise)
      .catch((e: unknown) => e);
    const never = scheduler
      .fetch('T-1', null, queued.signal, () => {
        starts.push('bad');
        return Promise.resolve();
      })
      .catch((e: unknown) => e);
    await tick();
    queued.abort();
    a.abort();
    const next = scheduler.fetch('T-1', 'b', new AbortController().signal, () => {
      starts.push('restart');
      return Promise.resolve();
    });
    await tick();
    await next;
    expect(starts).toEqual(['restart']);
    b.abort();
    ignored.resolve(undefined);
    for (const e of await Promise.all([first, second, never]))
      expect(e).toMatchObject({ name: 'AbortError' });
  });

  it('bounds successive cancelled sweeps and isolates subjects', async () => {
    const scheduler = new CommentScheduler();
    scheduler.setPages('T-1', [null, 'a']);
    for (let n = 0; n < 5; n++) {
      const controller = new AbortController();
      const held = scheduler
        .fetch('T-1', 'a', controller.signal, () => new Promise<never>(() => undefined))
        .catch((e: unknown) => e);
      await tick();
      expect(
        await scheduler.fetch('T-2', null, new AbortController().signal, () =>
          Promise.resolve('other'),
        ),
      ).toBe('other');
      controller.abort();
      expect(await held).toMatchObject({ name: 'AbortError' });
    }
    expect(
      await scheduler.fetch('T-1', 'a', new AbortController().signal, () =>
        Promise.resolve('done'),
      ),
    ).toBe('done');
  });

  it('rejects pre-aborted jobs and recovers after a rejected running job', async () => {
    const scheduler = new CommentScheduler(),
      controller = new AbortController();
    controller.abort();
    await expect(
      scheduler.fetch('T-1', null, controller.signal, () => Promise.resolve('bad')),
    ).rejects.toMatchObject({ name: 'AbortError' });
    await expect(
      scheduler.fetch('T-1', null, new AbortController().signal, () =>
        Promise.reject(new Error('failure')),
      ),
    ).rejects.toThrow('failure');
    expect(
      await scheduler.fetch('T-1', null, new AbortController().signal, () => Promise.resolve('ok')),
    ).toBe('ok');
  });
});
