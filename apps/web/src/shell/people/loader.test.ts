import { required } from '@/mocks/test-helpers';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createAppApi } from '@/data/api';
import { deferred } from '@/test/data-layer';
import { getPeopleLoader } from './loader';

const id = (n: number) => `0192f3a0-0000-7000-8000-${String(n).padStart(12, '0')}`;
const person = (n: number) => ({
  id: id(n),
  handle: `@person${String(n)}`,
  display_name: `Person ${String(n)}`,
  avatar_url: null,
  active: true,
});
function server() {
  const calls: { request: Request; reply: ReturnType<typeof deferred<Response>> }[] = [];
  const api = createAppApi({
    release: 'test',
    fetch: (input) => {
      const reply = deferred<Response>();
      calls.push({ request: input as Request, reply });
      return reply.promise;
    },
  });
  return { api, loader: getPeopleLoader(api), calls };
}
beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe('people batching loader @SHL-FR-31', () => {
  it('coalesces a task, normalises handles, shares duplicate promises and returns null for missing keys', async () => {
    const { loader, calls } = server();
    const one = loader.load({ id: id(1) });
    expect(loader.load({ id: id(1) })).toBe(one);
    const two = loader.load({ handle: 'PERSON2' });
    expect(loader.load({ handle: '@person2' })).toBe(two);
    expect(calls).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toHaveLength(1);
    const query = new URL(required(calls[0]).request.url).searchParams;
    expect(query.get('ids')).toBe(id(1));
    expect(query.get('handles')).toBe('@person2');
    required(calls[0]).reply.resolve(Response.json({ items: [person(1)] }));
    await expect(one).resolves.toEqual(person(1));
    await expect(two).resolves.toBeNull();
    loader.clear();
  });
  it('splits 150 keys into requests of 100 and 50', async () => {
    const { loader, calls } = server();
    const loads = Array.from({ length: 150 }, (_, n) => loader.load({ id: id(n) }));
    await vi.advanceTimersByTimeAsync(0);
    expect(
      calls.map(
        ({ request }) => required(new URL(request.url).searchParams.get('ids')).split(',').length,
      ),
    ).toEqual([100, 50]);
    for (const call of calls) call.reply.resolve(Response.json({ items: [] }));
    expect(await Promise.all(loads)).toEqual(Array.from({ length: 150 }, () => null));
    loader.clear();
  });
  it('rejects all waiters of a failed request without failing another batch', async () => {
    const { loader, calls } = server();
    const loads = Array.from({ length: 101 }, (_, n) => loader.load({ id: id(n) }));
    const settled = Promise.allSettled(loads);
    await vi.advanceTimersByTimeAsync(0);
    required(calls[0]).reply.resolve(Response.json({ code: 'internal' }, { status: 500 }));
    required(calls[1]).reply.resolve(Response.json({ items: [] }));
    const results = await settled;
    expect(results.slice(0, 100).every((r) => r.status === 'rejected')).toBe(true);
    expect(results[100]).toEqual({ status: 'fulfilled', value: null });
    loader.clear();
  });
  it('detaches one aborted waiter and aborts the request only after every waiter aborts', async () => {
    const { loader, calls } = server();
    const a = new AbortController(),
      b = new AbortController();
    const one = loader.load({ id: id(1) }, a.signal),
      two = loader.load({ id: id(1) }, b.signal);
    const result = Promise.allSettled([one, two]);
    await vi.advanceTimersByTimeAsync(0);
    a.abort();
    expect(required(calls[0]).request.signal.aborted).toBe(false);
    b.abort();
    expect(required(calls[0]).request.signal.aborted).toBe(true);
    for (const settled of await result)
      expect(settled).toMatchObject({ status: 'rejected', reason: { name: 'AbortError' } });
    loader.clear();
  });
  it('keeps other keys alive when one key aborts, and rejects an already-aborted waiter without a request', async () => {
    const { loader, calls } = server();
    const a = new AbortController();
    const one = loader.load({ id: id(1) }, a.signal),
      two = loader.load({ id: id(2) });
    const cancelled = expect(one).rejects.toMatchObject({ name: 'AbortError' });
    await vi.advanceTimersByTimeAsync(0);
    a.abort();
    expect(required(calls[0]).request.signal.aborted).toBe(false);
    required(calls[0]).reply.resolve(Response.json({ items: [person(2)] }));
    await cancelled;
    await expect(two).resolves.toEqual(person(2));
    await expect(loader.load({ id: id(3) }, a.signal)).rejects.toMatchObject({
      name: 'AbortError',
    });
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toHaveLength(1);
    loader.clear();
  });
  it('reruns live waiters in a new epoch and discards a late answer even when transport ignores abort', async () => {
    const { loader, calls } = server();
    const one = loader.load({ id: id(1) });
    await vi.advanceTimersByTimeAsync(0);
    loader.invalidate();
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toHaveLength(2);
    required(calls[0]).reply.resolve(Response.json({ items: [person(1)] }));
    required(calls[1]).reply.resolve(Response.json({ items: [] }));
    await expect(one).resolves.toBeNull();
    loader.clear();
  });
  it('isolates clients and clears queued work', async () => {
    const a = server(),
      b = server();
    expect(getPeopleLoader(a.api)).toBe(a.loader);
    expect(a.loader).not.toBe(b.loader);
    const pending = a.loader.load({ id: id(1) });
    const cancelled = expect(pending).rejects.toMatchObject({ name: 'AbortError' });
    a.loader.clear();
    await cancelled;
    await vi.advanceTimersByTimeAsync(0);
    expect(a.calls).toHaveLength(0);
  });
});
