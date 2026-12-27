import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CollabState } from '../collab/types.ts';
import { createCollabTestServer, type CollabTestServer } from '../testing/index.ts';
import type { BackoffOptions } from './backoff.ts';
import { createCollabClient } from './client.ts';
import type { WraptYProvider } from './provider.ts';

const N1 = '0198f0a0-1b2c-7d3e-8f40-516273849a01';
const N2 = '0198f0a0-1b2c-7d3e-8f40-516273849a02';
const URL = 'ws://collab.example/api/v1/collab';
const EMPTY = { type: 'doc', content: [{ type: 'paragraph' }] };

let server: CollabTestServer = createCollabTestServer();

function makeServer(acks: 'auto' | 'manual' = 'manual'): void {
  server.dispose();
  server = createCollabTestServer({ acks, flushMs: 100 });
  server.seed(N1, EMPTY);
  server.seed(N2, EMPTY);
}

beforeEach(() => {
  vi.useFakeTimers();
  makeServer();
});
afterEach(() => {
  server.dispose();
  vi.useRealTimers();
});

type Rig = {
  userId: string;
  client: ReturnType<typeof createCollabClient>;
  doc: Y.Doc;
  awareness: Awareness;
  provider: WraptYProvider;
  text(): string;
  type(text: string, at?: number): void;
  join(noteId: string): { doc: Y.Doc; awareness: Awareness; provider: WraptYProvider };
};

/** One user in one tab: a client, and a provider for `noteId`. */
function rig(userId: string, noteId = N1, backoff?: BackoffOptions): Rig {
  const client = createCollabClient({
    url: URL,
    WebSocket: server.socketFactory(userId),
    random: () => 0.5,
    ...(backoff ? { backoff } : {}),
  });
  const join = (id: string) => {
    const doc = new Y.Doc();
    const awareness = new Awareness(doc);
    awareness.setLocalState({ user: { id: userId, name: userId } });
    const provider = client.connector({ docRef: id, doc, awareness });
    return { doc, awareness, provider };
  };
  const main = join(noteId);
  return {
    userId,
    client,
    ...main,
    text: () => main.doc.getText('t').toJSON(),
    type: (text, at) => {
      const t = main.doc.getText('t');
      t.insert(at ?? t.length, text);
    },
    join,
  };
}

const serverText = (noteId = N1): string => server.doc(noteId).getText('t').toJSON();
const settle = (): Promise<void> => server.settle();
/** Lets the 25 ms batch go and everything in flight arrive. */
async function pass(ms = 30): Promise<void> {
  await vi.advanceTimersByTimeAsync(ms);
  await settle();
}
const received = (userId: string) => server.received.filter((f) => f.userId === userId);
const syncFrames = (userId: string, type: 'step1' | 'step2' | 'update') =>
  received(userId).filter((f) => f.kind === 'sync' && f.sync === type);
const controls = (userId: string, t: string) =>
  received(userId).filter((f) => f.kind === 'control' && f.t === t);

async function ready(userId: string, noteId = N1, backoff?: BackoffOptions): Promise<Rig> {
  const r = rig(userId, noteId, backoff);
  await settle();
  expect(r.provider.synced).toBe(true);
  return r;
}

describe('join and initial sync', () => {
  it('is connecting and not synced until the server has answered, then connected and synced for good', async () => {
    const maya = rig('maya');
    const states: CollabState[] = [];
    maya.provider.subscribe((s) => states.push({ ...s }));
    expect(maya.provider.status).toBe('connecting');
    expect(maya.provider.synced).toBe(false);
    await settle();
    expect(maya.provider.status).toBe('connected');
    expect(maya.provider.synced).toBe(true);
    expect(states.map((s) => s.status)).toContain('connected');
    // synced never goes back to false, not even when the connection drops
    server.dropSocket('maya');
    await settle();
    expect(maya.provider.status).toBe('offline');
    expect(maya.provider.synced).toBe(true);
    expect(states.every((s, i) => !s.synced || states.slice(i).every((t) => t.synced))).toBe(true);
  });

  it('reads the server document into the Y.Doc', async () => {
    server.doc(N1).getText('t').insert(0, 'hello');
    const maya = await ready('maya');
    expect(maya.text()).toBe('hello');
  });

  it('sends the join before anything else and the SyncStep1 only after joined', async () => {
    await ready('maya');
    expect(received('maya').map((f) => f.t ?? f.sync ?? f.kind)).toEqual([
      'join',
      'step1',
      'awareness',
      'step2',
    ]);
  });
});

