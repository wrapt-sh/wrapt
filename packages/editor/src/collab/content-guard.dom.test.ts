import { afterEach, describe, expect, it, vi } from 'vitest';
import * as Y from 'yjs';
import { createMemoryNetwork } from '../testing/index.ts';
import {
  createPeer,
  endStep,
  pressUndoKey,
  stateOf,
  tick,
  typeAtEnd,
  undoManagerOf,
  type Peer,
} from './test-peer.ts';
import { jsonToYDoc, XML_FIELD, yDocToJSON } from './index.ts';

type J = Record<string, unknown>;
const para = (value: string): J => ({
  type: 'paragraph',
  content: [{ type: 'text', text: value }],
});
const baseDoc = (): J => ({
  type: 'doc',
  content: [
    { type: 'heading', attrs: { level: 2 }, content: [{ type: 'text', text: 'Title text' }] },
    para('Body text of the note'),
  ],
});

const fragmentOf = (doc: Y.Doc): Y.XmlFragment => doc.getXmlFragment(XML_FIELD);
const elementAt = (doc: Y.Doc, index: number): Y.XmlElement =>
  fragmentOf(doc).get(index) as Y.XmlElement;
const textOf = (element: Y.XmlElement): Y.XmlText => element.get(0) as Y.XmlText;

type Kind = {
  name: string;
  /** The text the description must mention. */
  mentions: string;
  corrupt(doc: Y.Doc): void;
};

const KINDS: Kind[] = [
  {
    name: 'an unknown element',
    mentions: 'bogusNode',
    corrupt: (doc) => {
      doc.transact(() => {
        fragmentOf(doc).insert(1, [new Y.XmlElement('bogusNode')]);
      });
    },
  },
  {
    name: 'an unknown attribute on a paragraph',
    mentions: 'future_flag',
    corrupt: (doc) => {
      elementAt(doc, 1).setAttribute('future_flag', 'on');
    },
  },
  {
    name: 'an unknown attribute on a heading',
    mentions: 'future_flag',
    corrupt: (doc) => {
      elementAt(doc, 0).setAttribute('future_flag', 'on');
    },
  },
  {
    name: 'an unknown mark name',
    mentions: 'sparkle',
    corrupt: (doc) => {
      textOf(elementAt(doc, 1)).format(0, 4, { sparkle: {} });
    },
  },
  {
    name: 'an unknown attribute on a known mark',
    mentions: 'weight',
    corrupt: (doc) => {
      textOf(elementAt(doc, 1)).format(0, 4, { bold: { weight: 900 } });
    },
  },
];

const peers: Peer[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
});
const track = (peer: Peer): Peer => {
  peers.push(peer);
  return peer;
};

/** Everything a user can do locally; none of it may change the Y.Doc once content is incompatible. */
async function exerciseLocally(peer: Peer): Promise<void> {
  const { editor } = peer;
  typeAtEnd(editor, ' typed');
  editor.commands.insertContent('more');
  editor.chain().setHeading({ level: 1 }).run();
  editor.commands.undo();
  editor.commands.redo();
  pressUndoKey(editor, 'undo');
  pressUndoKey(editor, 'redo');
  pressUndoKey(editor, 'redo-y');
  // UniqueID writes ids on `synced`, after a timer; give it every chance.
  await tick();
  await tick();
}

describe('content guard, compatible content', () => {
  it('passes a compatible document, stays editable and undo works', async () => {
    const net = createMemoryNetwork();
    const a = track(createPeer(net, { seed: (doc) => jsonToYDoc(baseDoc(), doc) }));
    await tick();
    expect(a.collab.guard.incompatible).toBe(false);
    expect(a.editor.isEditable).toBe(true);
    typeAtEnd(a.editor, '!');
    expect(a.editor.getText()).toContain('Body text of the note!');
    expect(a.editor.commands.undo()).toBe(true);
    expect(a.editor.getText()).not.toContain('!');
    expect(a.editor.commands.redo()).toBe(true);
    expect(a.editor.getText()).toContain('Body text of the note!');
  });
});

