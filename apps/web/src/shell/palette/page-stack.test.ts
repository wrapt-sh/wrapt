import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Command, CommandContext } from '../sdk/manifest';
import { createPageStack, errorText, type PageStack } from './page-stack';

const ctx: CommandContext = {
  route: '/',
  refsInView: [],
  selection: [],
  user: { id: 'u', role: 'admin' },
};

type Kids = readonly Command[] | Promise<readonly Command[]>;
const leaf = (id: string, extra: Partial<Command> = {}): Command => ({
  id,
  title: id,
  run: () => undefined,
  ...extra,
});
const parent = (id: string, children: () => Kids, extra: Partial<Command> = {}): Command => ({
  id,
  title: id,
  children,
  ...extra,
});

/** A promise settled by the test. */
function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;
  let reject: (reason: unknown) => void = () => undefined;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}
function must<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('missing value');
  return value;
}
const topKey = (stack: PageStack) => must(stack.pages().at(-1)).key;
const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

function setup(initial: Command[]) {
  const live = { roots: initial, ctx };
  const events = { changes: 0, unavailable: 0 };
  const stack: PageStack = createPageStack({
    roots: () => live.roots,
    ctx: () => live.ctx,
    offered: (c) => (c.when ? c.when(live.ctx) : true),
    onChange: () => {
      events.changes += 1;
    },
    onUnavailable: () => {
      events.unavailable += 1;
    },
  });
  const ids = () => stack.pages().map((p) => p.path.at(-1));
  return { live, stack, events, ids };
}

const unhandled: unknown[] = [];
const onUnhandled = (reason: unknown) => {
  unhandled.push(reason);
};
beforeEach(() => {
  unhandled.length = 0;
  process.on('unhandledRejection', onUnhandled);
});
afterEach(async () => {
  await flush();
  process.off('unhandledRejection', onUnhandled);
  expect(unhandled).toEqual([]);
});

describe('I1 one safe wrapper for children', () => {
  it('reads a synchronous array at once', () => {
    const { stack } = setup([parent('r', () => [leaf('a')])]);
    expect(stack.push('r', '', null).ok).toBe(true);
    expect(stack.pages()[0]?.state).toMatchObject({ status: 'ready' });
  });

  it('turns a synchronous throw into the error state of the page', () => {
    const { stack } = setup([
      parent('r', () => {
        throw new Error('boom');
      }),
    ]);
    expect(stack.push('r', '', null).ok).toBe(true);
    expect(stack.pages()[0]?.state).toEqual({ status: 'error', message: 'boom' });
  });

  it('loads a promise and shows a rejection as the error state, without an unhandled rejection', async () => {
    const d = deferred<readonly Command[]>();
    const { stack } = setup([parent('r', () => d.promise)]);
    stack.push('r', '', null);
    expect(stack.pages()[0]?.state).toEqual({ status: 'loading' });
    d.reject(new Error('nope'));
    await flush();
    expect(stack.pages()[0]?.state).toEqual({ status: 'error', message: 'nope' });
  });

  it('treats a result that is neither an array nor a promise of one as an error', async () => {
    const { stack } = setup([parent('r', (() => undefined) as unknown as () => Kids)]);
    stack.push('r', '', null);
    await flush();
    expect(stack.pages()[0]?.state.status).toBe('error');
  });
});

describe('I2 results are tied to a page and a generation', () => {
  it('drops the result of a load that a newer load replaced', async () => {
    const first = deferred<readonly Command[]>();
    const second = deferred<readonly Command[]>();
    const queue = [first, second];
    const { stack } = setup([parent('r', () => must(queue.shift()).promise)]);
    stack.push('r', '', null);
    stack.refresh(false); // starts the second load
    second.resolve([leaf('new')]);
    await flush();
    first.resolve([leaf('old')]);
    await flush();
    const state = stack.pages()[0]?.state;
    expect(state?.status === 'ready' && state.items.map((c) => c.id)).toEqual(['new']);
  });

  it('drops the result of a popped page, also when the page is pushed again', async () => {
    const first = deferred<readonly Command[]>();
    const second = deferred<readonly Command[]>();
    const queue = [first, second];
    const { stack } = setup([parent('r', () => must(queue.shift()).promise)]);
    stack.push('r', '', null);
    stack.pop();
    stack.push('r', '', null);
    first.resolve([leaf('old')]);
    await flush();
    expect(stack.pages()[0]?.state).toEqual({ status: 'loading' });
    second.resolve([leaf('new')]);
    await flush();
    const state = stack.pages()[0]?.state;
    expect(state?.status === 'ready' && state.items.map((c) => c.id)).toEqual(['new']);
  });

  it('gives every push its own key', () => {
    const { stack } = setup([parent('r', () => [leaf('a')])]);
    stack.push('r', '', null);
    const key = stack.pages()[0]?.key;
    stack.pop();
    stack.push('r', '', null);
    expect(stack.pages()[0]?.key).not.toBe(key);
  });
});