describe('a board owner', () => {
  // Boards name the creator's role `owner` (ADR-0101); the shared provider must take it.
  it('joins writable: the provider syncs and sends its SyncStep1', async () => {
    server.setRole(N1, 'maya', 'owner');
    const maya = await ready('maya');
    expect(maya.provider.access).toEqual({ role: 'owner', readOnly: false });
    expect(maya.provider.synced).toBe(true);
    expect(received('maya').map((f) => f.t ?? f.sync ?? f.kind)).toContain('step1');
    maya.type('mine');
    await pass();
    expect(serverText()).toBe('mine');
  });
});

describe('convergence', () => {
  it('two providers converge on concurrent inserts, deletes of the other text and marks, and equal the server', async () => {
    const maya = await ready('maya');
    const tom = await ready('tom');
    maya.type('Hello brave world');
    await pass();
    expect(tom.text()).toBe('Hello brave world');
    // concurrent: maya deletes "brave ", tom bolds "world" and inserts at the start
    maya.doc.getText('t').delete(6, 6);
    tom.doc.getText('t').format(12, 5, { bold: true });
    tom.doc.getText('t').insert(0, '>> ');
    await pass();
    await pass();
    expect(maya.text()).toBe('>> Hello world');
    expect(tom.doc.getText('t').toDelta()).toEqual(maya.doc.getText('t').toDelta());
    expect(maya.doc.getText('t').toDelta()).toEqual([
      { insert: '>> Hello ' },
      { insert: 'world', attributes: { bold: true } },
    ]);
    expect(serverText()).toBe('>> Hello world');
    expect(Y.encodeStateAsUpdate(maya.doc)).toEqual(Y.encodeStateAsUpdate(tom.doc));
  });
});

describe('the shared socket', () => {
  it('serves two notes on one socket and ignores a frame for a note that is not joined', async () => {
    const maya = await ready('maya');
    const second = maya.join(N2);
    await settle();
    expect(server.socketCount('maya')).toBe(1);
    expect(second.provider.synced).toBe(true);
    const third = '0198f0a0-1b2c-7d3e-8f40-516273849a03';
    server.seed(third);
    server.sendControl('maya', third, { t: 'closed', reason: 'trashed' });
    await settle();
    expect(maya.provider.closed).toBeNull();
    expect(second.provider.closed).toBeNull();
  });

  it('closes 60 s after the last leave, not before, and reuses it for a join within the 60 s', async () => {
    const maya = await ready('maya');
    maya.provider.destroy();
    await settle();
    await vi.advanceTimersByTimeAsync(59_999);
    expect(server.socketCount('maya')).toBe(1);
    const again = maya.join(N1);
    await settle();
    expect(server.socketCount('maya')).toBe(1);
    expect(again.provider.synced).toBe(true);
    expect(controls('maya', 'join')).toHaveLength(2);
    again.provider.destroy();
    await vi.advanceTimersByTimeAsync(59_999);
    expect(server.socketCount('maya')).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    await settle();
    expect(server.socketCount('maya')).toBe(0);
  });
});