describe.each(KINDS)('content guard: $name', (kind) => {
  it('present when the editor loads: the Y.Doc is never written', async () => {
    const net = createMemoryNetwork();
    let before: Uint8Array = new Uint8Array();
    const seed = (doc: Y.Doc): void => {
      jsonToYDoc(baseDoc(), doc);
      kind.corrupt(doc);
      before = stateOf(doc);
    };

    const a = track(createPeer(net, { seed }));
    const errors: string[] = [];
    a.collab.guard.subscribe((state) => errors.push(state.description));

    // The guard saw it before the editor was bound, and the state is unchanged by loading.
    expect(a.collab.guard.incompatible).toBe(true);
    expect(a.collab.guard.description).toContain(kind.mentions);
    expect(errors).toHaveLength(1);
    expect(errors[0]).toContain(kind.mentions);
    expect(stateOf(a.doc)).toEqual(before);

    await exerciseLocally(a);
    expect(stateOf(a.doc)).toEqual(before);
    expect(a.editor.isEditable).toBe(false);
    expect(a.editor.view.editable).toBe(false);
    expect(errors).toHaveLength(1);
  });

  it('introduced later by a remote peer: arrives, but nothing local follows', async () => {
    const net = createMemoryNetwork();
    const remote = track(createPeer(net));
    jsonToYDoc(baseDoc(), remote.doc);
    const a = track(createPeer(net));
    await tick();
    expect(a.collab.guard.incompatible).toBe(false);
    expect(yDocToJSON(a.doc)).toEqual(yDocToJSON(remote.doc));

    // Local history first: create a heading, type, undo one step. Undo and redo are both non-empty.
    a.editor.commands.setTextSelection(3);
    endStep(a.editor);
    a.editor.chain().setHeading({ level: 3 }).run();
    endStep(a.editor);
    typeAtEnd(a.editor, ' one');
    endStep(a.editor);
    typeAtEnd(a.editor, ' two');
    endStep(a.editor);
    expect(a.editor.commands.undo()).toBe(true);
    const manager = undoManagerOf(a.editor);
    expect(manager.undoStack.length).toBeGreaterThan(0);
    expect(manager.redoStack.length).toBeGreaterThan(0);
    const errors = vi.fn();
    a.collab.guard.subscribe(errors);

    // The remote peer writes incompatible content into the heading / text a is working on.
    remote.editor.destroy();
    kind.corrupt(remote.doc);
    await tick();

    expect(a.collab.guard.incompatible).toBe(true);
    expect(errors).toHaveBeenCalledTimes(1);
    expect(a.collab.guard.description).toContain(kind.mentions);
    // The content did arrive.
    expect(Y.encodeStateVector(a.doc)).toEqual(Y.encodeStateVector(remote.doc));
    expect(fragmentOf(a.doc).toJSON()).toBe(fragmentOf(remote.doc).toJSON());
    const arrived = stateOf(a.doc);

    // The guard cleared the history and stopped tracking: nothing can be applied to Yjs.
    expect(manager.undoStack).toHaveLength(0);
    expect(manager.redoStack).toHaveLength(0);
    expect(manager.trackedOrigins.size).toBe(0);

    // Even a direct call on the UndoManager (not through the editor) finds nothing to apply.
    manager.undo();
    manager.redo();
    expect(stateOf(a.doc)).toEqual(arrived);

    await exerciseLocally(a);
    expect(stateOf(a.doc)).toEqual(arrived);
    expect(a.editor.view.editable).toBe(false);
    expect(Y.encodeStateVector(remote.doc)).toEqual(Y.encodeStateVector(a.doc));
    expect(a.editor.commands.undo()).toBe(false);
    expect(a.editor.commands.redo()).toBe(false);
    expect(pressUndoKey(a.editor, 'undo')).toBe(false);
    expect(pressUndoKey(a.editor, 'redo')).toBe(false);
    expect(stateOf(a.doc)).toEqual(arrived);
    expect(a.editor.isEditable).toBe(false);
    expect(errors).toHaveBeenCalledTimes(1);
  });
});

describe('content guard: shape of the incompatibility', () => {
  it('an unknown node written by a remote peer into an editor with history does not undo into Yjs', async () => {
    const net = createMemoryNetwork();
    const remote = track(createPeer(net));
    jsonToYDoc(baseDoc(), remote.doc);
    const a = track(createPeer(net));
    await tick();
    typeAtEnd(a.editor, ' mine');
    endStep(a.editor);
    typeAtEnd(a.editor, ' more');
    endStep(a.editor);
    a.editor.commands.undo();
    remote.editor.destroy();
    fragmentOf(remote.doc).insert(2, [new Y.XmlElement('futureWidget')]);
    await tick();
    expect(a.collab.guard.incompatible).toBe(true);
    const arrived = stateOf(a.doc);
    expect(a.editor.commands.undo()).toBe(false);
    expect(a.editor.commands.redo()).toBe(false);
    expect(stateOf(a.doc)).toEqual(arrived);
  });

  it('keeps reporting after a second incompatibility but notifies once', async () => {
    const net = createMemoryNetwork();
    const a = track(createPeer(net, { seed: (doc) => jsonToYDoc(baseDoc(), doc) }));
    await tick();
    const listener = vi.fn();
    a.collab.guard.subscribe(listener);
    elementAt(a.doc, 0).setAttribute('one', '1');
    elementAt(a.doc, 1).setAttribute('two', '2');
    expect(listener).toHaveBeenCalledTimes(1);
    expect(a.collab.guard.description).toContain('one');
  });

  it('makes the view read-only by itself, without the host following the guard', async () => {
    const net = createMemoryNetwork();
    const a = track(
      createPeer(net, {
        followSync: false,
        seed: (doc) => {
          jsonToYDoc(baseDoc(), doc);
          elementAt(doc, 0).setAttribute('future_flag', 'on');
        },
      }),
    );
    await tick();
    expect(a.editor.view.editable).toBe(false);
    const healthy = track(createPeer(net, { docRef: 'N-2', followSync: false }));
    await tick();
    expect(healthy.editor.view.editable).toBe(true);
  });

  it('a subscriber added after the fact is told at once', () => {
    const net = createMemoryNetwork();
    const a = track(
      createPeer(net, {
        seed: (doc) => {
          jsonToYDoc(baseDoc(), doc);
          elementAt(doc, 0).setAttribute('future_flag', 'on');
        },
      }),
    );
    const listener = vi.fn();
    const off = a.collab.guard.subscribe(listener);
    expect(listener).toHaveBeenCalledTimes(1);
    off();
  });

  it('stays compatible for content that merely changes: formatting, attributes, splits', async () => {
    const net = createMemoryNetwork();
    const a = track(createPeer(net, { seed: (doc) => jsonToYDoc(baseDoc(), doc) }));
    await tick();
    a.editor.chain().selectAll().toggleBold().toggleItalic().toggleHighlight().run();
    a.editor.chain().setTextSelection(3).setHeading({ level: 1 }).splitBlock().run();
    a.editor.commands.setLink({ href: 'https://wrapt.example/x' });
    await tick();
    expect(a.collab.guard.incompatible).toBe(false);
  });
});
