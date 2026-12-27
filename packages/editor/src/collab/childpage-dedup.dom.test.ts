import type { Editor } from '@tiptap/core';
import { afterEach, describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import { oneChildPagePerKey } from '../react/extensions.ts';
import { createMemoryNetwork } from '../testing/index.ts';
import { jsonToYDoc, yDocToJSON } from './index.ts';
import { createPeer, tick, undoManagerOf, type Peer } from './test-peer.ts';

type J = Record<string, unknown>;
const para = (value: string): J => ({
  type: 'paragraph',
  content: [{ type: 'text', text: value }],
});
const child = (key: string): J => ({ type: 'childPage', attrs: { note_id: key } });

const peers: Peer[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
});

const countIn = (json: unknown, key: string): number => {
  let n = 0;
  const walk = (node: unknown): void => {
    if (typeof node !== 'object' || node === null) return;
    const rec = node as { type?: string; attrs?: { note_id?: string }; content?: unknown[] };
    if (rec.type === 'childPage' && rec.attrs?.note_id === key) n += 1;
    rec.content?.forEach(walk);
  };
  walk(json);
  return n;
};
const countInDoc = (doc: Y.Doc, key: string): number => countIn(yDocToJSON(doc), key);
const countInEditor = (editor: Editor, key: string): number => countIn(editor.getJSON(), key);

describe('one childPage per key, collaborative', () => {
  it('a duplicate arriving from a remote peer is cleaned up in the shared Y.Doc without further typing', async () => {
    const net = createMemoryNetwork();
    const a = createPeer(net, {
      extra: [oneChildPagePerKey],
      seed: (doc) => jsonToYDoc({ type: 'doc', content: [para('top'), child('N-9')] }, doc),
    });
    // The "server": a peer without the plugin that appends the same key.
    const server = createPeer(net);
    peers.push(a, server);
    await tick();
    await tick();
    expect(countInDoc(server.doc, 'N-9')).toBe(1);

    server.editor.commands.insertContentAt(server.editor.state.doc.content.size, child('N-9'));
    await tick();
    await tick();
    await tick();

    expect(countInEditor(a.editor, 'N-9')).toBe(1);
    expect(countInDoc(a.doc, 'N-9')).toBe(1);
    expect(countInDoc(server.doc, 'N-9')).toBe(1);
  });

  it('the cleanup of a remote duplicate is not an undo step', async () => {
    const net = createMemoryNetwork();
    const a = createPeer(net, {
      extra: [oneChildPagePerKey],
      seed: (doc) => jsonToYDoc({ type: 'doc', content: [para('top'), child('N-9')] }, doc),
    });
    const server = createPeer(net);
    peers.push(a, server);
    await tick();
    await tick();
    const stackBefore = undoManagerOf(a.editor).undoStack.length;
    server.editor.commands.insertContentAt(server.editor.state.doc.content.size, child('N-9'));
    await tick();
    await tick();
    await tick();
    // Nothing was added to the undo stack by the cleanup.
    expect(undoManagerOf(a.editor).undoStack.length).toBe(stackBefore);
    expect(countInDoc(a.doc, 'N-9')).toBe(1);
  });

  it('local insertion of a key the server block already holds is one undo step back to the original', async () => {
    const net = createMemoryNetwork();
    const a = createPeer(net, {
      extra: [oneChildPagePerKey],
      seed: (doc) =>
        jsonToYDoc({ type: 'doc', content: [para('top'), para('end'), child('N-9')] }, doc),
    });
    peers.push(a);
    await tick();
    await tick();
    const before = JSON.stringify(a.editor.getJSON());
    a.editor.commands.insertContentAt(1, child('N-9'));
    expect(countInEditor(a.editor, 'N-9')).toBe(1);
    expect(countInDoc(a.doc, 'N-9')).toBe(1);

    expect(a.editor.commands.undo()).toBe(true);
    expect(countInEditor(a.editor, 'N-9')).toBe(1);
    expect(countInDoc(a.doc, 'N-9')).toBe(1);
    expect(JSON.stringify(a.editor.getJSON())).toBe(before);
  });
});