describe('save state and unpersisted', () => {
  it('is saving after an edit and saved only once the acknowledgement covers the last frame', async () => {
    const maya = await ready('maya');
    expect(maya.provider.saveState).toBe('saved');
    expect(maya.provider.unpersisted).toBe(false);
    maya.type('a');
    expect(maya.provider.saveState).toBe('saving');
    expect(maya.provider.unpersisted).toBe(true);
    await pass();
    expect(server.frameCount(N1, 'maya')).toBe(2);
    expect(maya.provider.saveState).toBe('saving');
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.saveState).toBe('saved');
    expect(maya.provider.unpersisted).toBe(false);
  });

  it('keeps a delete-only edit saving until it is acknowledged', async () => {
    const maya = await ready('maya');
    maya.type('abc');
    await pass();
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.saveState).toBe('saved');
    maya.doc.getText('t').delete(0, 3);
    expect(maya.provider.saveState).toBe('saving');
    await pass();
    expect(maya.provider.saveState).toBe('saving');
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.saveState).toBe('saved');
  });

  it('stays saving until the second of two edits is acknowledged, one acknowledgement at a time', async () => {
    const maya = await ready('maya');
    maya.type('a');
    await pass();
    maya.type('b');
    await pass();
    expect(server.frameCount(N1, 'maya')).toBe(3);
    server.ack(N1, 'maya', 2);
    await settle();
    expect(maya.provider.saveState).toBe('saving');
    server.ack(N1, 'maya', 3);
    await settle();
    expect(maya.provider.saveState).toBe('saved');
  });

  it('sends edits made within 25 ms as one frame', async () => {
    const maya = await ready('maya');
    maya.type('a');
    maya.type('b');
    maya.type('c');
    await pass();
    expect(syncFrames('maya', 'update')).toHaveLength(1);
    expect(serverText()).toBe('abc');
  });

  it('flush() sends a waiting batch at once', async () => {
    const maya = await ready('maya');
    maya.type('a');
    expect(maya.provider.unpersisted).toBe(true);
    maya.provider.flush();
    await settle();
    expect(serverText()).toBe('a');
    expect(syncFrames('maya', 'update')).toHaveLength(1);
    await pass();
    expect(syncFrames('maya', 'update')).toHaveLength(1);
    expect(maya.provider.unpersisted).toBe(true);
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.unpersisted).toBe(false);
  });

  it('destroy() sends a waiting batch before leave', async () => {
    const maya = await ready('maya');
    maya.type('last words');
    maya.provider.destroy();
    await settle();
    expect(serverText()).toBe('last words');
    const tail = received('maya')
      .filter((f) => f.kind !== 'awareness')
      .slice(-2);
    expect(tail.map((f) => f.t ?? f.sync)).toEqual(['update', 'leave']);
  });

  it('tells subscribers about changes, and never after destroy', async () => {
    const maya = await ready('maya');
    const calls: string[] = [];
    maya.provider.subscribeExtra((s) => calls.push(s.saveState));
    maya.type('a');
    await pass();
    server.ack(N1, 'maya');
    await settle();
    expect(calls).toEqual(['saving', 'saved']);
    maya.provider.destroy();
    server.sendControl('maya', N1, { t: 'warning', reason: 'large' });
    await settle();
    expect(calls).toEqual(['saving', 'saved']);
  });
});

