import { Awareness } from 'y-protocols/awareness';
import { describe, expect, it, vi } from 'vitest';
import * as Y from 'yjs';
import { createCaretProvider } from './caret-provider.ts';
import type { CollabConnection, CollabState } from './types.ts';

/** A hand-driven connection: tests decide when it syncs. */
function fakeConnection(synced = false) {
  const state: CollabState = { status: synced ? 'connected' : 'connecting', synced };
  const listeners = new Set<(s: CollabState) => void>();
  const connection: CollabConnection = {
    get status() {
      return state.status;
    },
    get synced() {
      return state.synced;
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    destroy() {
      listeners.clear();
    },
  };
  return {
    connection,
    sync() {
      state.status = 'connected';
      state.synced = true;
      for (const listener of [...listeners]) listener({ ...state });
    },
    notify() {
      for (const listener of [...listeners]) listener({ ...state });
    },
    listenerCount: () => listeners.size,
  };
}

const awareness = () => new Awareness(new Y.Doc());

describe('createCaretProvider', () => {
  it('exposes the awareness it was given', () => {
    const aw = awareness();
    const provider = createCaretProvider(fakeConnection().connection, aw);
    expect(provider.awareness).toBe(aw);
    aw.destroy();
  });

  it("emits 'synced' once when a delayed connection syncs", () => {
    const fake = fakeConnection();
    const provider = createCaretProvider(fake.connection, awareness());
    const listener = vi.fn();
    provider.on('synced', listener);
    expect(listener).not.toHaveBeenCalled();
    fake.notify(); // a status change without sync
    expect(listener).not.toHaveBeenCalled();
    fake.sync();
    fake.sync();
    fake.notify();
    expect(listener).toHaveBeenCalledTimes(1);
  });

  it('calls a listener added to an already-synced connection on the next microtask', async () => {
    const provider = createCaretProvider(fakeConnection(true).connection, awareness());
    const listener = vi.fn();
    provider.on('synced', listener);
    expect(listener).not.toHaveBeenCalled();
    await Promise.resolve();
    expect(listener).toHaveBeenCalledTimes(1);
  });

  it('does not call a listener removed before the microtask', async () => {
    const provider = createCaretProvider(fakeConnection(true).connection, awareness());
    const listener = vi.fn();
    provider.on('synced', listener);
    provider.off('synced', listener);
    await Promise.resolve();
    expect(listener).not.toHaveBeenCalled();
  });

  it('off removes a listener before sync', () => {
    const fake = fakeConnection();
    const provider = createCaretProvider(fake.connection, awareness());
    const kept = vi.fn();
    const removed = vi.fn();
    provider.on('synced', kept);
    provider.on('synced', removed);
    provider.off('synced', removed);
    fake.sync();
    expect(kept).toHaveBeenCalledTimes(1);
    expect(removed).not.toHaveBeenCalled();
  });

  it('a listener may remove itself while it is called', () => {
    const fake = fakeConnection();
    const provider = createCaretProvider(fake.connection, awareness());
    const other = vi.fn();
    const self = vi.fn(() => {
      provider.off('synced', self);
    });
    provider.on('synced', self);
    provider.on('synced', other);
    fake.sync();
    expect(self).toHaveBeenCalledTimes(1);
    expect(other).toHaveBeenCalledTimes(1);
  });

  it('ignores events other than synced', () => {
    const fake = fakeConnection();
    const provider = createCaretProvider(fake.connection, awareness());
    const listener = vi.fn();
    provider.on('status', listener);
    fake.sync();
    expect(listener).not.toHaveBeenCalled();
  });

  it('calls no listener after destroy when the sync completes later', async () => {
    const fake = fakeConnection();
    const provider = createCaretProvider(fake.connection, awareness());
    const listener = vi.fn();
    provider.on('synced', listener);
    provider.destroy();
    fake.sync();
    await Promise.resolve();
    expect(listener).not.toHaveBeenCalled();
    expect(fake.listenerCount()).toBe(0);
  });

  it('calls no listener added after destroy, even on a synced connection', async () => {
    const provider = createCaretProvider(fakeConnection(true).connection, awareness());
    provider.destroy();
    const listener = vi.fn();
    provider.on('synced', listener);
    await Promise.resolve();
    expect(listener).not.toHaveBeenCalled();
  });

  it('calls no pending microtask listener when destroyed first', async () => {
    const provider = createCaretProvider(fakeConnection(true).connection, awareness());
    const listener = vi.fn();
    provider.on('synced', listener);
    provider.destroy();
    await Promise.resolve();
    expect(listener).not.toHaveBeenCalled();
  });

  it('calls no listener after the connection itself is destroyed', () => {
    const fake = fakeConnection();
    const provider = createCaretProvider(fake.connection, awareness());
    const listener = vi.fn();
    provider.on('synced', listener);
    fake.connection.destroy();
    fake.sync();
    expect(listener).not.toHaveBeenCalled();
  });
});
