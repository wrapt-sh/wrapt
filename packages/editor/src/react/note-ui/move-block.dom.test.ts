import { Editor } from '@tiptap/core';
import { NodeSelection, TextSelection } from '@tiptap/pm/state';
import { afterEach, describe, expect, it } from 'vitest';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { collaborationExtensions, jsonToYDoc, syncEditable } from '../../collab/index.ts';
import { endStep, positionOf, pressUndoKey, tick } from '../../collab/test-peer.ts';
import { wraptExtensions } from '../../schema/index.ts';
import { tablesExtensions } from '../../schema/tables.ts';
import { createMemoryNetwork, type MemoryNetwork } from '../../testing/index.ts';
import { moveBlock } from './move-block.ts';

/** Moving blocks with Mod-Shift-Arrow: concurrent edits survive, spanning selections move together. */

const DOWN = 'Mod-Shift-ArrowDown';
const UP = 'Mod-Shift-ArrowUp';

const para = (text: string, id: string) => ({
  type: 'paragraph',
  attrs: { id },
  content: [{ type: 'text', text }],
});
const doc = (...blocks: object[]) => ({ type: 'doc', content: blocks });
const texts = (editor: Editor): string[] => {
  const out: string[] = [];
  editor.state.doc.forEach((node) => out.push(node.textContent));
  return out;
};

type Peer = { editor: Editor; destroy(): void };

/** Like the collab test peer, with the move-block extension (the note preset adds it in the UI). */
let counter = 0;
function createPeer(network: MemoryNetwork, seed?: (doc: Y.Doc) => void): Peer {
  counter += 1;
  const user = { id: `user-${String(counter)}`, name: `Person ${String(counter)}` };
  const ydoc = new Y.Doc();
  seed?.(ydoc);
  const awareness = new Awareness(ydoc);
  const connection = network.connect({ docRef: 'N-1', doc: ydoc, awareness });
  const collab = collaborationExtensions({ doc: ydoc, awareness, connection, user });
  const element = document.createElement('div');
  document.body.append(element);
  const editor = new Editor({
    element,
    editable: false,
    extensions: [...wraptExtensions('note', { tables: tablesExtensions(), collab }), moveBlock],
  });
  const stop = syncEditable(editor, connection, collab.guard);
  return {
    editor,
    destroy() {
      stop();
      editor.destroy();
      connection.destroy();
      collab.guard.destroy();
      awareness.destroy();
      element.remove();
    },
  };
}

const peers: Peer[] = [];
const editors: Editor[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
  for (const editor of editors.splice(0)) editor.destroy();
});

async function settle(net: MemoryNetwork): Promise<void> {
  for (let round = 0; round < 3; round += 1) {
    net.flush();
    await tick();
  }
  net.flush();
}

async function pair(...blocks: object[]) {
  const net = createMemoryNetwork({ delivery: 'manual' });
  const a = createPeer(net, (d) => jsonToYDoc(doc(...blocks), d));
  const b = createPeer(net);
  peers.push(a, b);
  await settle(net);
  return { net, a, b };
}

function plain(content: object): Editor {
  const editor = new Editor({
    element: document.createElement('div'),
    extensions: [...wraptExtensions('note', { tables: [] }), moveBlock],
    content,
  });
  editors.push(editor);
  return editor;
}

/** Presses the chord on the editor DOM, the way a user does; returns whether it was handled. */
function press(editor: Editor, shortcut: string): boolean {
  const event = new KeyboardEvent('keydown', {
    key: shortcut.endsWith('ArrowUp') ? 'ArrowUp' : 'ArrowDown',
    ctrlKey: true,
    shiftKey: true,
    bubbles: true,
    cancelable: true,
  });
  // jsdom reports an exception thrown by a listener as a window error instead of throwing it.
  const errors: unknown[] = [];
  const onError = (e: ErrorEvent): void => {
    errors.push(e.error);
    e.preventDefault();
  };
  window.addEventListener('error', onError);
  try {
    editor.view.dom.dispatchEvent(event);
  } finally {
    window.removeEventListener('error', onError);
  }
  if (errors.length > 0) throw errors[0];
  return event.defaultPrevented;
}