describe('reconnect', () => {
  it('keeps edits made while down, goes offline after 5 s, and the next join carries the edits', async () => {
    const maya = await ready('maya', N1, { baseMs: 10_000, maxMs: 10_000 });
    const tom = await ready('tom');
    maya.type('base');
    await pass();
    server.ack(N1, 'maya');
    await settle();
    expect(tom.text()).toBe('base');

    server.dropSocket('maya');
    await settle();
    expect(maya.provider.status).toBe('offline');
    maya.doc.getText('t').delete(0, 2);
    maya.type('!');
    tom.type(' from tom');
    await pass();
    expect(maya.provider.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(5000);
    expect(maya.provider.saveState).toBe('offline');
    expect(maya.provider.unpersisted).toBe(true);
    const updatesBefore = syncFrames('maya', 'update').length;
    expect(updatesBefore).toBe(1); // only 'base', sent before the drop

    await vi.advanceTimersByTimeAsync(5500);
    await settle();
    expect(maya.provider.status).toBe('connected');
    // the counters restarted: the new join's SyncStep2 is frame 1 and carries the edits
    expect(server.frameCount(N1, 'maya')).toBe(1);
    expect(maya.provider.saveState).toBe('saving');
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.saveState).toBe('saved');
    await pass();
    expect(maya.text()).toBe(tom.text());
    expect(maya.text()).toMatch(/^se(! from tom| from tom!)$/);
    expect(serverText()).toBe(maya.text());
  });

  it('waits 500 ms before the first retry, doubles the delay and starts again after a successful join', async () => {
    const maya = await ready('maya');
    server.dropSocket('maya');
    await settle();
    await vi.advanceTimersByTimeAsync(499);
    expect(server.socketCount('maya')).toBe(0);
    vi.advanceTimersByTime(1); // the new socket exists but has not been served yet
    expect(server.socketCount('maya')).toBe(1);
    // lost again before the join: the next delay is 1000 ms
    server.dropSocket('maya');
    await settle();
    await vi.advanceTimersByTimeAsync(999);
    expect(server.socketCount('maya')).toBe(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(server.socketCount('maya')).toBe(1);
    await settle();
    expect(maya.provider.status).toBe('connected');
    // the join succeeded: back to 500 ms
    server.dropSocket('maya');
    await settle();
    await vi.advanceTimersByTimeAsync(500);
    expect(server.socketCount('maya')).toBe(1);
  });

  it('sends nothing as an Update for edits made before the join SyncStep2: one SyncStep2 carries them', async () => {
    const maya = rig('maya');
    maya.type('early bird');
    await pass();
    expect(serverText()).toBe('early bird');
    expect(syncFrames('maya', 'update')).toHaveLength(0);
    expect(syncFrames('maya', 'step2')).toHaveLength(1);
    expect(maya.provider.unpersisted).toBe(true);
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.unpersisted).toBe(false);
  });
});

