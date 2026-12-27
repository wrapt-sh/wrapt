import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { RealtimeClient, TIMING, type RealtimeClientOptions } from './client.ts';
import {
  changeFrame,
  createMockRealtimeServer,
  errorFrame,
  maintenanceFrame,
  moveFrame,
  notifyFrame,
  reconnectFrame,
  releaseFrame,
  welcomeFrame,
  type MockRealtimeServer,
} from './testing/index.ts';

let server: MockRealtimeServer;
let online: EventTarget;
let visibility: EventTarget;

function make(over: Partial<RealtimeClientOptions> = {}, serverOptions = {}) {
  server = createMockRealtimeServer(serverOptions);
  online = new EventTarget();
  visibility = new EventTarget();
  return new RealtimeClient({
    url: 'ws://localhost/api/v1/ws',
    client: 'web/2026.10.23',
    WebSocket: server.WebSocket,
    random: () => 0.5,
    onlineTarget: online,
    visibilityTarget: visibility,
    isVisible: () => true,
    ...over,
  });
}

async function connected(over: Partial<RealtimeClientOptions> = {}, serverOptions = {}) {
  const client = make(over, serverOptions);
  client.connect();
  await vi.advanceTimersByTimeAsync(0);
  return client;
}

const advance = (ms: number) => vi.advanceTimersByTimeAsync(ms);

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe('connect and hello', () => {
  it('sends and opens nothing before connect()', async () => {
    const client = make();
    client.subscribe('entity:T-1');
    await advance(5000);
    expect(server.connections).toHaveLength(0);
    expect(client.getState().status).toBe('idle');
  });

  it('hello carries client, resume.feed_seq and the current subscriptions', async () => {
    const client = make({ resumeFeedSeq: 500 });
    client.subscribe('entity:T-1');
    client.hold('user:me');
    client.subscribe('channel:thread:TH-1/output', { from: 40 });
    client.connect();
    await advance(0);
    const [hello] = server.framesOf('hello');
    expect(hello).toEqual({
      t: 'hello',
      client: 'web/2026.10.23',
      resume: { feed_seq: 500 },
      subs: [
        { id: 's1', topic: 'entity:T-1' },
        { id: 's2', topic: 'user:me' },
        { id: 's3', topic: 'channel:thread:TH-1/output', from: 40 },
      ],
    });
    expect(client.getState().status).toBe('open');
  });

  it('omits resume when no feed_seq is known and adopts the first welcome feed_seq', async () => {
    const client = await connected({}, { feedSeq: 777 });
    expect(server.framesOf('hello')[0]).not.toHaveProperty('resume');
    expect(client.feedSeq).toBe(777);
    client.subscribe('entity:T-1');
    server.close(1006);
    await advance(TIMING.backoffMax);
    expect(server.framesOf('hello')[1]).toMatchObject({ resume: { feed_seq: 777 } });
  });
});

