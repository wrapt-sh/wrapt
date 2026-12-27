import { afterEach, describe, expect, it } from 'vitest';
import { createMemoryNetwork } from '../testing/index.ts';
import {
  createPeer,
  endStep,
  positionOf,
  pressUndoKey,
  tick,
  undoManagerOf,
  type Peer,
} from './test-peer.ts';
import { jsonToYDoc } from './index.ts';

type J = Record<string, unknown>;
const p = (value: string): J => ({ type: 'paragraph', content: [{ type: 'text', text: value }] });

const peers: Peer[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
});

async function twoPeers() {
  const net = createMemoryNetwork();
  const a = createPeer(net, {
    seed: (doc) => jsonToYDoc({ type: 'doc', content: [p('first:'), p('second:')] }, doc),
  });
  const b = createPeer(net);
  peers.push(a, b);
  await tick();
  await tick();
  return { net, a, b };
}

const typeAfter = (peer: Peer, anchor: string, text: string): void => {
  const at = positionOf(peer.editor, anchor) + anchor.length;
  peer.editor.chain().insertContentAt(at, text).run();
};

describe('collaborative undo', () => {
  it('undo removes only the local user change, on both peers; redo restores it', async () => {
    const { a, b } = await twoPeers();
    typeAfter(a, 'first:', ' alpha');
    endStep(a.editor);
    typeAfter(b, 'second:', ' beta');
    endStep(b.editor);
    expect(a.editor.getText()).toContain('first: alpha');
    expect(a.editor.getText()).toContain('second: beta');
    expect(b.editor.getText()).toEqual(a.editor.getText());

    expect(a.editor.commands.undo()).toBe(true);
    for (const peer of [a, b]) {
      expect(peer.editor.getText()).toContain('first:');
      expect(peer.editor.getText()).not.toContain('alpha');
      expect(peer.editor.getText()).toContain('second: beta');
    }

    expect(a.editor.commands.redo()).toBe(true);
    for (const peer of [a, b]) {
      expect(peer.editor.getText()).toContain('first: alpha');
      expect(peer.editor.getText()).toContain('second: beta');
    }
  });

  it("undo on the other peer does not touch the first peer's text", async () => {
    const { a, b } = await twoPeers();
    typeAfter(a, 'first:', ' alpha');
    endStep(a.editor);
    typeAfter(b, 'second:', ' beta');
    endStep(b.editor);

    expect(b.editor.commands.undo()).toBe(true);
    for (const peer of [a, b]) {
      expect(peer.editor.getText()).toContain('first: alpha');
      expect(peer.editor.getText()).not.toContain('beta');
    }
    // B has nothing more to undo: A's text is not on B's stack.
    expect(b.editor.commands.undo()).toBe(false);
    expect(a.editor.getText()).toContain('first: alpha');
  });

  it('an edit received from a peer is not on the local undo stack', async () => {
    const { a, b } = await twoPeers();
    expect(undoManagerOf(a.editor).undoStack).toHaveLength(0);
    typeAfter(b, 'second:', ' from b');
    endStep(b.editor);
    expect(a.editor.getText()).toContain('from b');
    expect(undoManagerOf(a.editor).undoStack).toHaveLength(0);
    expect(a.editor.commands.undo()).toBe(false);
    expect(a.editor.getText()).toContain('from b');
  });

  it('id assignment is not an undo step', async () => {
    const { a } = await twoPeers();
    // The ids written on sync did not create history: the first undo has nothing to undo.
    expect(undoManagerOf(a.editor).undoStack).toHaveLength(0);
  });

  it('works with Mod-z and Shift-Mod-z', async () => {
    const { a } = await twoPeers();
    typeAfter(a, 'first:', ' alpha');
    endStep(a.editor);
    expect(pressUndoKey(a.editor, 'undo')).toBe(true);
    expect(a.editor.getText()).not.toContain('alpha');
    expect(pressUndoKey(a.editor, 'redo')).toBe(true);
    expect(a.editor.getText()).toContain('alpha');
  });
});