describe('closes the server sends', () => {
  it('closed{resync} rejoins at once and converges, an edit that depended on the refused frame included', async () => {
    const maya = await ready('maya');
    const tom = await ready('tom');
    maya.type('one');
    await pass();
    server.refuseNextFrame('maya');
    maya.type(' two');
    await pass();
    maya.type(' three');
    await pass();
    await pass();
    expect(controls('maya', 'join')).toHaveLength(2);
    expect(serverText()).toBe('one two three');
    expect(tom.text()).toBe('one two three');
    expect(maya.provider.status).toBe('connected');
  });

  it('tells subscribeResync about each resync and whether local content was unsaved', async () => {
    const maya = await ready('maya');
    const told: boolean[] = [];
    maya.provider.subscribeResync(({ unsent }) => told.push(unsent));
    server.refuseNextFrame('maya', 2); // the Update, then the rejoin's SyncStep2 (still unsaved)
    maya.type('x');
    await pass();
    expect(told).toEqual([true, true]);
  });

  it('lets a resync listener destroy the provider: nothing is sent or rejoined afterwards', async () => {
    const maya = await ready('maya');
    maya.provider.subscribeResync(() => {
      maya.provider.destroy();
    });
    server.refuseNextFrame('maya');
    maya.type('x');
    await pass();
    const joins = controls('maya', 'join').length;
    await vi.advanceTimersByTimeAsync(2000);
    await settle();
    expect(controls('maya', 'join')).toHaveLength(joins);
  });

  it('makes repeated resyncs wait for the backoff', async () => {
    const maya = await ready('maya');
    server.refuseNextFrame('maya', 2); // the Update, then the rejoin's SyncStep2
    maya.type('x');
    await pass();
    expect(controls('maya', 'join')).toHaveLength(2); // the first rejoin was at once, the second waits
    await settle();
    expect(controls('maya', 'join')).toHaveLength(2);
    // 30 ms have passed since the refusal; the backoff step is 500 ms
    await vi.advanceTimersByTimeAsync(469);
    expect(controls('maya', 'join')).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(100);
    await settle();
    expect(controls('maya', 'join')).toHaveLength(3);
    expect(serverText()).toBe('x');
  });

  it('closed{capacity} rejoins with backoff', async () => {
    const maya = await ready('maya');
    server.close(N1, 'capacity');
    await settle();
    expect(controls('maya', 'join')).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(499);
    expect(controls('maya', 'join')).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    await settle();
    expect(controls('maya', 'join')).toHaveLength(2);
    expect(maya.provider.closed).toBeNull();
    expect(maya.provider.status).toBe('connected');
  });

  it.each(['trashed', 'removed', 'not_found', 'disabled'] as const)(
    'closed{%s} is terminal: nothing more is sent and the save state stops changing',
    async (reason) => {
      const maya = await ready('maya');
      maya.type('a');
      await pass();
      const before = received('maya').length;
      const save = maya.provider.saveState;
      server.close(N1, reason);
      await settle();
      expect(maya.provider.closed).toBe(reason);
      maya.type('b');
      await vi.advanceTimersByTimeAsync(60_000);
      await settle();
      expect(received('maya').length).toBe(before);
      expect(maya.provider.saveState).toBe(save);
      expect(maya.provider.status).toBe('offline');
    },
  );

  it('close code 4401 is terminal for every note and the client does not reconnect', async () => {
    const maya = await ready('maya');
    const second = maya.join(N2);
    await settle();
    server.closeSocket('maya', 4401);
    await settle();
    expect(maya.provider.closed).toBe('unauthenticated');
    expect(second.provider.closed).toBe('unauthenticated');
    await vi.advanceTimersByTimeAsync(120_000);
    expect(server.socketCount('maya')).toBe(0);
    const late = maya.join(N1);
    await settle();
    expect(late.provider.closed).toBe('unauthenticated');
    expect(server.socketCount('maya')).toBe(0);
  });

  it('close code 4404 (not enabled) closes every note without a retry, and a later join works again', async () => {
    const maya = await ready('maya');
    const second = maya.join(N2);
    await settle();
    server.closeSocket('maya', 4404);
    await settle();
    expect(maya.provider.closed).toBe('unavailable');
    expect(second.provider.closed).toBe('unavailable');
    await vi.advanceTimersByTimeAsync(120_000);
    expect(server.socketCount('maya')).toBe(0);
    // Notes was enabled again: the same client joins a page and opens a new socket, no reload.
    const late = maya.join(N1);
    await settle();
    expect(late.provider.closed).toBeNull();
    expect(late.provider.synced).toBe(true);
    expect(server.socketCount('maya')).toBe(1);
  });

  it('a join while Notes is still not enabled is closed again by the new socket', async () => {
    const maya = await ready('maya');
    server.closeSocket('maya', 4404);
    await settle();
    const late = maya.join(N1);
    await settle();
    server.closeSocket('maya', 4404);
    await settle();
    expect(late.provider.closed).toBe('unavailable');
    await vi.advanceTimersByTimeAsync(120_000);
    expect(server.socketCount('maya')).toBe(0);
  });
});