describe('subscriptions', () => {
  it('reference-counts: two subscribers send one sub; unsub 30 s after the last release', async () => {
    const client = await connected();
    const a = client.subscribe('entity:T-1');
    const b = client.subscribe('entity:T-1');
    await advance(0);
    expect(server.framesOf('sub')).toEqual([{ t: 'sub', id: 's1', topic: 'entity:T-1' }]);
    a();
    a(); // idempotent
    await advance(60_000);
    expect(server.framesOf('unsub')).toHaveLength(0);
    b();
    await advance(29_000);
    expect(server.framesOf('unsub')).toHaveLength(0);
    await advance(1000);
    expect(server.framesOf('unsub')).toEqual([{ t: 'unsub', id: 's1' }]);
  });

  it('re-subscribing within 30 s cancels the unsub and sends no new sub', async () => {
    const client = await connected();
    client.subscribe('entity:T-1')();
    await advance(20_000);
    client.subscribe('entity:T-1');
    await advance(60_000);
    expect(server.framesOf('unsub')).toHaveLength(0);
    expect(server.framesOf('sub')).toHaveLength(1);
  });

  it('subscriptions made while disconnected go into the next hello', async () => {
    const client = await connected();
    server.close(1006);
    client.subscribe('entity:T-9');
    await advance(TIMING.backoffMax);
    const hellos = server.framesOf('hello');
    expect(hellos).toHaveLength(2);
    expect(hellos[1]?.subs).toEqual([{ id: 's1', topic: 'entity:T-9' }]);
    expect(server.framesOf('sub')).toHaveLength(0);
  });

  it('hold survives reconnects and is sent in every hello', async () => {
    const client = await connected();
    client.hold('user:me');
    await advance(0);
    for (let i = 0; i < 3; i += 1) {
      server.close(4008);
      await advance(TIMING.backoffMax);
    }
    const hellos = server.framesOf('hello');
    expect(hellos).toHaveLength(4);
    for (const h of hellos.slice(1)) expect(h.subs.map((s) => s.topic)).toContain('user:me');
  });

  it('never has more than 200 subscriptions; the rest is reported through onLimit', async () => {
    const onLimit = vi.fn();
    const client = await connected({ onLimit });
    for (let i = 0; i < 205; i += 1) client.subscribe(`entity:T-${String(i)}`);
    await advance(60_000);
    expect(server.framesOf('sub')).toHaveLength(200);
    expect(onLimit).toHaveBeenCalledTimes(5);
    expect(onLimit).toHaveBeenCalledWith('entity:T-200');
  });

  it('sends a subscription that was over the cap once a slot frees up', async () => {
    const client = await connected();
    const releases = Array.from({ length: 200 }, (_, i) =>
      client.subscribe(`entity:T-${String(i)}`),
    );
    await advance(30_000);
    client.subscribe('entity:T-extra');
    await advance(1000);
    expect(server.framesOf('sub')).toHaveLength(200);
    releases[0]?.();
    await advance(60_000);
    expect(server.framesOf('unsub')).toHaveLength(1);
    expect(server.framesOf('sub').at(-1)).toMatchObject({ topic: 'entity:T-extra' });
  });

  it('caps the hello at 200', async () => {
    const client = make();
    for (let i = 0; i < 230; i += 1) client.subscribe(`entity:T-${String(i)}`);
    client.connect();
    await advance(0);
    expect(server.framesOf('hello')[0]?.subs).toHaveLength(200);
  });

  it('drops a subscription the server refused and does not re-send it, also after a reconnect, while referenced', async () => {
    const client = await connected();
    const release = client.subscribe('entity:T-1');
    await advance(0);
    const errors: string[][] = [];
    client.onFrame('error', (_f, topics) => errors.push(topics));
    server.emit(errorFrame({ sub: 's1', code: 'forbidden' }));
    expect(errors).toEqual([['entity:T-1']]);
    server.close(1012);
    await advance(TIMING.backoffMax);
    expect(server.framesOf('hello')[1]?.subs).toEqual([]);
    release();
  });
});

