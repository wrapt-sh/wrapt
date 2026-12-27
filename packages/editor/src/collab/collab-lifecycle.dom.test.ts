import { afterEach, describe, expect, it, vi } from 'vitest';
import { createMemoryNetwork } from '../testing/index.ts';
import { blockIds, createPeer, stateOf, tick, type Peer } from './test-peer.ts';
import { jsonToYDoc } from './index.ts';

const content = {
  type: 'doc',
  content: [
    { type: 'paragraph', content: [{ type: 'text', text: 'one' }] },
    { type: 'paragraph', content: [{ type: 'text', text: 'two' }] },
  ],
};

const peers: Peer[] = [];
afterEach(() => {
  vi.restoreAllMocks();
  for (const peer of peers.splice(0)) peer.destroy();
});

/** Fails the test on anything TipTap, ProseMirror or Yjs report as an error. */
function watchErrors() {
  const errors: unknown[] = [];
  vi.spyOn(console, 'error').mockImplementation((...args: unknown[]) => errors.push(args));
  const onError = (event: ErrorEvent): void => {
    errors.push(event.error);
  };
  window.addEventListener('error', onError);
  return {
    errors,
    stop: () => {
      window.removeEventListener('error', onError);
    },
  };
}

describe('collab lifecycle', () => {
  it('delayed sync: read-only and no ids until synced, then editable with ids', async () => {
    const watch = watchErrors();
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = createPeer(net, { seed: (doc) => jsonToYDoc(content, doc) });
    peers.push(a);
    const before = stateOf(a.doc);

    await tick();
    await tick();
    expect(a.connection.synced).toBe(false);
    expect(a.editor.isEditable).toBe(false);
    expect(blockIds(a.editor).map((entry) => entry.id)).toEqual([null, null]);
    expect(stateOf(a.doc)).toEqual(before);

    net.flush();
    await tick();
    expect(a.connection.synced).toBe(true);
    expect(a.editor.isEditable).toBe(true);
    for (const { id } of blockIds(a.editor)) expect(id).toMatch(/^[0-9a-z]{10}$/);
    watch.stop();
    expect(watch.errors).toEqual([]);
  });

  it('already synced: editable at once and gets ids', async () => {
    const watch = watchErrors();
    const net = createMemoryNetwork();
    const a = createPeer(net, { seed: (doc) => jsonToYDoc(content, doc) });
    peers.push(a);
    expect(a.connection.synced).toBe(true);
    expect(a.editor.isEditable).toBe(true);
    await tick();
    for (const { id } of blockIds(a.editor)) expect(id).toMatch(/^[0-9a-z]{10}$/);
    watch.stop();
    expect(watch.errors).toEqual([]);
  });

  it('destroyed before sync: no errors, no ids, nothing written', async () => {
    const watch = watchErrors();
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = createPeer(net, { seed: (doc) => jsonToYDoc(content, doc) });
    const before = stateOf(a.doc);
    // The editor is destroyed before TipTap's own `create` timer and before the sync.
    a.editor.destroy();
    a.connection.destroy();
    net.flush();
    await tick();
    await tick();
    expect(stateOf(a.doc)).toEqual(before);
    a.destroy();
    watch.stop();
    expect(watch.errors).toEqual([]);
  });

  it('editor destroyed before sync, connection syncs afterwards: no ids are written', async () => {
    const watch = watchErrors();
    const net = createMemoryNetwork({ delivery: 'manual' });
    const a = createPeer(net, { seed: (doc) => jsonToYDoc(content, doc) });
    peers.push(a);
    const before = stateOf(a.doc);
    await tick();
    a.editor.destroy();
    net.flush();
    await tick();
    expect(a.connection.synced).toBe(true);
    expect(stateOf(a.doc)).toEqual(before);
    watch.stop();
    expect(watch.errors).toEqual([]);
  });

  it('a second peer joining late stays read-only until it has the content', async () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const first = createPeer(net, { seed: (doc) => jsonToYDoc(content, doc) });
    peers.push(first);
    net.flush();
    await tick();
    const late = createPeer(net);
    peers.push(late);
    await tick();
    expect(late.editor.isEditable).toBe(false);
    expect(late.editor.getText()).toBe('');
    net.flush();
    await tick();
    net.flush();
    expect(late.editor.isEditable).toBe(true);
    expect(late.editor.getText()).toContain('one');
    expect(blockIds(late.editor)).toEqual(blockIds(first.editor));
  });
});
