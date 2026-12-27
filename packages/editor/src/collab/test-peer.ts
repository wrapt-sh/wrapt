import { Editor, type Extensions } from '@tiptap/core';
import { yUndoPluginKey } from '@tiptap/y-tiptap';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { wraptExtensions } from '../schema/index.ts';
import { tablesExtensions } from '../schema/tables.ts';
import type { MemoryNetwork } from '../testing/index.ts';
import { collaborationExtensions, syncEditable, type CollaborationExtensions } from './index.ts';
import type { CollabConnection, CollabUser } from './types.ts';

/** Test helpers shared by the jsdom collaboration tests; not part of the package API. */

export type Peer = {
  doc: Y.Doc;
  awareness: Awareness;
  connection: CollabConnection;
  editor: Editor;
  collab: CollaborationExtensions;
  user: CollabUser;
  destroy(): void;
};

let counter = 0;

export type PeerOptions = {
  docRef?: string;
  user?: Partial<CollabUser>;
  /** Runs on the Y.Doc before the editor exists (content "present at load"). */
  seed?: (doc: Y.Doc) => void;
  /** False: the editor is left editable and not wired to the connection (tests the guard alone). */
  followSync?: boolean;
  /** Extra editor extensions, added after the collaborative set. */
  extra?: Extensions;
};

export function createPeer(network: MemoryNetwork, options: PeerOptions = {}): Peer {
  counter += 1;
  const user: CollabUser = {
    id: `user-${String(counter)}`,
    name: `Person ${String(counter)}`,
    ...options.user,
  };
  const doc = new Y.Doc();
  options.seed?.(doc);
  const awareness = new Awareness(doc);
  const connection = network.connect({ docRef: options.docRef ?? 'N-1', doc, awareness });
  const collab = collaborationExtensions({ doc, awareness, connection, user });
  const element = document.createElement('div');
  document.body.append(element);
  const editor = new Editor({
    element,
    editable: options.followSync === false,
    extensions: [
      ...wraptExtensions('note', { tables: tablesExtensions(), collab }),
      ...(options.extra ?? []),
    ],
  });
  const stop =
    options.followSync === false ? () => undefined : syncEditable(editor, connection, collab.guard);
  return {
    doc,
    awareness,
    connection,
    editor,
    collab,
    user,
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

/** Lets timers scheduled with `setTimeout(0)` run (TipTap emits `create` that way). */
export const tick = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

export const stateOf = (doc: Y.Doc): Uint8Array => Y.encodeStateAsUpdate(doc);

export function undoManagerOf(editor: Editor): Y.UndoManager {
  const state = yUndoPluginKey.getState(editor.state);
  if (state === undefined) throw new Error('no undo plugin state');
  return state.undoManager;
}

/** Ends the current undo step, so the next edit becomes its own step. */
export const endStep = (editor: Editor): void => {
  undoManagerOf(editor).stopCapturing();
};

/** Presses Mod-z (or Shift-Mod-z / Mod-y) on the editor DOM; returns whether the key was handled. */
export function pressUndoKey(editor: Editor, key: 'undo' | 'redo' | 'redo-y'): boolean {
  // `keyCode` is deprecated, but ProseMirror's keymap still reads it from synthetic events.
  /* eslint-disable @typescript-eslint/no-deprecated */
  const init: KeyboardEventInit =
    key === 'undo'
      ? { key: 'z', code: 'KeyZ', keyCode: 90, ctrlKey: true }
      : key === 'redo'
        ? { key: 'Z', code: 'KeyZ', keyCode: 90, ctrlKey: true, shiftKey: true }
        : { key: 'y', code: 'KeyY', keyCode: 89, ctrlKey: true };
  /* eslint-enable @typescript-eslint/no-deprecated */
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  editor.view.dom.dispatchEvent(event);
  return event.defaultPrevented;
}

/** Appends `text` at the end of the document through a normal editor transaction. */
export function typeAtEnd(editor: Editor, text: string): void {
  const { state, view } = editor;
  view.dispatch(state.tr.insertText(text, state.doc.content.size - 1));
}

/** The document position at which `needle` starts in the editor's text, or -1. */
export function positionOf(editor: Editor, needle: string): number {
  let found = -1;
  editor.state.doc.descendants((node, pos) => {
    if (found !== -1 || !node.isText) return;
    const at = (node.text ?? '').indexOf(needle);
    if (at !== -1) found = pos + at;
  });
  return found;
}

/** `{ type, id }` for every block that carries an id attribute, in document order. */
export function blockIds(editor: Editor): { type: string; id: unknown }[] {
  const ids: { type: string; id: unknown }[] = [];
  editor.state.doc.descendants((node) => {
    if ('id' in node.attrs) ids.push({ type: node.type.name, id: node.attrs['id'] });
  });
  return ids;
}