describe('rejected subscriptions (KR8 D10)', () => {
  /** The server answers a hello's rejections before its welcome (ADR-0005 notes, plan D8). */
  it('a hello with two rejected topics covers only the accepted one', async () => {
    const client = make({}, { autoWelcome: false });
    client.subscribe('entity:T-1');
    client.subscribe('collection:nope');
    client.subscribe('channel:thread:TH-1/output');
    client.connect();
    await advance(0);
    const covered: string[][] = [];
    client.onCovered((info) => covered.push(info.topics));
    const waiting = client.whenCovered(['collection:nope', 'channel:thread:TH-1/output'], {
      timeoutMs: 10_000,
    });
    let settled = false;
    void waiting.then(() => {
      settled = true;
    });
    server.emit(errorFrame({ sub: 's2', code: 'invalid_topic' }));
    server.emit(errorFrame({ sub: 's3', code: 'unsupported' }));
    await advance(0);
    expect(settled).toBe(true);
    server.emit(welcomeFrame());
    expect(covered).toEqual([['entity:T-1']]);
    expect(client.isCovered('entity:T-1')).toBe(true);
    expect(client.isCovered('collection:nope')).toBe(false);
    expect(client.isCovered('channel:thread:TH-1/output')).toBe(false);
    await expect(waiting).resolves.toBe(true);
    // Still not covered afterwards: the read that waited is not recorded as covered.
    expect(client.isCovered('collection:nope')).toBe(false);
  });

  it('a sub answered by too_many_subscriptions before the pong of its batch is never reported covered', async () => {
    const client = await connected({}, { autoPong: false });
    client.subscribe('entity:T-1');
    client.subscribe('entity:T-2');
    await advance(0);
    const covered: string[][] = [];
    client.onCovered((info) => covered.push(info.topics));
    server.emit(errorFrame({ sub: 's2', code: 'too_many_subscriptions' }));
    server.emit({ t: 'pong' });
    expect(covered).toEqual([['entity:T-1']]);
    expect(client.isCovered('entity:T-2')).toBe(false);
  });

  it('settles a pending whenCovered when every subscription of a hello is rejected', async () => {
    const client = make({}, { autoWelcome: false });
    client.subscribe('entity:T-1');
    client.subscribe('entity:T-2');
    client.connect();
    await advance(0);
    let result: boolean | undefined;
    void client.whenCovered(['entity:T-1', 'entity:T-2'], { timeoutMs: 60_000 }).then((r) => {
      result = r;
    });
    server.emit(errorFrame({ sub: 's1', code: 'invalid_topic' }));
    await advance(0);
    expect(result).toBeUndefined(); // one topic is still undecided
    server.emit(errorFrame({ sub: 's2', code: 'forbidden' }));
    await advance(0);
    expect(result).toBe(true); // settled by the error, not by the 60 s timeout
    server.emit(welcomeFrame());
    expect(client.isCovered('entity:T-1')).toBe(false);
    expect(client.isCovered('entity:T-2')).toBe(false);
  });

  it('settles a pending whenCovered when the only later sub is rejected', async () => {
    const client = await connected({}, { autoPong: false });
    client.subscribe('entity:T-9');
    await advance(0);
    let result: boolean | undefined;
    void client.whenCovered(['entity:T-9'], { timeoutMs: 60_000 }).then((r) => {
      result = r;
    });
    server.emit(errorFrame({ sub: 's1', code: 'unsupported' }));
    await advance(0);
    expect(result).toBe(true);
    server.emit({ t: 'pong' });
    expect(client.isCovered('entity:T-9')).toBe(false);
  });

  it('does not re-send a rejected topic on reconnect while its observer stays', async () => {
    const client = await connected();
    const release = client.subscribe('collection:nope');
    await advance(0);
    server.emit(errorFrame({ sub: 's1', code: 'invalid_topic' }));
    server.close(1012);
    await advance(TIMING.backoffMax);
    expect(server.framesOf('hello')[1]?.subs).toEqual([]);
    expect(client.isCovered('collection:nope')).toBe(false);
    release();
  });
});

describe('inbound frames', () => {
  it('tracks the highest processed feed_seq', async () => {
    const client = await connected();
    client.subscribe('entity:T-1');
    await advance(0);
    server.emit(changeFrame({ ref: 'T-1', feed_seq: 120 }));
    server.emit(changeFrame({ ref: 'T-1', feed_seq: 110 }));
    expect(client.feedSeq).toBe(120);
  });

  it('delivers frames with their topics and ignores unknown subscription ids', async () => {
    const client = await connected();
    client.subscribe('entity:T-1');
    client.subscribe('user:me');
    await advance(0);
    const seen: { ref: string; topics: string[] }[] = [];
    client.onFrame('change', (f, topics) => seen.push({ ref: f.ref, topics }));
    const notes: string[][] = [];
    client.onFrame('notify', (_f, t) => notes.push(t));
    server.emit(changeFrame({ ref: 'T-1', subs: ['s1', 's9'], feed_seq: 200 }));
    server.emit(changeFrame({ ref: 'T-2', subs: ['s9'], feed_seq: 300 }));
    server.emit(notifyFrame({ sub: 's2' }));
    server.emit(notifyFrame({ sub: 's9' }));
    expect(seen).toEqual([{ ref: 'T-1', topics: ['entity:T-1'] }]);
    expect(notes).toEqual([['user:me']]);
    expect(client.feedSeq).toBe(200);
  });

  it('counts malformed frames and ignores unknown types', async () => {
    const client = await connected();
    server.emit('nope');
    server.emit('{"t":"future"}');
    expect(client.malformedFrames).toBe(1);
  });

  it('calls onMaintenance, onRelease and onReconnected', async () => {
    const onMaintenance = vi.fn();
    const onRelease = vi.fn();
    const onReconnected = vi.fn();
    await connected({ onMaintenance, onRelease, onReconnected }, { serverVersion: '2026.10.23+a' });
    expect(onRelease).toHaveBeenCalledWith({
      server_version: '2026.10.23+a',
      min_client_version: '2026.10.14',
    });
    expect(onReconnected).not.toHaveBeenCalled();
    server.emit(maintenanceFrame({ read_only: true, message: 'Upgrade' }));
    expect(onMaintenance).toHaveBeenCalledWith({ read_only: true, message: 'Upgrade' });
    server.emit(releaseFrame({ server_version: '2026.10.24+b' }));
    expect(onRelease).toHaveBeenLastCalledWith({
      server_version: '2026.10.24+b',
      min_client_version: '2026.10.14',
    });
    server.close(1012);
    await advance(TIMING.backoffMax);
    expect(onReconnected).toHaveBeenCalledTimes(1);
    server.emit(welcomeFrame());
    expect(onReconnected).toHaveBeenCalledTimes(2);
  });

  it('OV4f: a move system frame reaches onMove, with the new address once moved', async () => {
    const onMove = vi.fn();
    const onMaintenance = vi.fn();
    await connected({ onMove, onMaintenance });
    server.emit(moveFrame({ state: 'moving' }));
    expect(onMove).toHaveBeenLastCalledWith({ state: 'moving' });
    server.emit(moveFrame({ state: 'moved', moved_to: 'https://wrapt.example' }));
    expect(onMove).toHaveBeenLastCalledWith({ state: 'moved', moved_to: 'https://wrapt.example' });
    expect(onMaintenance).not.toHaveBeenCalled();
  });
});