describe('access', () => {
  it('joins a viewer read-only and follows read_only and setRole', async () => {
    server.setRole(N1, 'tom', 'viewer');
    const tom = await ready('tom');
    // The leader says `read_only{role}` right after `joined` (socket.rs finish_join).
    expect(tom.provider.access).toEqual({ role: 'viewer', readOnly: true, reason: 'role' });
    server.setRole(N1, 'tom', 'commenter');
    await settle();
    expect(tom.provider.access).toEqual({ role: 'commenter', readOnly: true, reason: 'role' });
    server.sendControl('tom', N1, { t: 'read_only', reason: 'too_large' });
    await settle();
    expect(tom.provider.access).toEqual({ role: 'commenter', readOnly: true, reason: 'too_large' });
  });

  it('keeps the read-only reason through a re-evaluation joined that stays read-only', async () => {
    // The leader sends `read_only` when a session turns read-only, not again when a later
    // re-evaluation `joined` finds it read-only still, so the reason must survive that `joined`.
    server.setRole(N1, 'tom', 'viewer');
    const tom = await ready('tom');
    server.sendControl('tom', N1, { t: 'read_only', reason: 'too_large' });
    await settle();
    server.setRole(N1, 'tom', 'commenter');
    await settle();
    expect(tom.provider.access).toEqual({ role: 'commenter', readOnly: true, reason: 'too_large' });
  });

  it('shows the reason role when an editor is demoted (joined, then read_only{role})', async () => {
    const maya = await ready('maya');
    expect(maya.provider.access).toEqual({ role: 'editor', readOnly: false });
    server.setRole(N1, 'maya', 'viewer');
    await settle();
    expect(maya.provider.access).toEqual({ role: 'viewer', readOnly: true, reason: 'role' });
  });

  it('exposes warning{large}', async () => {
    const maya = await ready('maya');
    expect(maya.provider.warning).toBeNull();
    server.sendControl('maya', N1, { t: 'warning', reason: 'large' });
    await settle();
    expect(maya.provider.warning).toBe('large');
  });

  it('keeps the session and the frame counters through a re-evaluation joined (editor to admin)', async () => {
    const maya = await ready('maya');
    maya.type('a');
    await pass();
    expect(server.frameCount(N1, 'maya')).toBe(2);
    server.setRole(N1, 'maya', 'admin');
    await settle();
    expect(maya.provider.access).toEqual({ role: 'admin', readOnly: false });
    expect(controls('maya', 'join')).toHaveLength(1);
    expect(controls('maya', 'leave')).toHaveLength(0);
    maya.type('b');
    await pass();
    expect(server.frameCount(N1, 'maya')).toBe(3);
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.saveState).toBe('saved');
  });

  it('never shows Saved too early after a role change mid-session: persisted counts from the join, not from the re-evaluation joined (WK2b H1)', async () => {
    // The leader numbers a session's Update and SyncStep2 frames from its actor join (actor.rs
    // `Sess.frames`); a re-evaluation `joined` after a role change does not restart the count
    // (socket.rs `apply_access`), although docs/dev-setup.md words it as "after each joined".
    const maya = await ready('maya');
    maya.type('a'); // frame 2 (frame 1 is the SyncStep2 that answered the server's SyncStep1)
    await pass();
    server.setRole(N1, 'maya', 'admin');
    await settle();
    maya.type('b'); // frame 3
    await pass();
    expect(server.frameCount(N1, 'maya')).toBe(3);
    expect(maya.provider.saveState).toBe('saving');
    // A count that restarted at the re-evaluation would make frame 3 the provider's frame 1, and
    // this acknowledgement of frame 1 would then read Saved with 'a' and 'b' unsaved.
    server.ack(N1, 'maya', 1);
    await settle();
    expect(maya.provider.saveState).toBe('saving');
    server.ack(N1, 'maya', 2);
    await settle();
    expect(maya.provider.saveState).toBe('saving');
    server.ack(N1, 'maya', 3);
    await settle();
    expect(maya.provider.saveState).toBe('saved');
  });

  it('promotion (viewer to editor) leaves and joins afresh, runs the full handshake, then an edit is saved', async () => {
    server.setRole(N1, 'tom', 'viewer');
    const tom = await ready('tom');
    server.setRole(N1, 'tom', 'editor');
    await settle();
    expect(
      received('tom')
        .filter((f) => f.kind === 'control')
        .map((f) => f.t),
    ).toEqual(['join', 'leave', 'join']);
    expect(tom.provider.access).toEqual({ role: 'editor', readOnly: false });
    expect(syncFrames('tom', 'step2')).toHaveLength(1); // answered the new join's SyncStep1
    expect(server.frameCount(N1, 'tom')).toBe(1);
    tom.type('now I can write');
    await pass();
    expect(serverText()).toBe('now I can write');
    expect(server.frameCount(N1, 'tom')).toBe(2);
    expect(tom.provider.saveState).toBe('saving');
    server.ack(N1, 'tom');
    await settle();
    expect(tom.provider.saveState).toBe('saved');
  });
});

