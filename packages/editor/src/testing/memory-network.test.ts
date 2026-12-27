import { Awareness } from 'y-protocols/awareness';
import { afterEach, describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import type { CollabConnection, CollabState } from '../collab/types.ts';
import { createMemoryNetwork } from './index.ts';

type Peer = { doc: Y.Doc; awareness: Awareness; connection: CollabConnection };

const cleanup: Awareness[] = [];
afterEach(() => {
  for (const awareness of cleanup.splice(0)) awareness.destroy();
});

function join(
  network: ReturnType<typeof createMemoryNetwork>,
  docRef = 'N-1',
  seed?: (doc: Y.Doc) => void,
): Peer {
  const doc = new Y.Doc();
  seed?.(doc);
  const awareness = new Awareness(doc);
  cleanup.push(awareness);
  const connection = network.connect({ docRef, doc, awareness });
  return { doc, awareness, connection };
}

const text = (peer: Peer) => peer.doc.getText('t').toJSON();
const type = (peer: Peer, at: number, value: string): void => {
  peer.doc.getText('t').insert(at, value);
};

describe('createMemoryNetwork, sync delivery', () => {
  it('relays document updates to every other peer at once', () => {
    const net = createMemoryNetwork();
    const a = join(net);
    const b = join(net);
    const c = join(net);
    type(a, 0, 'hello');
    expect([text(b), text(c)]).toEqual(['hello', 'hello']);
    type(c, 5, '!');
    expect([text(a), text(b)]).toEqual(['hello!', 'hello!']);
  });

  it('does not mix rooms', () => {
    const net = createMemoryNetwork();
    const a = join(net, 'N-1');
    const other = join(net, 'N-2');
    type(a, 0, 'x');
    expect(text(other)).toBe('');
  });

  it('is synced right away and takes the existing state of the room on join', () => {
    const net = createMemoryNetwork();
    const a = join(net);
    type(a, 0, 'abc');
    const b = join(net);
    expect(b.connection.synced).toBe(true);
    expect(b.connection.status).toBe('connected');
    expect(text(b)).toBe('abc');
  });

  it('sends state the joining peer already had to the room (both ways)', () => {
    const net = createMemoryNetwork();
    const a = join(net);
    type(a, 0, 'abc');
    const b = join(net, 'N-1', (doc) => {
      doc.getText('local').insert(0, 'offline work');
    });
    expect(a.doc.getText('local').toJSON()).toBe('offline work');
    expect(b.doc.getText('t').toJSON()).toBe('abc');
  });

  it('relays awareness states and their removal', () => {
    const net = createMemoryNetwork();
    const a = join(net);
    const b = join(net);
    a.awareness.setLocalStateField('user', { id: 'u1', name: 'Maya' });
    expect(b.awareness.getStates().get(a.doc.clientID)).toEqual({
      user: { id: 'u1', name: 'Maya' },
    });
    // A new peer sees the states that exist already.
    const c = join(net);
    expect(c.awareness.getStates().get(a.doc.clientID)).toEqual({
      user: { id: 'u1', name: 'Maya' },
    });
    a.awareness.setLocalState(null);
    expect(b.awareness.getStates().has(a.doc.clientID)).toBe(false);
    expect(c.awareness.getStates().has(a.doc.clientID)).toBe(false);
  });

  it('destroy leaves the room and removes the awareness state of the peer', () => {
    const net = createMemoryNetwork();
    const a = join(net);
    const b = join(net);
    a.awareness.setLocalStateField('user', { id: 'u1', name: 'Maya' });
    expect(b.awareness.getStates().has(a.doc.clientID)).toBe(true);
    a.connection.destroy();
    expect(b.awareness.getStates().has(a.doc.clientID)).toBe(false);
    type(a, 0, 'after destroy');
    type(b, 0, 'b');
    expect(text(b)).toBe('b');
    expect(text(a)).toBe('after destroy');
  });
});

describe('createMemoryNetwork, manual delivery', () => {
  it('holds updates until flush and reports how many are pending', () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = join(net);
    const b = join(net);
    net.flush();
    type(a, 0, 'one');
    expect(text(b)).toBe('');
    expect(net.pending).toBeGreaterThan(0);
    net.flush();
    expect(text(b)).toBe('one');
    expect(net.pending).toBe(0);
  });

  it('is synced only once the initial exchange is flushed', () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const first = join(net);
    net.flush();
    type(first, 0, 'abc');
    const late = join(net);
    const seen: CollabState[] = [];
    late.connection.subscribe((state) => seen.push(state));
    expect(late.connection.synced).toBe(false);
    expect(late.connection.status).toBe('connecting');
    expect(text(late)).toBe('');
    net.flush();
    expect(late.connection.synced).toBe(true);
    expect(late.connection.status).toBe('connected');
    expect(text(late)).toBe('abc');
    expect(seen.at(-1)).toEqual({ status: 'connected', synced: true });
  });

  it('delivers one chosen message at a time, in any order', () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = join(net);
    const b = join(net);
    net.flush();
    type(a, 0, 'x');
    type(a, 1, 'y');
    type(a, 2, 'z');
    expect(net.pending).toBe(3);
    // Newest first: Yjs holds back updates whose predecessors are missing.
    expect(net.deliver(() => 2)).toBe(true);
    expect(text(b)).toBe('');
    net.deliver(() => 1);
    net.deliver(() => 0);
    expect(text(b)).toBe('xyz');
    expect(net.deliver()).toBe(false);
  });

  it('queues per recipient and drops what is queued for a destroyed peer', () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = join(net);
    const b = join(net);
    net.flush();
    type(a, 0, 'q');
    b.connection.destroy();
    net.flush();
    expect(text(b)).toBe('');
  });
});