describe('reconnect', () => {
  it('backs off 0.5 s doubling to 30 s with full jitter', async () => {
    const client = make({ random: () => 0.5 });
    server.refuse();
    client.connect();
    await advance(0);
    expect(server.connections).toHaveLength(1);
    const caps = [500, 1000, 2000, 4000, 8000, 16_000, 30_000, 30_000];
    let expected = 1;
    for (const cap of caps) {
      await advance(cap / 2 - 1);
      expect(server.connections).toHaveLength(expected);
      await advance(1);
      expected += 1;
      expect(server.connections).toHaveLength(expected);
    }
  });

  it('keeps every delay within [0, cap) for any random value', async () => {
    const client = make({ random: () => 0.9 });
    server.refuse();
    client.connect();
    await advance(0);
    await advance(449);
    expect(server.connections).toHaveLength(1);
    await advance(1);
    expect(server.connections).toHaveLength(2);
  });

  it('resets the backoff after a connection stayed open for 10 s', async () => {
    const client = await connected();
    // two quick failures raise the backoff
    server.close(1006);
    await advance(250);
    server.refuse();
    server.close(1006);
    await advance(10_000);
    server.accept();
    await advance(TIMING.backoffMax);
    expect(client.getState().status).toBe('open');
    await advance(TIMING.backoffReset);
    server.close(1006);
    await advance(249);
    const n = server.connections.length;
    await advance(1);
    expect(server.connections).toHaveLength(n + 1);
  });

  it('does not reset the backoff when the connection dropped before 10 s', async () => {
    await connected();
    server.close(1006);
    await advance(250);
    expect(server.connections).toHaveLength(2);
    await advance(2000);
    server.close(1006);
    await advance(499);
    expect(server.connections).toHaveLength(2); // second delay is 500 ms
    await advance(1);
    expect(server.connections).toHaveLength(3);
  });

  it('reconnect {after_ms} closes and reconnects after that delay', async () => {
    await connected();
    server.emit(reconnectFrame(2300));
    await advance(0);
    expect(server.connection?.readyState).toBe(3);
    await advance(2299);
    expect(server.connections).toHaveLength(1);
    await advance(1);
    expect(server.connections).toHaveLength(2);
  });

  it.each([4008, 1012])('close %i reconnects and resumes', async (code) => {
    await connected();
    server.emit(changeFrame({ ref: 'T-1', feed_seq: 321 }));
    const client = make();
    expect(client).toBeDefined();
    const c2 = await connected();
    c2.subscribe('entity:T-1');
    await advance(0);
    server.emit(changeFrame({ ref: 'T-1', feed_seq: 321 }));
    server.close(code);
    await advance(TIMING.backoffMax);
    expect(server.connections).toHaveLength(2);
    expect(server.framesOf('hello')[1]).toMatchObject({ resume: { feed_seq: 321 } });
  });

  it('close 4401 stops, calls onAuthEnded and never reconnects', async () => {
    const onAuthEnded = vi.fn();
    const client = await connected({ onAuthEnded });
    server.close(4401);
    expect(onAuthEnded).toHaveBeenCalledTimes(1);
    expect(client.getState().status).toBe('stopped');
    await advance(120_000);
    expect(server.connections).toHaveLength(1);
  });

  it('reconnects at once on online and on visible when the socket is down', async () => {
    const client = make();
    server.refuse();
    client.connect();
    await advance(0);
    server.accept();
    await advance(0);
    expect(server.connections).toHaveLength(1);
    online.dispatchEvent(new Event('online'));
    await advance(0);
    expect(server.connections).toHaveLength(2);
    expect(client.getState().status).toBe('open');
    server.close(1006);
    visibility.dispatchEvent(new Event('visibilitychange'));
    await advance(0);
    expect(server.connections).toHaveLength(3);
  });

  it('goes to fallback after 30 s without a connection and leaves it when connected', async () => {
    const client = make();
    server.refuse();
    client.connect();
    await advance(29_000);
    expect(client.getState().status).not.toBe('fallback');
    await advance(1000);
    const state = client.getState();
    expect(state.status).toBe('fallback');
    expect(state.downSince).not.toBeNull();
    server.accept();
    await advance(TIMING.backoffMax);
    expect(client.getState()).toEqual({ status: 'open', downSince: null });
  });

  it('reports reconnecting with downSince after a drop', async () => {
    const client = await connected();
    const t = Date.now();
    server.refuse();
    server.close(1006);
    expect(client.getState()).toEqual({ status: 'reconnecting', downSince: t });
  });
});

