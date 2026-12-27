import { afterEach, describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import { createMemoryNetwork } from '../testing/index.ts';
import { blockIds, createPeer, positionOf, tick, type Peer } from './test-peer.ts';
import { jsonToYDoc } from './index.ts';

type J = Record<string, unknown>;
const p = (value: string, attrs?: J): J => ({
  type: 'paragraph',
  ...(attrs === undefined ? {} : { attrs }),
  content: [{ type: 'text', text: value }],
});
const ID = /^[0-9a-z]{10}$/;

const peers: Peer[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
});
const track = (peer: Peer): Peer => {
  peers.push(peer);
  return peer;
};

describe('block ids', () => {
  it('gives existing and new blocks ids once synced, 10 characters of [0-9a-z]', async () => {
    const net = createMemoryNetwork();
    const a = track(
      createPeer(net, {
        seed: (doc) =>
          jsonToYDoc(
            {
              type: 'doc',
              content: [
                p('first'),
                { type: 'bulletList', content: [{ type: 'listItem', content: [p('item')] }] },
              ],
            },
            doc,
          ),
      }),
    );
    await tick();
    const ids = blockIds(a.editor);
    expect(ids.map((entry) => entry.type)).toEqual([
      'paragraph',
      'bulletList',
      'listItem',
      'paragraph',
      'paragraph', // the TrailingNode extension's empty paragraph after the list
    ]);
    for (const { id } of ids) expect(id).toMatch(ID);
    expect(new Set(ids.map((entry) => entry.id)).size).toBe(ids.length);

    // A block created by splitting gets an id too.
    const at = positionOf(a.editor, 'first') + 2;
    a.editor.chain().setTextSelection(at).splitBlock().run();
    const after = blockIds(a.editor);
    expect(after).toHaveLength(ids.length + 1);
    for (const { id } of after) expect(id).toMatch(ID);
  });

  it('a split gives the new block a new id and keeps the id of the original', async () => {
    const net = createMemoryNetwork();
    const a = track(
      createPeer(net, {
        seed: (doc) => jsonToYDoc({ type: 'doc', content: [p('hello world')] }, doc),
      }),
    );
    await tick();
    const [original] = blockIds(a.editor);
    a.editor
      .chain()
      .setTextSelection(positionOf(a.editor, 'hello world') + 5)
      .splitBlock()
      .run();
    const [first, second] = blockIds(a.editor);
    expect(first?.id).toBe(original?.id);
    expect(second?.id).toMatch(ID);
    expect(second?.id).not.toBe(original?.id);
  });

  it('keeps the ids received from a peer and does not regenerate them', async () => {
    const net = createMemoryNetwork();
    const a = track(
      createPeer(net, { seed: (doc) => jsonToYDoc({ type: 'doc', content: [p('one')] }, doc) }),
    );
    const b = track(createPeer(net));
    await tick();
    await tick();
    const idsOfA = blockIds(a.editor);
    expect(blockIds(b.editor)).toEqual(idsOfA);

    // A new block made on A reaches B with the same id, and B does not rewrite it.
    a.editor
      .chain()
      .setTextSelection(positionOf(a.editor, 'one') + 3)
      .splitBlock()
      .insertContent('two')
      .run();
    await tick();
    await tick();
    const final = blockIds(a.editor);
    expect(final).toHaveLength(2);
    expect(blockIds(b.editor)).toEqual(final);
    for (const peer of [a, b]) {
      const second = (peer.doc.getXmlFragment('default').get(1) as Y.XmlElement).getAttribute('id');
      expect(second).toBe(final[1]?.id);
    }
  });

  it('keeps an id that is already in the document, including one that was set by hand', async () => {
    const net = createMemoryNetwork();
    const a = track(
      createPeer(net, {
        seed: (doc) => jsonToYDoc({ type: 'doc', content: [p('kept', { id: 'agent-made' })] }, doc),
      }),
    );
    await tick();
    expect(blockIds(a.editor)[0]?.id).toBe('agent-made');
  });

  it('gives a block that a peer wrote without an id one, before a person can type into it', async () => {
    // Typing into an id-less empty block used to throw inside y-tiptap ("Position tracking
    // requires synchronized editor text"); see the comment in extensions.ts.
    const net = createMemoryNetwork();
    const a = track(
      createPeer(net, { seed: (doc) => jsonToYDoc({ type: 'doc', content: [p('one')] }, doc) }),
    );
    const b = track(createPeer(net));
    await tick();
    await tick();

    const fragment = b.doc.getXmlFragment('default');
    fragment.insert(fragment.length, [new Y.XmlElement('paragraph')]);
    await tick();
    const last = blockIds(a.editor).at(-1);
    expect(last?.id).toMatch(ID);

    const end = a.editor.state.doc.content.size - 1;
    expect(() => {
      a.editor.view.dispatch(a.editor.state.tr.insertText('x', end));
    }).not.toThrow();
    expect(a.editor.getText()).toContain('x');
    await tick();
    expect(b.editor.getText()).toContain('x');
  });
});
