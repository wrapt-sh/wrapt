import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RealtimeClient, TIMING } from './client.ts';
import { StreamStore } from './stream.ts';
import {
  chunkFrame,
  createMockRealtimeServer,
  errorFrame,
  gapFrame,
  resyncFrame,
  type MockRealtimeServer,
} from './testing/index.ts';

let server: MockRealtimeServer;
let client: RealtimeClient;
const advance = (ms: number) => vi.advanceTimersByTimeAsync(ms);
const TOPIC = 'channel:thread:TH-1/output';

async function setup() {
  server = createMockRealtimeServer();
  client = new RealtimeClient({
    url: 'ws://x/',
    client: 'web/test',
    WebSocket: server.WebSocket,
    random: () => 0.5,
    onlineTarget: new EventTarget(),
    visibilityTarget: new EventTarget(),
  });
  client.connect();
  await advance(0);
}

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe('StreamStore', () => {
  it('orders chunks by offset and drops duplicates', async () => {
    await setup();
    const store = new StreamStore(client, TOPIC, { from: 10 });
    const off = store.subscribe(() => undefined);
    await advance(0);
    expect(server.framesOf('sub')).toEqual([{ t: 'sub', id: 's1', topic: TOPIC, from: 10 }]);
    const sub = server.subId(TOPIC) ?? '';
    server.emit(chunkFrame({ sub, offset: 13, data: 'c' }));
    server.emit(chunkFrame({ sub, offset: 11, data: 'a' }));
    server.emit(chunkFrame({ sub, offset: 12, data: 'b' }));
    server.emit(chunkFrame({ sub, offset: 12, data: 'b-again' }));
    expect(store.getSnapshot().chunks.map((c) => c.data)).toEqual(['a', 'b', 'c']);
    off();
  });

  it('keeps the same snapshot object until something changes', async () => {
    await setup();
    const store = new StreamStore(client, TOPIC);
    const off = store.subscribe(() => undefined);
    await advance(0);
    const sub = server.subId(TOPIC) ?? '';
    server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
    const s1 = store.getSnapshot();
    server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
    expect(store.getSnapshot()).toBe(s1);
    off();
  });

  it('repairs a gap through fetchRange and merges the result', async () => {
    await setup();
    let resolve: (c: { offset: number; data: string }[]) => void = () => undefined;
    const fetchRange = vi.fn(
      () =>
        new Promise<{ offset: number; data: string }[]>((r) => {
          resolve = r;
        }),
    );
    const store = new StreamStore<string>(client, TOPIC, { fetchRange });
    const off = store.subscribe(() => undefined);
    await advance(0);
    const sub = server.subId(TOPIC) ?? '';
    server.emit(chunkFrame({ sub, offset: 1, data: 'a' }));
    server.emit(gapFrame({ sub, from: 2, to: 3 }));
    server.emit(chunkFrame({ sub, offset: 4, data: 'd' }));
    expect(fetchRange).toHaveBeenCalledWith(2, 3);
    expect(store.getSnapshot().status).toBe('catching-up');
    resolve([
      { offset: 2, data: 'b' },
      { offset: 3, data: 'c' },
    ]);
    await advance(0);
    expect(store.getSnapshot().chunks.map((c) => c.data)).toEqual(['a', 'b', 'c', 'd']);
    expect(store.getSnapshot().status).toBe('live');
    off();
  });

  it('reports an error when the range cannot be fetched, and recovers on the next gap', async () => {
    await setup();
    const fetchRange = vi
      .fn<(a: number, b: number) => Promise<{ offset: number; data: string }[]>>()
      .mockRejectedValueOnce(new Error('500'))
      .mockResolvedValueOnce([{ offset: 2, data: 'b' }]);
    const store = new StreamStore<string>(client, TOPIC, { fetchRange });
    const off = store.subscribe(() => undefined);
    await advance(0);
    const sub = server.subId(TOPIC) ?? '';
    server.emit(gapFrame({ sub, from: 2, to: 2 }));
    await advance(0);
    expect(store.getSnapshot().status).toBe('error');
    server.emit(gapFrame({ sub, from: 2, to: 2 }));
    await advance(0);
    expect(store.getSnapshot().status).toBe('live');
    expect(store.getSnapshot().chunks).toHaveLength(1);
    off();
  });

  it('ignores chunks of other topics and unsubscribes when the last listener leaves', async () => {
    await setup();
    const store = new StreamStore(client, TOPIC);
    const off1 = store.subscribe(() => undefined);
    const off2 = store.subscribe(() => undefined);
    await advance(0);
    client.subscribe('channel:thread:TH-2/output');
    await advance(0);
    server.emit(chunkFrame({ sub: server.subId('channel:thread:TH-2/output') ?? '', offset: 1 }));
    expect(store.getSnapshot().chunks).toHaveLength(0);
    off1();
    await advance(60_000);
    expect(server.framesOf('unsub')).toHaveLength(0);
    off2();
    await advance(30_000);
    expect(server.framesOf('unsub')).toEqual([{ t: 'unsub', id: 's1' }]);
  });

  it('resumes from the highest offset after a reconnect', async () => {
    await setup();
    const store = new StreamStore(client, TOPIC, { from: 5 });
    const off = store.subscribe(() => undefined);
    await advance(0);
    const sub = server.subId(TOPIC) ?? '';
    server.emit(chunkFrame({ sub, offset: 6 }));
    server.emit(chunkFrame({ sub, offset: 7 }));
    server.close(1012);
    await advance(TIMING.backoffMax);
    expect(server.framesOf('hello')[1]?.subs).toEqual([{ id: 's1', topic: TOPIC, from: 7 }]);
    off();
  });

  describe('revocation (B3)', () => {
    async function live(
      fetchRange?: (a: number, b: number) => Promise<{ offset: number; data: string }[]>,
    ) {
      await setup();
      const store = new StreamStore<string>(client, TOPIC, fetchRange ? { fetchRange } : {});
      const off = store.subscribe(() => undefined);
      await advance(0);
      const sub = server.subId(TOPIC) ?? '';
      server.emit(chunkFrame({ sub, offset: 1, data: 'secret' }));
      return { store, off, sub };
    }

    it('error forbidden clears the buffer and reports forbidden', async () => {
      const { store, off, sub } = await live();
      expect(store.getSnapshot().chunks).toHaveLength(1);
      server.emit(errorFrame({ sub, code: 'forbidden' }));
      expect(store.getSnapshot().chunks).toEqual([]);
      expect(store.getSnapshot().status).toBe('forbidden');
      off();
    });

    it('resync acl_changed naming the stream, or naming nothing, clears it', async () => {
      const a = await live();
      server.emit(resyncFrame({ subs: [a.sub], reason: 'acl_changed' }));
      expect(a.store.getSnapshot()).toEqual({ chunks: [], status: 'forbidden' });
      a.off();
      const b = await live();
      server.emit({ t: 'resync', reason: 'acl_changed' });
      expect(b.store.getSnapshot()).toEqual({ chunks: [], status: 'forbidden' });
      b.off();
    });

    it('a late gap repair after revocation cannot restore content', async () => {
      let resolve: (c: { offset: number; data: string }[]) => void = () => undefined;
      const fetchRange = vi.fn(
        () =>
          new Promise<{ offset: number; data: string }[]>((r) => {
            resolve = r;
          }),
      );
      const { store, off, sub } = await live(fetchRange);
      server.emit(gapFrame({ sub, from: 2, to: 2 }));
      expect(store.getSnapshot().status).toBe('catching-up');
      server.emit(errorFrame({ sub, code: 'forbidden' }));
      resolve([{ offset: 2, data: 'late-secret' }]);
      await advance(0);
      expect(store.getSnapshot()).toEqual({ chunks: [], status: 'forbidden' });
      off();
    });

    it('a non-ACL resync naming the stream repairs from the next offset and keeps the buffer', async () => {
      const fetchRange = vi.fn(() => Promise.resolve([{ offset: 2, data: 'b' }]));
      const { store, off, sub } = await live(fetchRange);
      server.emit(resyncFrame({ subs: [sub], reason: 'resume_too_old' }));
      await advance(0);
      expect(fetchRange).toHaveBeenCalledWith(2, Number.MAX_SAFE_INTEGER);
      expect(store.getSnapshot().chunks.map((c) => c.data)).toEqual(['secret', 'b']);
      expect(store.getSnapshot().status).toBe('live');
      off();
    });
  });

  it('shows connecting while the socket is down', async () => {
    await setup();
    const store = new StreamStore(client, TOPIC);
    const off = store.subscribe(() => undefined);
    expect(store.getSnapshot().status).toBe('live');
    server.refuse();
    server.close(1006);
    expect(store.getSnapshot().status).toBe('connecting');
    off();
  });
});