describe('keepalive', () => {
  it('pings every 30 s and keeps the socket when the pong arrives', async () => {
    await connected();
    await advance(30_000);
    expect(server.framesOf('ping')).toHaveLength(1);
    await advance(30_000);
    expect(server.framesOf('ping')).toHaveLength(2);
    expect(server.connections).toHaveLength(1);
  });

  it('reconnects when no frame follows a ping within 10 s', async () => {
    await connected({}, { autoPong: false });
    await advance(30_000);
    expect(server.framesOf('ping')).toHaveLength(1);
    await advance(9_999);
    expect(server.connections).toHaveLength(1);
    await advance(1);
    expect(server.connection?.readyState).toBe(3);
    await advance(TIMING.backoffMax);
    expect(server.connections).toHaveLength(2);
  });

  it('any inbound frame counts as alive', async () => {
    await connected({}, { autoPong: false });
    await advance(30_000);
    await advance(5000);
    server.emit(notifyFrame({ sub: 'none' }));
    await advance(6000);
    expect(server.connection?.readyState).toBe(1);
  });
});

describe('outbound scheduler (D24)', () => {
  const maxIn = (times: number[]) =>
    Math.max(...times.map((t) => times.filter((u) => u >= t && u < t + 1000).length));

  it('never sends more than 15 frames in a rolling second for a burst of 60 subscriptions', async () => {
    const client = await connected();
    for (let i = 0; i < 60; i += 1) client.subscribe(`entity:T-${String(i)}`);
    await advance(10_000);
    const frames = server.allFrames();
    expect(frames.filter((f) => f.frame.t === 'sub')).toHaveLength(60);
    expect(maxIn(frames.map((f) => f.at))).toBeLessThanOrEqual(15);
  });

  it('reserves the last slot of each window for a cover ping, so a queued topic is covered in its own window', async () => {
    const client = await connected();
    for (let i = 0; i < 40; i += 1) client.subscribe(`entity:T-${String(i)}`);
    await advance(0);
    const t0 = server.allFrames()[0]?.at ?? 0; // absolute clock: windows start at the hello
    const first = server.allFrames().filter((f) => f.at - t0 < 1000);
    expect(first.at(-1)?.frame.t).toBe('ping');
    // Topic 20 is sent in the second window; one round trip later it is covered, long before
    // the whole queue drains (about 3 s).
    expect(client.isCovered('entity:T-20')).toBe(false);
    await advance(1000);
    const second = server.allFrames().filter((f) => f.at - t0 >= 1000 && f.at - t0 < 2000);
    expect(second.at(-1)?.frame.t).toBe('ping');
    expect(client.isCovered('entity:T-20')).toBe(true);
    await advance(10_000);
    expect(server.allFrames().filter((f) => f.frame.t === 'sub')).toHaveLength(40);
    expect(maxIn(server.allFrames().map((f) => f.at))).toBeLessThanOrEqual(15);
  });

  it('a queued sub and unsub of the same topic cancel each other', async () => {
    const client = await connected();
    for (let i = 0; i < 20; i += 1) client.subscribe(`entity:fill-${String(i)}`);
    const release = client.subscribe('entity:T-x');
    release();
    await advance(10_000);
    expect(server.framesOf('sub').map((s) => s.topic)).not.toContain('entity:T-x');
    expect(server.framesOf('unsub')).toHaveLength(0);
  });

  it('an unsub still queued is cancelled by a new subscriber', async () => {
    const client = await connected();
    client.subscribe('entity:T-y')();
    await advance(29_900);
    for (let i = 0; i < 20; i += 1) client.subscribe(`entity:fill-${String(i)}`);
    await advance(100); // the linger fires; the window is full
    client.subscribe('entity:T-y');
    await advance(10_000);
    expect(server.framesOf('unsub')).toHaveLength(0);
  });

  it('a mass release (collapse) stays within the limit', async () => {
    const client = await connected();
    const releases = Array.from({ length: 50 }, (_, i) =>
      client.subscribe(`entity:T-${String(i)}`),
    );
    await advance(5000);
    client.subscribe('collection:tasks');
    for (const r of releases) r();
    await advance(60_000);
    const frames = server.allFrames();
    expect(server.framesOf('unsub')).toHaveLength(50);
    expect(maxIn(frames.map((f) => f.at))).toBeLessThanOrEqual(15);
  });

  it('the hello carries every queued subscription in one frame', async () => {
    const client = make();
    for (let i = 0; i < 60; i += 1) client.subscribe(`entity:T-${String(i)}`);
    client.connect();
    await advance(5000);
    expect(server.framesOf('hello')).toHaveLength(1);
    expect(server.framesOf('hello')[0]?.subs).toHaveLength(60);
    expect(server.framesOf('sub')).toHaveLength(0);
  });
});