describe('no false Saved', () => {
  it('reads saving for 5 s and offline after a drop before the acknowledgement, until the next join SyncStep2 is acknowledged', async () => {
    const maya = await ready('maya', N1, { baseMs: 20_000, maxMs: 20_000 });
    maya.type('a');
    await pass();
    expect(serverText()).toBe('a');
    server.dropSocket('maya');
    await settle();
    expect(maya.provider.saveState).toBe('saving');
    expect(maya.provider.unpersisted).toBe(true);
    await vi.advanceTimersByTimeAsync(4999);
    expect(maya.provider.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(1);
    expect(maya.provider.saveState).toBe('offline');
    expect(maya.provider.unpersisted).toBe(true);
    await vi.advanceTimersByTimeAsync(15_000);
    await settle();
    expect(maya.provider.status).toBe('connected');
    expect(maya.provider.saveState).toBe('saving');
    expect(maya.provider.unpersisted).toBe(true);
    server.ack(N1, 'maya');
    await settle();
    expect(maya.provider.saveState).toBe('saved');
    expect(maya.provider.unpersisted).toBe(false);
  });
});

describe('read-only joins', () => {
  it('are receive-only: SyncStep1 and awareness only, synced, saved, nothing to persist', async () => {
    server.setRole(N1, 'tom', 'viewer');
    const maya = await ready('maya');
    const tom = await ready('tom');
    expect(tom.provider.synced).toBe(true);
    expect(tom.provider.saveState).toBe('saved');
    expect(tom.provider.unpersisted).toBe(false);
    maya.type('from maya');
    await pass();
    expect(tom.text()).toBe('from maya');
    // a change forced into the viewer's Y.Doc is never sent
    tom.type(' sneaky');
    await pass(200);
    expect(syncFrames('tom', 'step2')).toHaveLength(0);
    expect(syncFrames('tom', 'update')).toHaveLength(0);
    expect(syncFrames('tom', 'step1')).toHaveLength(1);
    expect(tom.provider.unpersisted).toBe(false);
    expect(tom.provider.saveState).toBe('saved');
    expect(serverText()).toBe('from maya');
  });
});

describe('rejected local content', () => {
  it('a downgrade while a change waits in the 25 ms window drops it and sets rejected', async () => {
    const maya = await ready('maya');
    maya.type('doomed');
    server.setRole(N1, 'maya', 'viewer');
    await settle();
    expect(maya.provider.rejected).toBe(true);
    expect(maya.provider.access?.readOnly).toBe(true);
    await pass(200);
    expect(syncFrames('maya', 'update')).toHaveLength(0);
    expect(serverText()).toBe('');
  });

  it('a downgrade with an unacknowledged frame sets rejected and sends nothing more', async () => {
    const maya = await ready('maya');
    maya.type('sent but not saved');
    await pass();
    server.setRole(N1, 'maya', 'viewer');
    await settle();
    expect(maya.provider.rejected).toBe(true);
    maya.type('more');
    await pass(200);
    expect(syncFrames('maya', 'update')).toHaveLength(1);
  });

  it('read_only{role} behaves like a downgrade', async () => {
    const maya = await ready('maya');
    maya.type('doomed');
    server.sendControl('maya', N1, { t: 'read_only', reason: 'role' });
    await settle();
    expect(maya.provider.rejected).toBe(true);
    await pass(200);
    expect(syncFrames('maya', 'update')).toHaveLength(0);
  });

  it('an offline edit followed by a read-only reconnect sets rejected and sends no SyncStep2', async () => {
    const maya = await ready('maya');
    server.dropSocket('maya');
    await settle();
    maya.type('written offline');
    server.setRole(N1, 'maya', 'viewer');
    const step2Before = syncFrames('maya', 'step2').length;
    await vi.advanceTimersByTimeAsync(600);
    await settle();
    expect(maya.provider.status).toBe('connected');
    expect(maya.provider.access?.readOnly).toBe(true);
    expect(maya.provider.rejected).toBe(true);
    expect(syncFrames('maya', 'step2')).toHaveLength(step2Before);
    expect(serverText()).toBe('');
    expect(maya.provider.saveState).toBe('saved');
  });

  it('a downgrade with everything acknowledged leaves rejected false', async () => {
    const maya = await ready('maya');
    maya.type('safe');
    await pass();
    server.ack(N1, 'maya');
    await settle();
    server.setRole(N1, 'maya', 'viewer');
    await settle();
    expect(maya.provider.rejected).toBe(false);
    expect(maya.provider.access?.readOnly).toBe(true);
    expect(serverText()).toBe('safe');
  });
});

describe('awareness', () => {
  it('reaches the other provider, throttled to one send per 150 ms with the latest state winning', async () => {
    const maya = await ready('maya');
    const tom = await ready('tom');
    await vi.advanceTimersByTimeAsync(200);
    const count = () => received('tom').filter((f) => f.kind === 'awareness').length;
    const before = count();
    for (const cursor of [1, 2, 3, 4]) {
      tom.awareness.setLocalStateField('cursor', cursor);
    }
    await settle();
    expect(count()).toBe(before + 1);
    await vi.advanceTimersByTimeAsync(149);
    await settle();
    expect(count()).toBe(before + 1);
    await vi.advanceTimersByTimeAsync(1);
    await settle();
    expect(count()).toBe(before + 2);
    const states = [...maya.provider.awarenessStates().values()];
    expect(states).toEqual([{ user: { id: 'tom', name: 'tom' }, cursor: 4 }]);
    await vi.advanceTimersByTimeAsync(1000);
    expect(count()).toBe(before + 2);
  });

  it('sends the full local state after a join', async () => {
    const maya = await ready('maya');
    const tom = await ready('tom');
    expect([...maya.provider.awarenessStates().values()]).toEqual([
      { user: { id: 'tom', name: 'tom' } },
    ]);
    expect([...tom.provider.awarenessStates().values()]).toEqual([
      { user: { id: 'maya', name: 'maya' } },
    ]);
  });

  it('is removed when the provider is destroyed and cleared when the socket closes', async () => {
    const maya = await ready('maya', N1, { baseMs: 20_000, maxMs: 20_000 });
    const tom = await ready('tom');
    expect(maya.provider.awarenessStates().size).toBe(1);
    server.dropSocket('maya');
    await settle();
    expect(maya.provider.awarenessStates().size).toBe(0);
    tom.provider.destroy();
    await settle();
    // maya reconnects later and sees nobody
    await vi.advanceTimersByTimeAsync(20_000);
    await settle();
    expect(maya.provider.awarenessStates().size).toBe(0);
  });

  it('tells the others when the provider is destroyed', async () => {
    const maya = await ready('maya');
    const tom = await ready('tom');
    expect(maya.provider.awarenessStates().size).toBe(1);
    tom.provider.destroy();
    await settle();
    expect(maya.provider.awarenessStates().size).toBe(0);
  });

  it('shows the synthetic agent entry of the server', async () => {
    const maya = await ready('maya');
    server.setAwareness(N1, 900, {
      user: { id: 'tom', name: 'Docs agent', agent: { ref: 'AG-1' } },
    });
    await settle();
    expect(maya.provider.awarenessStates().get(900)).toEqual({
      user: { id: 'tom', name: 'Docs agent', agent: { ref: 'AG-1' } },
    });
  });
});

describe('destroy', () => {
  it('sends leave, calls no listener afterwards and ignores late frames', async () => {
    const maya = await ready('maya');
    const tom = await ready('tom');
    const calls: string[] = [];
    maya.provider.subscribe(() => calls.push('state'));
    maya.provider.subscribeExtra(() => calls.push('extra'));
    maya.provider.destroy();
    await settle();
    expect(controls('maya', 'leave')).toHaveLength(1);
    tom.type('after you left');
    await pass();
    server.sendControl('maya', N1, { t: 'closed', reason: 'trashed' });
    server.sendControl('maya', N1, { t: 'warning', reason: 'large' });
    await settle();
    expect(calls).toEqual([]);
    expect(maya.text()).toBe('');
    expect(maya.provider.closed).toBeNull();
    maya.provider.destroy(); // idempotent
    expect(controls('maya', 'leave')).toHaveLength(1);
  });

  it('removes the doc and awareness listeners: later local edits are not sent', async () => {
    const maya = await ready('maya');
    maya.provider.destroy();
    await settle();
    maya.type('too late');
    await pass(100);
    expect(serverText()).toBe('');
  });
});
