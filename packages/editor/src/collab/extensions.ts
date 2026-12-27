import { Extension, type Editor, type Extensions } from '@tiptap/core';
import { Collaboration, isChangeOrigin } from '@tiptap/extension-collaboration';
import { CollaborationCaret } from '@tiptap/extension-collaboration-caret';
import { UniqueID } from '@tiptap/extension-unique-id';
import type { Node as ProseMirrorNode } from '@tiptap/pm/model';
import { Plugin, PluginKey, type EditorState } from '@tiptap/pm/state';
import { ySyncPluginKey } from '@tiptap/y-tiptap';
import type { Awareness } from 'y-protocols/awareness';
import type * as Y from 'yjs';
import { BLOCK_ID_TYPES, generateID, getWraptSchema } from '../schema/index.ts';
import { createCaretProvider, type CaretProvider } from './caret-provider.ts';
import { createContentGuard, type ContentGuard } from './guard.ts';
import { isValidUserColor, renderCaret, renderSelection } from './slots.ts';
import type { CollabConnection, CollabUser } from './types.ts';
import { XML_FIELD } from './ydoc.ts';

export type CollaborationOptions = {
  doc: Y.Doc;
  awareness: Awareness;
  connection: CollabConnection;
  /** The session user. Awareness carries exactly `{ id, name }`, plus `color` when it is `#rrggbb`. */
  user: CollabUser;
  /**
   * A guard created earlier, before anything else could observe the fragment. Without it,
   * `collaborationExtensions` creates one, which is just as early when the extensions are built
   * before the editor, and destroys it with the editor.
   */
  guard?: ContentGuard;
};

/** The extension array plus the objects the host needs to wire the editor around it. */
export type CollaborationExtensions = Extensions & {
  readonly guard: ContentGuard;
  readonly caretProvider: CaretProvider;
};

/**
 * The collaboration part of the `note` extension set, to pass as `collab` to `wraptExtensions`:
 *
 * 1. the content guard (its plugin comes first; its extension also ends the caret provider with the
 *    editor);
 * 2. `Collaboration` on field `default`, with `undo` and `redo` that do nothing once the content is
 *    incompatible (the guard has emptied the `UndoManager`; this keeps the commands and shortcuts
 *    from touching it at all);
 * 3. `CollaborationCaret` with the caret provider adapter (UniqueID discovers it there) and our own
 *    theme-aware caret and selection rendering;
 * 4. `UniqueID` for block ids, local transactions only, plus a small plugin that gives blocks that
 *    arrive from Yjs without an id one in the same dispatch (see the comment in the source).
 *
 * The array is for one editor; build a new one for the next.
 */