describe('createMemoryNetwork, going offline', () => {
  it('stops relaying while offline and resyncs by state vector when back', () => {
    const net = createMemoryNetwork();
    const a = join(net);
    const b = join(net);
    const statuses: string[] = [];
    b.connection.subscribe((state) => statuses.push(state.status));

    net.setOnline(b.doc, false);
    expect(b.connection.status).toBe('offline');
    expect(b.connection.synced).toBe(true);
    type(a, 0, 'from a');
    type(b, 0, 'from b');
    expect(text(a)).toBe('from a');
    expect(text(b)).toBe('from b');

    net.setOnline(b.doc, true);
    expect(text(a)).toBe(text(b));
    expect(text(a)).toContain('from a');
    expect(text(a)).toContain('from b');
    expect(b.connection.status).toBe('connected');
    expect(statuses).toEqual(['offline', 'connecting', 'connected']);
  });

  it('removes the awareness state of an offline peer at the others and restores it', () => {
    const net = createMemoryNetwork();
    const a = join(net);
    const b = join(net);
    a.awareness.setLocalStateField('user', { id: 'u1', name: 'Maya' });
    b.awareness.setLocalStateField('user', { id: 'u2', name: 'Noor' });
    net.setOnline(b.doc, false);
    expect(a.awareness.getStates().has(b.doc.clientID)).toBe(false);
    expect(b.awareness.getStates().has(a.doc.clientID)).toBe(false);
    net.setOnline(b.doc, true);
    expect(a.awareness.getStates().get(b.doc.clientID)).toEqual({
      user: { id: 'u2', name: 'Noor' },
    });
    expect(b.awareness.getStates().get(a.doc.clientID)).toEqual({
      user: { id: 'u1', name: 'Maya' },
    });
  });

  it('in manual delivery the resync completes on flush', () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = join(net);
    const b = join(net);
    net.flush();
    net.setOnline(b.doc, false);
    type(a, 0, 'A');
    type(b, 0, 'B');
    net.flush();
    expect(text(a)).toBe('A');
    net.setOnline(b.doc, true);
    expect(b.connection.status).toBe('connecting');
    net.flush();
    expect(b.connection.status).toBe('connected');
    expect(text(a)).toBe(text(b));
    expect(text(a)).toHaveLength(2);
  });
});

describe('createMemoryNetwork, connection lifecycle', () => {
  it('stops calling listeners after destroy and unsubscribes work', () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = join(net);
    const calls: CollabState[] = [];
    const off = a.connection.subscribe((state) => calls.push(state));
    const never = a.connection.subscribe(() => calls.push({ status: 'offline', synced: false }));
    never();
    a.connection.destroy();
    net.flush();
    off();
    expect(calls).toEqual([]);
  });

  it('destroy before sync leaves the connection unsynced', () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = join(net);
    a.connection.destroy();
    net.flush();
    expect(a.connection.synced).toBe(false);
  });
});