describe('StreamStore with very many offsets', () => {
  it('takes 200,000 distinct offsets in batches without throwing, sorted, with the top resume offset', async () => {
    await setup();
    const spy = vi.spyOn(client, 'setResumeOffset');
    const store = new StreamStore<number>(client, TOPIC);
    const off = store.subscribe(() => undefined);
    await advance(0);
    const total = 200_000;
    const batch = 50_000;
    // Batches arrive out of order, and each one is reversed inside.
    for (const start of [100_001, 1, 150_001, 50_001]) {
      const chunks: { offset: number; data: number }[] = [];
      for (let o = start + batch - 1; o >= start; o -= 1) chunks.push({ offset: o, data: o });
      expect(() => {
        store.add(chunks);
      }).not.toThrow();
    }
    const { chunks } = store.getSnapshot();
    expect(chunks).toHaveLength(total);
    expect(chunks[0]?.offset).toBe(1);
    expect(chunks.at(-1)?.offset).toBe(total);
    expect(chunks.every((c, i) => c.offset === i + 1)).toBe(true);
    expect(spy).toHaveBeenLastCalledWith(TOPIC, total);
    // A duplicate batch changes nothing.
    const before = store.getSnapshot();
    store.add([{ offset: 7, data: 7 }]);
    expect(store.getSnapshot()).toBe(before);
    off();
  });
});