describe('moving a block while a peer edits it', () => {
  it('Mod-Shift-ArrowDown keeps the concurrent insert in the moved block', async () => {
    const { net, a, b } = await pair(para('Alpha', 'blockaaa01'), para('Bravo', 'blockbbb01'));
    a.editor.commands.setTextSelection(positionOf(a.editor, 'Alpha') + 2);
    b.editor
      .chain()
      .insertContentAt(positionOf(b.editor, 'Alpha') + 5, '!!')
      .run();
    press(a.editor, DOWN);
    expect(texts(a.editor)).toEqual(['Bravo', 'Alpha']);
    await settle(net);
    expect(texts(a.editor)).toEqual(['Bravo', 'Alpha!!']);
    expect(texts(b.editor)).toEqual(['Bravo', 'Alpha!!']);
    expect(b.editor.getJSON()).toEqual(a.editor.getJSON());
  });

  it('Mod-Shift-ArrowUp keeps the concurrent insert in the moved block', async () => {
    const { net, a, b } = await pair(para('Alpha', 'blockaaa01'), para('Bravo', 'blockbbb01'));
    a.editor.commands.setTextSelection(positionOf(a.editor, 'Bravo') + 2);
    b.editor
      .chain()
      .insertContentAt(positionOf(b.editor, 'Bravo') + 5, '!!')
      .run();
    press(a.editor, UP);
    expect(texts(a.editor)).toEqual(['Bravo', 'Alpha']);
    await settle(net);
    expect(texts(a.editor)).toEqual(['Bravo!!', 'Alpha']);
    expect(texts(b.editor)).toEqual(['Bravo!!', 'Alpha']);
    expect(b.editor.getJSON()).toEqual(a.editor.getJSON());
  });

  it('keeps the caret in the moved block and undo restores the order for everyone', async () => {
    const { net, a, b } = await pair(para('Alpha', 'blockaaa01'), para('Bravo', 'blockbbb01'));
    endStep(a.editor);
    a.editor.commands.setTextSelection(positionOf(a.editor, 'Alpha') + 2);
    press(a.editor, DOWN);
    expect(texts(a.editor)).toEqual(['Bravo', 'Alpha']);
    const { $from } = a.editor.state.selection;
    expect($from.parent.textContent).toBe('Alpha');
    expect($from.parentOffset).toBe(2);
    await settle(net);
    expect(texts(b.editor)).toEqual(['Bravo', 'Alpha']);
    pressUndoKey(a.editor, 'undo');
    await settle(net);
    expect(texts(a.editor)).toEqual(['Alpha', 'Bravo']);
    expect(texts(b.editor)).toEqual(['Alpha', 'Bravo']);
  });
});

describe('moving a selection that spans blocks', () => {
  const three = () =>
    doc(para('Alpha', 'blockaaa01'), para('Bravo', 'blockbbb01'), para('Charlie', 'blockccc01'));

  it('moves every touched block down together and keeps the selected text', () => {
    const editor = plain(three());
    const from = positionOf(editor, 'Alpha') + 2;
    const to = positionOf(editor, 'Bravo') + 3;
    editor.view.dispatch(
      editor.state.tr.setSelection(TextSelection.create(editor.state.doc, from, to)),
    );
    const before = editor.state.doc.textBetween(from, to, '|');
    expect(() => press(editor, DOWN)).not.toThrow();
    expect(texts(editor)).toEqual(['Charlie', 'Alpha', 'Bravo']);
    const sel = editor.state.selection;
    expect(editor.state.doc.textBetween(sel.from, sel.to, '|')).toBe(before);
  });

  it('moves them up together', () => {
    const editor = plain(three());
    const from = positionOf(editor, 'Bravo') + 1;
    const to = positionOf(editor, 'Charlie') + 4;
    editor.view.dispatch(
      editor.state.tr.setSelection(TextSelection.create(editor.state.doc, from, to)),
    );
    const before = editor.state.doc.textBetween(from, to, '|');
    expect(() => press(editor, UP)).not.toThrow();
    expect(texts(editor)).toEqual(['Bravo', 'Charlie', 'Alpha']);
    const sel = editor.state.selection;
    expect(editor.state.doc.textBetween(sel.from, sel.to, '|')).toBe(before);
  });

  it('does nothing at the edge, without throwing', () => {
    const editor = plain(three());
    const to = positionOf(editor, 'Charlie') + 2;
    editor.view.dispatch(
      editor.state.tr.setSelection(
        TextSelection.create(editor.state.doc, positionOf(editor, 'Bravo') + 1, to),
      ),
    );
    expect(() => press(editor, DOWN)).not.toThrow();
    expect(texts(editor)).toEqual(['Alpha', 'Bravo', 'Charlie']);
  });

  it('moves a backwards selection (head before anchor)', () => {
    const editor = plain(three());
    const anchor = positionOf(editor, 'Bravo') + 3;
    const head = positionOf(editor, 'Alpha') + 2;
    editor.view.dispatch(
      editor.state.tr.setSelection(TextSelection.create(editor.state.doc, anchor, head)),
    );
    expect(() => press(editor, DOWN)).not.toThrow();
    expect(texts(editor)).toEqual(['Charlie', 'Alpha', 'Bravo']);
    const sel = editor.state.selection;
    expect(editor.state.doc.textBetween(sel.from, sel.to, '|')).toBe('pha|Bra');
    expect(sel.head).toBeLessThan(sel.anchor);
  });
});

