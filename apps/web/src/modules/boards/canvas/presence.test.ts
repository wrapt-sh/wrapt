import { applyAwarenessUpdate, Awareness, encodeAwarenessUpdate } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PresenceModel, PresencePublisher, userHue } from './presence';

function peer(user: { id: string; name: string }): Awareness {
  const awareness = new Awareness(new Y.Doc());
  awareness.setLocalStateField('user', user);
  return awareness;
}

function receive(local: Awareness, remote: Awareness): void {
  applyAwarenessUpdate(local, encodeAwarenessUpdate(remote, [remote.clientID]), 'test');
}

const maya = { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' };
const tom = { id: '0192f3a0-0000-7000-8000-000000000002', name: 'Tom Becker' };

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-31T10:00:00Z'));
});
afterEach(() => {
  vi.useRealTimers();
});

describe('userHue', () => {
  it('is stable per id, in 0..359, and differs between people', () => {
    expect(userHue(maya.id)).toBe(userHue(maya.id));
    expect(userHue(maya.id)).toBeGreaterThanOrEqual(0);
    expect(userHue(maya.id)).toBeLessThan(360);
    expect(userHue(maya.id)).not.toBe(userHue(tom.id));
  });
});

describe('PresenceModel', () => {
  it('lists the others with their names, hues, cursors and selections, not the local person', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    const remote = peer(tom);
    remote.setLocalStateField('cursor', { x: 120.4, y: 80 });
    remote.setLocalStateField('selection', ['a', 'b']);
    receive(local, remote);
    const peers = model.peers();
    expect(peers).toHaveLength(1);
    expect(peers[0]).toMatchObject({
      userId: tom.id,
      name: 'Tom Becker',
      hue: userHue(tom.id),
      cursor: { x: 120.4, y: 80 },
      selection: ['a', 'b'],
    });
    model.dispose();
  });

  it('ignores states without a person and malformed cursors', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    const nameless = new Awareness(new Y.Doc());
    nameless.setLocalState({ cursor: { x: 1, y: 2 } });
    receive(local, nameless);
    const odd = peer(tom);
    odd.setLocalStateField('cursor', { x: 'left', y: NaN });
    odd.setLocalStateField('selection', ['ok', 7, null]);
    receive(local, odd);
    expect(model.peers()).toHaveLength(1);
    expect(model.peers()[0]?.cursor).toBeNull();
    expect(model.peers()[0]?.selection).toEqual(['ok']);
    model.dispose();
  });

  it('tells the listeners when somebody moves, and drops a person who leaves', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    const listener = vi.fn();
    model.subscribe(listener);
    const remote = peer(tom);
    receive(local, remote);
    expect(listener).toHaveBeenCalled();
    listener.mockClear();
    remote.setLocalStateField('cursor', { x: 5, y: 5 });
    receive(local, remote);
    expect(listener).toHaveBeenCalledTimes(1);
    remote.setLocalState(null);
    receive(local, remote);
    expect(model.peers()).toHaveLength(0);
    model.dispose();
  });

  it('hides a cursor that has not moved for the idle time, and shows it when it moves again', () => {
    const local = peer(maya);
    const model = new PresenceModel(local, { cursorTtl: 5000 });
    const listener = vi.fn();
    model.subscribe(listener);
    const remote = peer(tom);
    remote.setLocalStateField('cursor', { x: 5, y: 5 });
    receive(local, remote);
    expect(model.peers()[0]?.cursor).not.toBeNull();
    listener.mockClear();
    vi.advanceTimersByTime(4999);
    expect(model.peers()[0]?.cursor).not.toBeNull();
    vi.advanceTimersByTime(2);
    expect(model.peers()[0]?.cursor).toBeNull();
    expect(listener).toHaveBeenCalled();
    // The person stays on the list (and keeps the selection) while the cursor rests.
    expect(model.peers()).toHaveLength(1);
    remote.setLocalStateField('cursor', { x: 9, y: 9 });
    receive(local, remote);
    expect(model.peers()[0]?.cursor).toEqual({ x: 9, y: 9 });
    model.dispose();
  });

  it('returns the same list until something changes', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    receive(local, peer(tom));
    expect(model.peers()).toBe(model.peers());
    model.dispose();
  });

  it('stops listening when disposed', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    const listener = vi.fn();
    model.subscribe(listener);
    model.dispose();
    receive(local, peer(tom));
    expect(listener).not.toHaveBeenCalled();
  });
});