describe('coverage (D26)', () => {
  it('covers a topic only after the pong that follows its sub batch', async () => {
    const client = await connected({}, { autoPong: false });
    client.subscribe('entity:T-1');
    await advance(0);
    const order = server.allFrames().map((f) => f.frame.t);
    expect(order.slice(-2)).toEqual(['sub', 'ping']);
    expect(client.isCovered('entity:T-1')).toBe(false);
    const covered = vi.fn();
    client.onCovered(covered);
    server.emit({ t: 'pong' });
    expect(client.isCovered('entity:T-1')).toBe(true);
    expect(covered).toHaveBeenCalledWith({ topics: ['entity:T-1'], replayed: false });
  });

  it('covers the topics of a hello at its welcome', async () => {
    const client = make({}, { autoWelcome: false });
    client.subscribe('entity:T-1');
    client.connect();
    await advance(0);
    expect(client.isCovered('entity:T-1')).toBe(false);
    server.emit(welcomeFrame());
    expect(client.isCovered('entity:T-1')).toBe(true);
  });

  it('whenCovered resolves on coverage, times out at 500 ms, and resolves at once when not open', async () => {
    const client = make();
    await expect(client.whenCovered(['entity:T-1'])).resolves.toBe(false); // not open
    client.connect();
    await advance(0);
    client.subscribe('entity:T-1');
    const p = client.whenCovered(['entity:T-1']);
    await advance(0);
    await expect(p).resolves.toBe(true);
    expect(await client.whenCovered(['entity:T-1'])).toBe(true);

    server.autoPong = false;
    client.subscribe('entity:T-2');
    let result: boolean | undefined;
    void client.whenCovered(['entity:T-2'], { timeoutMs: 500 }).then((r) => {
      result = r;
    });
    await advance(499);
    expect(result).toBeUndefined();
    await advance(1);
    expect(result).toBe(false);
  });

  it('is lost on disconnect and regained on the next welcome', async () => {
    const client = await connected();
    client.subscribe('entity:T-1');
    await advance(0);
    expect(client.isCovered('entity:T-1')).toBe(true);
    server.close(1006);
    expect(client.isCovered('entity:T-1')).toBe(false);
    await advance(TIMING.backoffMax);
    expect(client.isCovered('entity:T-1')).toBe(true);
  });

  it('a sub that waits in the outbound queue is covered only after it is sent and answered', async () => {
    const client = await connected();
    for (let i = 0; i < 20; i += 1) client.subscribe(`entity:fill-${String(i)}`);
    client.subscribe('entity:late');
    await advance(0);
    expect(client.isCovered('entity:late')).toBe(false);
    await advance(3000);
    expect(client.isCovered('entity:late')).toBe(true);
  });
});