describe('moving one block in a single editor', () => {
  it('moves a paragraph down and up with the caret at the same text offset', () => {
    const editor = plain(doc(para('Alpha', 'blockaaa01'), para('Bravo', 'blockbbb01')));
    editor.commands.setTextSelection(positionOf(editor, 'Alpha') + 3);
    press(editor, DOWN);
    expect(texts(editor)).toEqual(['Bravo', 'Alpha']);
    expect(editor.state.selection.$from.parent.textContent).toBe('Alpha');
    expect(editor.state.selection.$from.parentOffset).toBe(3);
    press(editor, UP);
    expect(texts(editor)).toEqual(['Alpha', 'Bravo']);
    expect(editor.state.selection.$from.parentOffset).toBe(3);
  });

  it('moves a list item within its list', () => {
    const item = (text: string) => ({
      type: 'listItem',
      content: [{ type: 'paragraph', content: [{ type: 'text', text }] }],
    });
    const editor = plain(
      doc({ type: 'bulletList', content: [item('One'), item('Two')] }, para('After', 'blockaft01')),
    );
    editor.commands.setTextSelection(positionOf(editor, 'One') + 1);
    press(editor, DOWN);
    const list = editor.state.doc.child(0);
    expect([list.child(0).textContent, list.child(1).textContent]).toEqual(['Two', 'One']);
    expect(editor.state.selection.$from.parent.textContent).toBe('One');
    expect(editor.state.selection.$from.parentOffset).toBe(1);
    expect(editor.state.doc.child(1).textContent).toBe('After');
  });

  it('moves a node selection of a top-level block', () => {
    const editor = plain(
      doc(para('Alpha', 'blockaaa01'), { type: 'horizontalRule' }, para('Bravo', 'blockbbb01')),
    );
    editor.view.dispatch(
      editor.state.tr.setSelection(NodeSelection.create(editor.state.doc, para0Size(editor))),
    );
    press(editor, DOWN);
    expect(editor.state.doc.child(2).type.name).toBe('horizontalRule');
    expect(editor.state.selection).toBeInstanceOf(NodeSelection);
    expect(editor.state.selection.from).toBe(
      editor.state.doc.child(0).nodeSize + editor.state.doc.child(1).nodeSize,
    );
  });

  it('moves a selection spanning two list items together', () => {
    const item = (text: string) => ({
      type: 'listItem',
      content: [{ type: 'paragraph', content: [{ type: 'text', text }] }],
    });
    const editor = plain(
      doc({ type: 'bulletList', content: [item('One'), item('Two'), item('Three')] }),
    );
    const from = positionOf(editor, 'One') + 1;
    const to = positionOf(editor, 'Two') + 2;
    editor.view.dispatch(
      editor.state.tr.setSelection(TextSelection.create(editor.state.doc, from, to)),
    );
    const before = editor.state.doc.textBetween(from, to, '|');
    press(editor, DOWN);
    const list = editor.state.doc.child(0);
    expect(list.content.content.map((n) => n.textContent)).toEqual(['Three', 'One', 'Two']);
    const sel = editor.state.selection;
    expect(editor.state.doc.textBetween(sel.from, sel.to, '|')).toBe(before);
  });

  it('refuses when the editor is read-only', () => {
    const editor = plain(doc(para('Alpha', 'blockaaa01'), para('Bravo', 'blockbbb01')));
    editor.setEditable(false);
    editor.commands.setTextSelection(positionOf(editor, 'Alpha') + 1);
    press(editor, DOWN);
    expect(texts(editor)).toEqual(['Alpha', 'Bravo']);
  });
});

function para0Size(editor: Editor): number {
  return editor.state.doc.child(0).nodeSize;
}