describe('PresencePublisher', () => {
  it('sends the first cursor at once and at most one every 50 ms after, the latest winning', () => {
    const awareness = peer(maya);
    const publisher = new PresencePublisher(awareness, { intervalMs: 50 });
    const sent: unknown[] = [];
    awareness.on('change', () => {
      sent.push(awareness.getLocalState()?.['cursor']);
    });
    publisher.cursor({ x: 1, y: 1 });
    expect(sent).toEqual([{ x: 1, y: 1 }]);
    publisher.cursor({ x: 2, y: 2 });
    publisher.cursor({ x: 3, y: 3 });
    publisher.cursor({ x: 4, y: 4 });
    expect(sent).toHaveLength(1);
    vi.advanceTimersByTime(49);
    expect(sent).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(sent).toEqual([
      { x: 1, y: 1 },
      { x: 4, y: 4 },
    ]);
    // Quiet for a while: the next one is immediate again.
    vi.advanceTimersByTime(500);
    publisher.cursor({ x: 5, y: 5 });
    expect(sent).toHaveLength(3);
    publisher.dispose();
  });

  it('rounds the cursor to whole units and clears it with null', () => {
    const awareness = peer(maya);
    const publisher = new PresencePublisher(awareness);
    publisher.cursor({ x: 10.6, y: 20.4 });
    expect(awareness.getLocalState()?.['cursor']).toEqual({ x: 11, y: 20 });
    vi.advanceTimersByTime(60);
    publisher.cursor(null);
    expect(awareness.getLocalState()?.['cursor']).toBeNull();
    publisher.dispose();
  });

  it('publishes the selection when it changes, not when it stays', () => {
    const awareness = peer(maya);
    const publisher = new PresencePublisher(awareness);
    const changes = vi.fn();
    awareness.on('change', changes);
    publisher.selection(['a']);
    publisher.selection(['a']);
    publisher.selection([]);
    expect(changes).toHaveBeenCalledTimes(2);
    expect(awareness.getLocalState()?.['selection']).toEqual([]);
    publisher.dispose();
  });

  it('clears the cursor and the selection when disposed, and sends nothing late', () => {
    const awareness = peer(maya);
    const publisher = new PresencePublisher(awareness);
    publisher.cursor({ x: 1, y: 1 });
    publisher.cursor({ x: 2, y: 2 });
    publisher.selection(['a']);
    publisher.dispose();
    expect(awareness.getLocalState()?.['cursor']).toBeNull();
    expect(awareness.getLocalState()?.['selection']).toEqual([]);
    vi.advanceTimersByTime(1000);
    expect(awareness.getLocalState()?.['cursor']).toBeNull();
  });
});

describe('viewport presence (BD7b C5)', () => {
  it('reads a peer viewport with or without the canvas size', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    const full = peer(tom);
    full.setLocalStateField('viewport', { x: -100, y: 50, zoom: 2, w: 1200, h: 800 });
    receive(local, full);
    expect(model.peers()[0]?.viewport).toEqual({ x: -100, y: 50, zoom: 2, w: 1200, h: 800 });
    full.setLocalStateField('viewport', { x: 1, y: 2, zoom: 0.5 });
    receive(local, full);
    expect(model.peers()[0]?.viewport).toEqual({ x: 1, y: 2, zoom: 0.5 });
    model.dispose();
  });

  it('is null before a peer sends one and for bad values', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    const remote = peer(tom);
    receive(local, remote);
    expect(model.peers()[0]?.viewport).toBeNull();
    for (const bad of [
      { x: NaN, y: 0, zoom: 1 },
      { x: 0, y: Infinity, zoom: 1 },
      { x: 0, y: 0, zoom: 0 },
      { x: 0, y: 0, zoom: -2 },
      { x: '1', y: 0, zoom: 1 },
      'wide',
      null,
    ]) {
      remote.setLocalStateField('viewport', bad);
      receive(local, remote);
      expect(model.peers()[0]?.viewport).toBeNull();
    }
    // A bad canvas size drops only the size.
    remote.setLocalStateField('viewport', { x: 0, y: 0, zoom: 1, w: -5, h: 10 });
    receive(local, remote);
    expect(model.peers()[0]?.viewport).toEqual({ x: 0, y: 0, zoom: 1 });
    model.dispose();
  });

  it('marks an agent presence', () => {
    const local = peer(maya);
    const model = new PresenceModel(local);
    const remote = new Awareness(new Y.Doc());
    remote.setLocalStateField('user', { ...tom, kind: 'agent' });
    receive(local, remote);
    expect(model.peers()[0]?.agent).toBe(true);
    model.dispose();
  });

  it('publishes the viewport with the canvas size at once and only when it changes', () => {
    const awareness = peer(maya);
    const publisher = new PresencePublisher(awareness);
    publisher.viewport({ x: 10, y: 20, zoom: 1.5 }, { width: 1000.4, height: 700 });
    expect(awareness.getLocalState()?.['viewport']).toEqual({
      x: 10,
      y: 20,
      zoom: 1.5,
      w: 1000,
      h: 700,
    });
    const spy = vi.fn();
    awareness.on('update', spy);
    publisher.viewport({ x: 10, y: 20, zoom: 1.5 }, { width: 1000.4, height: 700 });
    expect(spy).not.toHaveBeenCalled();
    publisher.viewport({ x: 11, y: 20, zoom: 1.5 }, { width: 1000, height: 700 });
    expect(awareness.getLocalState()?.['viewport']).toMatchObject({ x: 11 });
    publisher.viewport({ x: 11, y: 20, zoom: 1.5 });
    expect(awareness.getLocalState()?.['viewport']).toEqual({ x: 11, y: 20, zoom: 1.5 });
    publisher.dispose();
    expect(awareness.getLocalState()?.['viewport']).toBeNull();
  });
});