describe('coverage replay flag', () => {
  it('marks topics confirmed by the welcome of a resumed hello as replayed', async () => {
    const client = make({ resumeFeedSeq: 50 }, { autoWelcome: false });
    const covered = vi.fn();
    client.onCovered(covered);
    client.hold('entity:T-1');
    client.connect();
    await advance(0);
    server.emit(welcomeFrame());
    expect(covered).toHaveBeenCalledWith({ topics: ['entity:T-1'], replayed: true });
  });

  it('marks a hello without a resume point, and later sub batches, as not replayed', async () => {
    const client = make({}, { autoWelcome: false });
    const covered = vi.fn();
    client.onCovered(covered);
    client.hold('entity:T-1');
    client.connect();
    await advance(0);
    server.emit(welcomeFrame());
    expect(covered).toHaveBeenLastCalledWith({ topics: ['entity:T-1'], replayed: false });
    client.subscribe('entity:T-2');
    await advance(0);
    server.emit({ t: 'pong' });
    expect(covered).toHaveBeenLastCalledWith({ topics: ['entity:T-2'], replayed: false });
  });

  it('a topic re-subscribed through sub after an unsub is not replayed', async () => {
    const client = make({ resumeFeedSeq: 50 });
    const covered = vi.fn();
    client.onCovered(covered);
    const release = client.hold('entity:T-1');
    client.connect();
    await advance(0);
    expect(covered).toHaveBeenLastCalledWith({ topics: ['entity:T-1'], replayed: true });
    release();
    await advance(31_000);
    client.subscribe('entity:T-1');
    await advance(0);
    expect(covered).toHaveBeenLastCalledWith({ topics: ['entity:T-1'], replayed: false });
  });
});

describe('coverage continuity across a reconnect', () => {
  it('reports unconfirmed topics as not replayed and confirmed ones as replayed in the same welcome', async () => {
    const client = await connected({}, { autoPong: false });
    client.subscribe('entity:T-1');
    await advance(0);
    server.emit({ t: 'pong' }); // T-1 confirmed
    client.subscribe('entity:T-2'); // sent, never ponged
    await advance(0);
    server.emit(
      changeFrame({ ref: 'T-1', feed_seq: 150, subs: [server.subId('entity:T-1') ?? ''] }),
    );
    const covered = vi.fn();
    client.onCovered(covered);
    server.close(1006);
    server.autoPong = true;
    await advance(TIMING.backoffMax);
    expect(server.framesOf('hello')[1]).toMatchObject({ resume: { feed_seq: 150 } });
    expect(covered).toHaveBeenCalledWith({ topics: ['entity:T-1'], replayed: true });
    expect(covered).toHaveBeenCalledWith({ topics: ['entity:T-2'], replayed: false });
  });

  it('a topic whose sub was still queued at the drop is not replayed', async () => {
    const client = await connected();
    for (let i = 0; i < 20; i += 1) client.subscribe(`entity:fill-${String(i)}`);
    client.subscribe('entity:late');
    await advance(10);
    const covered = vi.fn();
    client.onCovered(covered);
    server.close(1006);
    await advance(TIMING.backoffMax);
    const all = covered.mock.calls.map((c) => c[0] as { topics: string[]; replayed: boolean });
    expect(all.find((c) => c.topics.includes('entity:late'))?.replayed).toBe(false);
  });
});

describe('stop', () => {
  it('stops without calling onAuthEnded and can connect again', async () => {
    const onAuthEnded = vi.fn();
    const client = await connected({ onAuthEnded });
    client.stop();
    expect(client.getState().status).toBe('stopped');
    await advance(120_000);
    expect(server.connections).toHaveLength(1);
    expect(onAuthEnded).not.toHaveBeenCalled();
    client.connect();
    await advance(0);
    expect(server.connections).toHaveLength(2);
  });
});