describe('I3 refresh revalidates from the root, level by level', () => {
  it('truncates at the first level whose parent is gone and reports it', () => {
    const inner = parent('b', () => [leaf('c')]);
    const a = parent('a', () => [inner]);
    const { stack, live, events } = setup([a]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    live.roots = [parent('a', () => [])];
    stack.refresh(false);
    expect(stack.pages().map((p) => p.path.at(-1))).toEqual(['a']);
    expect(events.unavailable).toBe(1);
  });

  it('M1: a descendant is unavailable when an ancestor stops being offered', () => {
    let on = true;
    const mid = parent('b', () => [leaf('c')], { when: () => on });
    const { stack } = setup([parent('a', () => [mid])]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    expect(stack.resolve('c').ok).toBe(true);
    on = false; // no refresh yet: activation checks eligibility itself
    expect(stack.resolve('c')).toEqual({ ok: false, reason: 'unavailable' });
    stack.refresh(false);
    expect(stack.pages().length).toBe(1);
  });

  it('M1: a parent that loses children makes its cached async descendants unavailable', async () => {
    const mid: Command = parent('b', () => Promise.resolve([leaf('c')]));
    const { stack, live, events } = setup([parent('a', () => [mid])]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    await flush();
    expect(stack.resolve('c').ok).toBe(true);
    live.roots = [parent('a', () => [leaf('b')])]; // b has no children any more
    stack.refresh(true); // the palette re-reads the synchronous levels before every activation
    expect(stack.resolve('c')).toEqual({ ok: false, reason: 'unavailable' });
    expect(stack.pages().map((p) => p.path.at(-1))).toEqual(['a']);
    expect(events.unavailable).toBe(1);
  });

  it('M1: a cached async descendant is unavailable when its root loses children (no refresh)', async () => {
    const { stack, live } = setup([parent('a', () => Promise.resolve([leaf('c')]))]);
    stack.push('a', '', null);
    await flush();
    live.roots = [leaf('a')];
    expect(stack.resolve('c')).toEqual({ ok: false, reason: 'unavailable' });
  });

  it('never calls children for a level whose ancestors failed', () => {
    const deep = vi.fn(() => [leaf('d')]);
    const a = parent('a', () => [parent('b', deep)]);
    const { stack, live } = setup([a]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    deep.mockClear();
    live.roots = [parent('a', () => [])];
    stack.refresh(false);
    expect(deep).not.toHaveBeenCalled();
  });

  it('M2: an asynchronous ancestor under a synchronous sub-page reloads, and activation waits for it', async () => {
    const oldRun = vi.fn();
    const newRun = vi.fn();
    const reload = deferred<readonly Command[]>();
    const bLoads: Kids[] = [Promise.resolve([leaf('l', { run: oldRun })])];
    let bChildren: () => Kids = () => [leaf('l', { run: oldRun })];
    // r (sync) > a (async) > b (sync) > l
    const a = () => parent('a', () => bLoads.shift() ?? reload.promise);
    const { stack, live } = setup([parent('r', () => [a()])]);
    bLoads[0] = Promise.resolve([parent('b', () => bChildren())]);
    stack.push('r', '', null);
    stack.push('a', '', null);
    await flush();
    stack.push('b', '', null);
    expect(stack.resolve('l').ok).toBe(true);

    // The registrations change: a reloads (pending); b waits for it.
    bChildren = () => [leaf('l', { run: newRun })];
    live.roots = [parent('r', () => [a()])];
    stack.refresh(false);
    expect(stack.resolve('l')).toEqual({ ok: false, reason: 'pending' });
    expect(stack.pages().map((p) => p.stale)).toEqual([false, true, true]);

    reload.resolve([parent('b', () => bChildren())]);
    await flush();
    expect(stack.pages().map((p) => p.stale)).toEqual([false, false, false]);
    const r = stack.resolve('l');
    expect(r.ok && r.command.run).toBe(newRun);
    expect(oldRun).not.toHaveBeenCalled();
  });

  it('M2: popping never exposes a stale ancestor as usable', async () => {
    const reload = deferred<readonly Command[]>();
    const loads: Kids[] = [Promise.resolve([parent('b', () => [leaf('l')])])];
    const { stack, live } = setup([parent('a', () => loads.shift() ?? reload.promise)]);
    stack.push('a', '', null);
    await flush();
    stack.push('b', '', null);
    live.roots = [parent('a', () => loads.shift() ?? reload.promise)];
    stack.refresh(false);
    stack.pop();
    expect(stack.pages()[0]?.stale).toBe(true);
    expect(stack.resolve('b')).toEqual({ ok: false, reason: 'pending' });
    reload.resolve([parent('b', () => [leaf('l')])]);
    await flush();
    expect(stack.resolve('b').ok).toBe(true);
  });

  it('after a reload settles, a level whose parent vanished is truncated', async () => {
    const reload = deferred<readonly Command[]>();
    const loads: Kids[] = [Promise.resolve([parent('b', () => [leaf('l')])])];
    const { stack, live, events } = setup([parent('a', () => loads.shift() ?? reload.promise)]);
    stack.push('a', '', null);
    await flush();
    stack.push('b', '', null);
    live.roots = [parent('a', () => loads.shift() ?? reload.promise)];
    stack.refresh(false);
    reload.resolve([leaf('other')]);
    await flush();
    expect(stack.pages().map((p) => p.path.at(-1))).toEqual(['a']);
    expect(events.unavailable).toBe(1);
  });
});

describe('I4 activation walks the whole path', () => {
  it('returns the leaf from the latest items', () => {
    const { stack, live } = setup([parent('a', () => [leaf('x')])]);
    stack.push('a', '', null);
    const fresh = leaf('x');
    live.roots = [parent('a', () => [fresh])];
    stack.refresh(true);
    const r = stack.resolve('x');
    expect(r.ok && r.command).toBe(fresh);
  });

  it('is unavailable for a leaf that is gone or not offered', () => {
    let on = true;
    const { stack } = setup([parent('a', () => [leaf('x', { when: () => on })])]);
    stack.push('a', '', null);
    expect(stack.resolve('x').ok).toBe(true);
    expect(stack.resolve('nope')).toEqual({ ok: false, reason: 'unavailable' });
    on = false;
    expect(stack.resolve('x')).toEqual({ ok: false, reason: 'unavailable' });
  });

  it('is pending while a page loads, and unavailable when it failed', async () => {
    const d = deferred<readonly Command[]>();
    const { stack } = setup([parent('a', () => d.promise)]);
    stack.push('a', '', null);
    expect(stack.resolve('x')).toEqual({ ok: false, reason: 'pending' });
    d.reject(new Error('x'));
    await flush();
    expect(stack.resolve('x')).toEqual({ ok: false, reason: 'unavailable' });
  });

  it('resolves root commands with no page open', () => {
    const a = leaf('a');
    const { stack } = setup([a]);
    const r = stack.resolve('a');
    expect(r.ok && r.command).toBe(a);
  });

  it('refuses to push a command without children or one that is not offered', () => {
    const { stack } = setup([leaf('a'), parent('b', () => [], { when: () => false })]);
    expect(stack.push('a', '', null)).toEqual({ ok: false, reason: 'unavailable' });
    expect(stack.push('b', '', null)).toEqual({ ok: false, reason: 'unavailable' });
    expect(stack.pages()).toEqual([]);
  });
});

describe('M3 late results cannot overwrite another page or a newer failure', () => {
  it('a delayed rejection of an ancestor reload leaves the newer sync page out of error and Retry working', async () => {
    const reload = deferred<readonly Command[]>();
    const loads: Kids[] = [Promise.resolve([parent('b', () => [leaf('l')])])];
    const { stack, live } = setup([parent('a', () => loads.shift() ?? reload.promise)]);
    stack.push('a', '', null);
    await flush();
    stack.push('b', '', null);
    live.roots = [parent('a', () => loads.shift() ?? reload.promise)];
    stack.refresh(false);
    reload.reject(new Error('late'));
    await flush();
    // The failure belongs to the ancestor: the visible (top) page is that ancestor with Retry.
    const pages = stack.pages();
    expect(pages.map((p) => p.state.status)).toEqual(['error']);
    loads.push(Promise.resolve([parent('b', () => [leaf('l')])]));
    stack.retry(topKey(stack));
    await flush();
    expect(stack.pages()[0]?.state.status).toBe('ready');
  });

  it('a replacement loader that throws synchronously cancels the earlier request', async () => {
    const first = deferred<readonly Command[]>();
    let mode: 'slow' | 'throw' = 'slow';
    const mk = () =>
      parent('a', () => {
        if (mode === 'throw') throw new Error('sync boom');
        return first.promise;
      });
    const { stack, live } = setup([mk()]);
    stack.push('a', '', null);
    mode = 'throw';
    live.roots = [mk()];
    stack.refresh(false);
    expect(stack.pages()[0]?.state).toEqual({ status: 'error', message: 'sync boom' });
    first.resolve([leaf('late')]);
    await flush();
    expect(stack.pages()[0]?.state).toEqual({ status: 'error', message: 'sync boom' });
  });
});

describe('M4 a loader can change its mode', () => {
  it('a synchronous loader that later returns a resolving promise shows the result', async () => {
    let mode: 'sync' | 'async' = 'sync';
    const d = deferred<readonly Command[]>();
    const mk = () => parent('a', () => (mode === 'sync' ? [leaf('old')] : d.promise));
    const { stack, live } = setup([mk()]);
    stack.push('a', '', null);
    mode = 'async';
    live.roots = [mk()];
    stack.refresh(true);
    expect(stack.pages()[0]?.stale).toBe(true); // re-read: it is a promise now
    expect(stack.resolve('new')).toEqual({ ok: false, reason: 'pending' });
    d.resolve([leaf('new')]);
    await flush();
    const state = stack.pages()[0]?.state;
    expect(state?.status === 'ready' && state.items.map((c) => c.id)).toEqual(['new']);
  });

  it('a synchronous loader that later rejects shows the error state', async () => {
    let mode: 'sync' | 'async' = 'sync';
    const mk = () =>
      parent('a', () => (mode === 'sync' ? [leaf('old')] : Promise.reject(new Error('later'))));
    const { stack, live } = setup([mk()]);
    stack.push('a', '', null);
    mode = 'async';
    live.roots = [mk()];
    stack.refresh(true);
    await flush();
    expect(stack.pages()[0]?.state).toEqual({ status: 'error', message: 'later' });
  });

  it('an asynchronous loader that later returns an array applies at once', async () => {
    let mode: 'async' | 'sync' = 'async';
    const mk = () =>
      parent('a', () => (mode === 'async' ? Promise.resolve([leaf('x')]) : [leaf('y')]));
    const { stack, live } = setup([mk()]);
    stack.push('a', '', null);
    await flush();
    mode = 'sync';
    live.roots = [mk()];
    stack.refresh(false);
    const state = stack.pages()[0]?.state;
    expect(state?.status === 'ready' && state.items.map((c) => c.id)).toEqual(['y']);
  });
});

describe('I5 children is called only by push, refresh and retry', () => {
  it('counts the calls', async () => {
    const children = vi.fn(() => Promise.resolve<readonly Command[]>([leaf('x')]));
    const syncChildren = vi.fn(() => [leaf('s')]);
    const { stack } = setup([parent('a', children), parent('s', syncChildren)]);
    stack.resolve('a');
    stack.pages();
    expect(children).toHaveBeenCalledTimes(0);
    stack.push('a', '', null);
    await flush();
    expect(children).toHaveBeenCalledTimes(1);
    stack.resolve('x');
    stack.resolve('x');
    expect(children).toHaveBeenCalledTimes(1);
    stack.refresh(true); // a mere re-render never reloads an async level
    expect(children).toHaveBeenCalledTimes(1);
    stack.refresh(false);
    expect(children).toHaveBeenCalledTimes(2);
    await flush();
    stack.retry(topKey(stack));
    expect(children).toHaveBeenCalledTimes(3);
    stack.pop();
    stack.push('s', '', null);
    expect(syncChildren).toHaveBeenCalledTimes(1);
    stack.refresh(true);
    expect(syncChildren).toHaveBeenCalledTimes(2);
  });
});

describe('pages above a reloading level', () => {
  it('an error page above a level that reloaded does not stay stale', async () => {
    let mode: 'sync' | 'async' = 'sync';
    const reload = deferred<readonly Command[]>();
    const b = () => parent('b', () => Promise.reject(new Error('b failed')));
    const mkA = () => parent('a', () => (mode === 'sync' ? [b()] : reload.promise));
    const { stack, live } = setup([mkA()]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    await flush();
    expect(stack.pages().map((p) => p.state.status)).toEqual(['ready', 'error']);
    mode = 'async'; // a host re-render: A now returns a promise
    live.roots = [mkA()];
    stack.refresh(true);
    reload.resolve([b()]);
    await flush();
    expect(stack.pages().map((p) => p.state.status)).toEqual(['ready', 'error']);
    expect(stack.pages().map((p) => p.stale)).toEqual([false, false]);
  });

  /** A is async and reloads (full refresh) while B, pushed earlier, is still loading. */
  function pendingAbove() {
    const bOld = deferred<readonly Command[]>();
    const bNew = deferred<readonly Command[]>();
    const aReload = deferred<readonly Command[]>();
    const oldRun = vi.fn();
    const newRun = vi.fn();
    let aCalls = 0;
    let bCalls = 0;
    const b = () =>
      parent('b', () => {
        bCalls += 1;
        return bCalls === 1 ? bOld.promise : bNew.promise;
      });
    const mkA = () =>
      parent('a', () => {
        aCalls += 1;
        return aCalls === 1 ? Promise.resolve([b()]) : aReload.promise;
      });
    const { stack, live } = setup([mkA()]);
    return {
      stack,
      live,
      mkA,
      bOld,
      bNew,
      aReload,
      oldRun,
      newRun,
      bCalls: () => bCalls,
      b,
    };
  }

  it('keeps pages above a pending level stale and ignores their old load', async () => {
    const t = pendingAbove();
    t.stack.push('a', '', null);
    await flush();
    t.stack.push('b', '', null);
    t.live.roots = [t.mkA()];
    t.stack.refresh(false);
    expect(t.stack.pages().map((p) => p.stale)).toEqual([true, true]);
    t.bOld.resolve([leaf('l', { run: t.oldRun })]); // lands while A still reloads
    await flush();
    expect(t.stack.pages().map((p) => p.stale)).toEqual([true, true]);
    expect(t.stack.pages()[1]?.state.status).toBe('loading');
    expect(t.stack.resolve('l')).toEqual({ ok: false, reason: 'pending' });
    t.aReload.resolve([t.b()]);
    await flush();
    expect(t.bCalls()).toBe(2); // B is read again once A settled
    expect(t.stack.resolve('l')).toEqual({ ok: false, reason: 'pending' });
    t.bNew.resolve([leaf('l', { run: t.newRun })]);
    await flush();
    const found = t.stack.resolve('l');
    expect(found.ok && found.command.run).toBe(t.newRun);
  });

  it('reads an asynchronous page again after a sync-only refresh of the level below', async () => {
    const t = pendingAbove();
    t.stack.push('a', '', null);
    await flush();
    t.stack.push('b', '', null);
    t.live.roots = [t.mkA()];
    t.stack.refresh(false); // A reloads
    t.stack.refresh(true); // a host re-rendered meanwhile
    t.aReload.resolve([t.b()]);
    await flush();
    expect(t.bCalls()).toBe(2);
    t.bNew.resolve([leaf('l')]);
    await flush();
    expect(t.stack.pages().map((p) => [p.state.status, p.stale])).toEqual([
      ['ready', false],
      ['ready', false],
    ]);
  });

  it('Retry on a failed page whose level below reloads is queued, not dropped', async () => {
    let mode: 'sync' | 'async' = 'sync';
    const reload = deferred<readonly Command[]>();
    const bChildren = vi.fn(() => Promise.reject<readonly Command[]>(new Error('b failed')));
    const mkA = () =>
      parent('a', () => (mode === 'sync' ? [parent('b', bChildren)] : reload.promise));
    const { stack, live } = setup([mkA()]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    await flush();
    mode = 'async';
    live.roots = [mkA()];
    stack.refresh(true); // A reloads; B (async, failed) is only revalidated
    expect(stack.retry(topKey(stack))).toBe('queued');
    expect(bChildren).toHaveBeenCalledTimes(1);
    reload.resolve([parent('b', bChildren)]);
    await flush();
    expect(bChildren).toHaveBeenCalledTimes(2); // the queued Retry ran after A settled
    expect(stack.pages().map((p) => p.stale)).toEqual([false, false]);
  });

  it('Retry on a page that can load starts at once', async () => {
    const { stack } = setup([parent('a', () => Promise.reject(new Error('x')))]);
    stack.push('a', '', null);
    await flush();
    expect(stack.retry(topKey(stack))).toBe('started');
  });
});

describe('errors that cannot be read', () => {
  const weirdError = () => {
    const error = new Error('x');
    Object.defineProperty(error, 'message', {
      get() {
        throw new Error('getter');
      },
    });
    return error;
  };

  it('errorText never throws', () => {
    expect(errorText(weirdError())).toBe('The command failed');
    expect(errorText(null)).toBe('The command failed');
    expect(errorText(new Error('boom'))).toBe('boom');
  });

  it('a rejection whose message getter throws becomes the error state', async () => {
    const { stack } = setup([parent('a', () => Promise.reject(weirdError()))]);
    stack.push('a', '', null);
    await flush();
    expect(stack.pages()[0]?.state).toEqual({ status: 'error', message: 'The command failed' });
  });

  it('a synchronous throw of such an error leaves the stack and its snapshot in step', () => {
    const { stack } = setup([
      parent('a', () => {
        throw weirdError();
      }),
    ]);
    expect(stack.push('a', '', null).ok).toBe(true);
    expect(stack.pages()).toHaveLength(1);
    expect(stack.pages()[0]?.state.status).toBe('error');
    stack.pop();
    expect(stack.pages()).toEqual([]);
  });
});

describe('the abort signal and the published pages', () => {
  const withSignal = (id: string, seen: AbortSignal[], result: () => Kids): Command => ({
    id,
    title: id,
    children: (_ctx, options) => {
      seen.push(options.signal);
      return result();
    },
  });

  it('gives a loader a signal that is aborted when its page is popped', () => {
    const seen: AbortSignal[] = [];
    const { stack } = setup([withSignal('a', seen, () => new Promise(() => undefined))]);
    stack.push('a', '', null);
    expect(seen[0]?.aborted).toBe(false);
    stack.pop();
    expect(seen[0]?.aborted).toBe(true);
  });

  it('S1 aborts the signal of a page that has settled once it is popped', async () => {
    const seen: AbortSignal[] = [];
    const { stack } = setup([withSignal('a', seen, () => Promise.resolve([leaf('x')]))]);
    stack.push('a', '', null);
    await flush();
    expect(stack.pages()[0]?.state.status).toBe('ready');
    expect(seen[0]?.aborted).toBe(false);
    stack.pop();
    expect(seen[0]?.aborted).toBe(true);
  });

  it('S2 aborts the signal of a synchronous page once it is popped, cut or disposed', () => {
    const seen: AbortSignal[] = [];
    let on = true;
    const root = (id: string) => ({
      ...withSignal(id, seen, () => [leaf('x')]),
      when: () => on,
    });
    const { stack } = setup([root('a'), root('c')]);
    stack.push('a', '', null);
    expect(seen[0]?.aborted).toBe(false);
    stack.pop();
    expect(seen[0]?.aborted).toBe(true);
    stack.push('a', '', null);
    on = false;
    stack.refresh(true); // cut
    expect(seen[1]?.aborted).toBe(true);
    on = true;
    stack.push('c', '', null);
    stack.dispose();
    expect(seen[2]?.aborted).toBe(true);
  });

  it('aborts the signal of a failed page once it is popped', async () => {
    const seen: AbortSignal[] = [];
    const { stack } = setup([withSignal('a', seen, () => Promise.reject(new Error('x')))]);
    stack.push('a', '', null);
    await flush();
    expect(stack.pages()[0]?.state.status).toBe('error');
    stack.pop();
    expect(seen[0]?.aborted).toBe(true);
  });

  it('aborts the earlier signal when the page is read again', () => {
    const seen: AbortSignal[] = [];
    const { stack } = setup([withSignal('a', seen, () => new Promise(() => undefined))]);
    stack.push('a', '', null);
    stack.refresh(false);
    expect(seen).toHaveLength(2);
    expect(seen[0]?.aborted).toBe(true);
    expect(seen[1]?.aborted).toBe(false);
  });

  it('aborts the signal of a page that a cut dropped', () => {
    const seen: AbortSignal[] = [];
    let on = true;
    const root = parent('a', () => [
      { ...withSignal('b', seen, () => new Promise(() => undefined)), when: () => on },
    ]);
    const { stack } = setup([root]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    on = false;
    stack.refresh(true);
    expect(seen[0]?.aborted).toBe(true);
  });

  it('aborts the signal of a page whose load a reload of the level below cancelled', () => {
    const seen: AbortSignal[] = [];
    const b = withSignal('b', seen, () => new Promise(() => undefined));
    let aMode: 'sync' | 'async' = 'sync';
    const mkA = () =>
      parent('a', () =>
        aMode === 'sync' ? [b] : new Promise<readonly Command[]>(() => undefined),
      );
    const { stack, live } = setup([mkA()]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    aMode = 'async';
    live.roots = [mkA()];
    stack.refresh(false);
    expect(seen[0]?.aborted).toBe(true);
  });

  it('publishes pages with the public fields only', () => {
    const { stack } = setup([parent('a', () => new Promise(() => undefined))]);
    stack.push('a', 'q', 'row');
    expect(Object.keys(stack.pages()[0] ?? {}).sort()).toEqual([
      'command',
      'key',
      'path',
      'returnActive',
      'returnQuery',
      'stale',
      'state',
    ]);
  });
});

describe('I4 a row is bound to the page it was drawn on', () => {
  function twoLevels(subOn: () => boolean, parentRun = vi.fn(), subRun = vi.fn()) {
    const root = parent('p', () => [
      leaf('dup', { run: parentRun }),
      parent('s', () => [leaf('dup', { run: subRun })], { when: subOn }),
    ]);
    return setup([root]);
  }

  it('is unavailable, not the parent level command, when the page was cut and the id exists above', () => {
    let on = true;
    const { stack } = twoLevels(() => on);
    stack.push('p', '', null);
    stack.push('s', '', null);
    const drawnOn = stack.pages().at(-1)?.key;
    on = false;
    stack.refresh(true); // the activation re-reads first: page s is cut
    expect(stack.resolve('dup', drawnOn)).toEqual({ ok: false, reason: 'unavailable' });
    expect(stack.resolve('dup').ok).toBe(true); // without `at` it would find p > dup
  });

  it('is unavailable for a page that was popped', () => {
    const { stack } = twoLevels(() => true);
    stack.push('p', '', null);
    const drawnOn = stack.pages().at(-1)?.key;
    stack.pop();
    expect(stack.resolve('p', drawnOn)).toEqual({ ok: false, reason: 'unavailable' });
  });

  it('is pending when another page opened above the one the row was drawn on', () => {
    const { stack } = twoLevels(() => true);
    expect(stack.push('p', '', null).ok).toBe(true);
    expect(stack.resolve('p', null)).toEqual({ ok: false, reason: 'pending' });
  });

  it('resolves normally on the page it was drawn on', () => {
    const { stack } = twoLevels(() => true);
    expect(stack.resolve('p', null).ok).toBe(true);
    stack.push('p', '', null);
    expect(stack.resolve('dup', stack.pages().at(-1)?.key).ok).toBe(true);
  });
});

describe('D6 retry(key) is bound to the page the row was drawn on and reads it once', () => {
  it('works for the top page key; another key or no page returns none and calls no loader', async () => {
    const children = vi.fn(() => Promise.reject<readonly Command[]>(new Error('x')));
    const { stack } = setup([parent('a', children)]);
    expect(stack.retry(0)).toBe('none'); // no page
    expect(children).toHaveBeenCalledTimes(0);
    stack.push('a', '', null);
    await flush();
    expect(children).toHaveBeenCalledTimes(1);
    expect(stack.retry(topKey(stack) + 1)).toBe('none');
    expect(children).toHaveBeenCalledTimes(1);
    expect(stack.retry(topKey(stack))).toBe('started');
    expect(children).toHaveBeenCalledTimes(2);
  });

  it('a page that failed synchronously is read once by one Retry', () => {
    // refresh(true) followed by retry() used to read it twice.
    const children = vi.fn((): readonly Command[] => {
      throw new Error('sync failure');
    });
    const { stack } = setup([parent('a', children)]);
    stack.push('a', '', null);
    expect(stack.pages()[0]?.state.status).toBe('error');
    expect(children).toHaveBeenCalledTimes(1);
    expect(stack.retry(topKey(stack))).toBe('started');
    expect(children).toHaveBeenCalledTimes(2);
  });

  it('a synchronous failure that now returns a promise: one Retry, one call, not aborted', async () => {
    const later = deferred<readonly Command[]>();
    const signals: AbortSignal[] = [];
    let calls = 0;
    const children = vi.fn((_ctx: CommandContext, options: { signal: AbortSignal }) => {
      calls += 1;
      if (calls === 1) throw new Error('sync failure');
      signals.push(options.signal);
      return later.promise;
    });
    const { stack } = setup([{ id: 'a', title: 'a', children }]);
    stack.push('a', '', null);
    expect(stack.retry(topKey(stack))).toBe('started');
    expect(children).toHaveBeenCalledTimes(2);
    expect(signals).toHaveLength(1);
    expect(signals[0]?.aborted).toBe(false);
    later.resolve([leaf('x')]);
    await flush();
    expect(stack.pages()[0]?.state.status).toBe('ready');
    expect(signals[0]?.aborted).toBe(false);
  });

  it('an ancestor that no longer offers the parent cuts the stack and the top loader is not called', () => {
    let offered = true;
    const bChildren = vi.fn((): readonly Command[] => {
      throw new Error('b failed');
    });
    const mkA = () => parent('a', () => [parent('b', bChildren, { when: () => offered })]);
    const { stack, live, events } = setup([mkA()]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    expect(bChildren).toHaveBeenCalledTimes(1);
    offered = false;
    live.roots = [mkA()];
    expect(stack.retry(topKey(stack))).toBe('none');
    expect(events.unavailable).toBe(1);
    expect(bChildren).toHaveBeenCalledTimes(1);
    expect(stack.pages().map((p) => p.path.at(-1))).toEqual(['a']);
  });

  it('an ancestor that no longer contains the parent cuts the stack as well', () => {
    const bChildren = vi.fn((): readonly Command[] => {
      throw new Error('b failed');
    });
    let withB = true;
    const mkA = () => parent('a', () => (withB ? [parent('b', bChildren)] : [leaf('z')]));
    const { stack, live, events } = setup([mkA()]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    withB = false;
    live.roots = [mkA()];
    expect(stack.retry(topKey(stack))).toBe('none');
    expect(events.unavailable).toBe(1);
    expect(bChildren).toHaveBeenCalledTimes(1);
  });

  it('an ancestor that is loading queues the Retry; the top loader runs once when it settles', async () => {
    let mode: 'sync' | 'async' = 'sync';
    const reload = deferred<readonly Command[]>();
    const bChildren = vi.fn((): readonly Command[] => {
      throw new Error('b failed');
    });
    const mkA = () =>
      parent('a', () => (mode === 'sync' ? [parent('b', bChildren)] : reload.promise));
    const { stack, live } = setup([mkA()]);
    stack.push('a', '', null);
    stack.push('b', '', null);
    mode = 'async';
    live.roots = [mkA()];
    stack.refresh(true); // A reloads; B waits
    expect(stack.retry(topKey(stack))).toBe('queued');
    expect(bChildren).toHaveBeenCalledTimes(1);
    reload.resolve([parent('b', bChildren)]);
    await flush();
    expect(bChildren).toHaveBeenCalledTimes(2);
  });
});