export function collaborationExtensions(options: CollaborationOptions): CollaborationExtensions {
  const { doc, awareness, connection, user } = options;
  const fragment = doc.getXmlFragment(XML_FIELD);
  const ownsGuard = options.guard === undefined;
  const guard = options.guard ?? createContentGuard(fragment, getWraptSchema());
  const caretProvider = createCaretProvider(connection, awareness);

  const GuardExtension = Extension.create({
    name: 'wraptContentGuard',
    // Above Collaboration (1000), CollaborationCaret (999) and UniqueID (10000): its plugin is first.
    priority: 20000,
    addProseMirrorPlugins() {
      return [guard.plugin];
    },
    onDestroy() {
      caretProvider.destroy();
      if (ownsGuard) guard.destroy();
    },
  });

  const GuardedCollaboration = Collaboration.extend({
    addCommands() {
      const parent = this.parent?.();
      return {
        undo: () => (props) => !guard.incompatible && (parent?.undo?.()(props) ?? false),
        redo: () => (props) => !guard.incompatible && (parent?.redo?.()(props) ?? false),
      };
    },
  });

  // Why this exists: TipTap's UniqueID skips blocks that arrive from Yjs, so a block written by
  // someone else without an id keeps `id: null`. Typing into such a block makes UniqueID append an
  // id transaction to the typing transaction, and y-tiptap 3.0.10's position tracking throws
  // ("Position tracking requires synchronized editor text") because the text typed in the first
  // transaction is not in Yjs yet (reproduced by the random convergence test and by
  // `ids.dom.test.ts`). So blocks that arrive without an id get one right after the update that
  // brought them, in a transaction of their own (y-tiptap does not write transactions appended to
  // its own, so this cannot be done in the same dispatch). The id lands before any later event,
  // which is before a person can type. Ids are hints (ADR-0033 Decision 6): two clients may both
  // assign one, and Yjs keeps one of them.
  const idTypes = new Set<string>(BLOCK_ID_TYPES);
  const missingIds = (state: EditorState): { pos: number; node: ProseMirrorNode }[] => {
    const missing: { pos: number; node: ProseMirrorNode }[] = [];
    state.doc.descendants((node, pos) => {
      if (idTypes.has(node.type.name) && node.attrs['id'] === null) missing.push({ pos, node });
    });
    return missing;
  };
  const RemoteIds = Extension.create({
    name: 'wraptRemoteIds',
    priority: 9000,
    addProseMirrorPlugins() {
      return [
        new Plugin({
          key: new PluginKey('wraptRemoteIds'),
          view: () => {
            let scheduled = false;
            return {
              update: (view, previous) => {
                if (scheduled || view.state.doc === previous.doc) return;
                const sync = ySyncPluginKey.getState(view.state) as
                  { isChangeOrigin?: boolean } | undefined;
                if (sync?.isChangeOrigin !== true) return;
                scheduled = true;
                queueMicrotask(() => {
                  scheduled = false;
                  if (view.isDestroyed || !connection.synced || guard.incompatible) return;
                  const missing = missingIds(view.state);
                  if (missing.length === 0) return;
                  const tr = view.state.tr;
                  for (const { pos, node } of missing) {
                    tr.setNodeMarkup(pos, undefined, { ...node.attrs, id: generateID() });
                  }
                  tr.setMeta('addToHistory', false);
                  view.dispatch(tr);
                });
              },
            };
          },
        }),
      ];
    },
  });

  // CollaborationCaret's default `user` is { name: null, color: null }, and `configure` merges into
  // it, so a user without a colour would publish `color: null`. Start from an empty user.
  const CaretWithoutDefaultUser = CollaborationCaret.extend({
    addOptions() {
      return { ...this.parent?.(), user: {} };
    },
  });

  const awarenessUser: Record<string, string> = { id: user.id, name: user.name };
  if (isValidUserColor(user.color)) awarenessUser['color'] = user.color;

  const extensions: Extensions = [
    GuardExtension,
    GuardedCollaboration.configure({ document: doc, field: XML_FIELD }),
    CaretWithoutDefaultUser.configure({
      provider: caretProvider,
      user: awarenessUser,
      render: renderCaret,
      selectionRender: renderSelection,
    }),
    UniqueID.configure({
      types: [...BLOCK_ID_TYPES],
      generateID,
      filterTransaction: (transaction) => !isChangeOrigin(transaction),
    }),
    RemoteIds,
  ];
  return Object.assign(extensions, { guard, caretProvider });
}

/**
 * Keeps the editor read-only until the connection is synced (a person must not type into a
 * document that is still empty only because the server has not answered), and for good once the
 * guard finds incompatible content. Create the editor with `editable: false`, then call this.
 * Returns the function that stops following.
 */
export function syncEditable(
  editor: Pick<Editor, 'setEditable'>,
  connection: CollabConnection,
  guard?: ContentGuard,
): () => void {
  const apply = (): void => {
    editor.setEditable(connection.synced && guard?.incompatible !== true, false);
  };
  apply();
  const stopConnection = connection.subscribe(apply);
  const stopGuard = guard?.subscribe(apply);
  return () => {
    stopConnection();
    stopGuard?.();
  };
}
