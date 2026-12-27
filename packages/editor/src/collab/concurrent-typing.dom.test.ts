import { afterEach, describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import { createMemoryNetwork, type MemoryNetwork } from '../testing/index.ts';
import { jsonToYDoc, yDocToJSON } from './index.ts';
import { createPeer, tick, type Peer } from './test-peer.ts';

const peers: Peer[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
});

const paragraph = (peer: Peer): Y.XmlElement =>
  peer.doc.getXmlFragment('default').get(0) as Y.XmlElement;
const textChildren = (peer: Peer): string[] =>
  paragraph(peer)
    .toArray()
    .filter((child): child is Y.XmlText => child instanceof Y.XmlText)
    .map((child) => child.toJSON());

async function settle(net: MemoryNetwork): Promise<void> {
  for (let round = 0; round < 3; round += 1) {
    net.flush();
    await tick();
  }
  net.flush();
}

/** Two synced peers on a document whose only block is one empty paragraph with a fixed id. */
async function emptyParagraphPair() {
  const net = createMemoryNetwork({ delivery: 'manual' });
  const a = createPeer(net, {
    seed: (doc) =>
      jsonToYDoc(
        { type: 'doc', content: [{ type: 'paragraph', attrs: { id: 'fixedid001' } }] },
        doc,
      ),
  });
  const b = createPeer(net);
  peers.push(a, b);
  await settle(net);
  return { net, a, b };
}

function type(peer: Peer, where: 'start' | 'end', value: string): void {
  const size = peer.editor.state.doc.firstChild?.content.size ?? 0;
  peer.editor
    .chain()
    .insertContentAt(where === 'start' ? 1 : 1 + size, value)
    .run();
}

/** Both type into the empty paragraph while offline, then reconnect. */
async function firstTypingInOneEmptyBlock() {
  const { net, a, b } = await emptyParagraphPair();
  expect(textChildren(a)).toEqual([]);
  net.setOnline(a.doc, false);
  net.setOnline(b.doc, false);
  type(a, 'start', 'a');
  type(b, 'start', 'b');
  expect(textChildren(a)).toEqual(['a']);
  expect(textChildren(b)).toEqual(['b']);
  net.setOnline(a.doc, true);
  net.setOnline(b.doc, true);
  await settle(net);
  return { net, a, b };
}

describe('concurrent first typing in one empty block (y-tiptap 3.0.10)', () => {
  it('converges while nobody edits the merged block again (one round of concurrent typing)', async () => {
    const { a, b } = await firstTypingInOneEmptyBlock();
    // The precondition of the defect below: the paragraph holds two sibling XmlText.
    // (their order depends on the random client ids)
    expect([...textChildren(a)].sort()).toEqual(['a', 'b']);
    expect(textChildren(b)).toEqual(textChildren(a));
    expect([...a.editor.getText().split('')].sort().join('')).toBe('ab');
    expect(b.editor.getText()).toBe(a.editor.getText());
    expect(yDocToJSON(a.doc)).toEqual(yDocToJSON(b.doc));
    expect(a.editor.getJSON()).toEqual(b.editor.getJSON());
  });

  // Upstream path: node_modules/@tiptap/y-tiptap/src/lib/utils/reconciliation/updateYFragment.ts,
  // the branch `if (leftY instanceof Y.XmlText && leftP instanceof Array)`. The editor shows the two
  // sibling XmlText as one text node, so the write-back of the next local edit calls
  // `updateYText(first XmlText, "ab...")`, which inserts the other client's text into the first
  // XmlText, and then deletes the second XmlText. Both clients do that concurrently, so each text
  // lands in the first XmlText twice.
  // Expected correct result: the four characters a, b, x, y once each, in one order, identical on
  // both peers (for example "abxy"). Observed: e.g. "abxby" on both peers (one character twice). When an
  // upgrade fixes y-tiptap, `it.fails` starts to fail: turn this into a plain `it`.
  it.fails(
    'concurrent first typing in one empty block duplicates text (y-tiptap 3.0.10 updateYFragment folds sibling XmlText)',
    async () => {
      const { net, a, b } = await firstTypingInOneEmptyBlock();
      expect(textChildren(a)).toHaveLength(2);
      // Nothing is delivered in between: each client edits the merged block on its own.
      type(a, 'end', 'x');
      type(b, 'end', 'y');
      await settle(net);

      const text = a.editor.getText();
      expect(text.split('').sort().join('')).toBe('abxy');
      expect(b.editor.getText()).toBe(text);
      expect(yDocToJSON(a.doc)).toEqual(yDocToJSON(b.doc));
      expect(textChildren(a).join('')).toBe(text);
      expect(textChildren(b).join('')).toBe(text);
    },
  );
});
