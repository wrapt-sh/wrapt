import { Extension } from '@tiptap/core';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import { Decoration, DecorationSet, type EditorView } from '@tiptap/pm/view';
import { isUuid } from '../schema/index.ts';
import type { EditorHostServices } from '../types.ts';

/**
 * Uploads (WK2b D4, `note` preset, when `services.uploadFile` is set): the toolbar button, pasted
 * files and dropped files. The standard ProseMirror upload pattern: a plugin keeps a
 * `DecorationSet` of pending uploads (a widget with "Uploading name…"), maps it through every
 * transaction (remote Yjs transactions included), and on success inserts the block at the mapped
 * position. A widget whose place was deleted is gone, and its result is dropped.
 */

/** Raster types that become `harnessImage`; anything else (SVG included) is a `harnessFile`. */
export const IMAGE_TYPES: ReadonlySet<string> = new Set([
  'image/png',
  'image/jpeg',
  'image/gif',
  'image/webp',
  'image/avif',
]);

const FILE_URL = /^harness-file:([0-9a-fA-F-]{36})$/;

export type PendingUpload = { id: number; name: string };
export type UploadError = { id: number; message: string };
export type UploadsState = {
  pending: readonly PendingUpload[];
  errors: readonly UploadError[];
};

export type UploadsStore = {
  subscribe: (listener: () => void) => () => void;
  getState: () => UploadsState;
  /** Starts uploading `files`; `pos` defaults to the end of the selection. */
  start: (files: readonly File[], pos?: number) => void;
  dismiss: (id: number) => void;
};

type Meta = { add: { id: number; pos: number; name: string } } | { remove: number };

const uploadsKey = new PluginKey<DecorationSet>('wraptUploads');

const withId =
  (id: number) =>
  (spec: { id?: number }): boolean =>
    spec.id === id;

const widget = (name: string): HTMLElement => {
  const el = document.createElement('span');
  el.className = 'wrapt-upload';
  el.contentEditable = 'false';
  // The words are announced by the status region; the widget is only for the eyes.
  el.setAttribute('aria-hidden', 'true');
  el.textContent = `Uploading ${name}…`;
  return el;
};

const hasFiles = (transfer: DataTransfer | null | undefined): transfer is DataTransfer =>
  transfer != null && transfer.files.length > 0;

export function createUploads(options: { services: () => EditorHostServices }): {
  store: UploadsStore;
  extension: Extension;
} {
  let state: UploadsState = { pending: [], errors: [] };
  let view: EditorView | undefined;
  let counter = 0;
  const listeners = new Set<() => void>();
  const set = (next: UploadsState): void => {
    state = next;
    for (const listener of [...listeners]) listener();
  };

  const fail = (id: number, name: string, message: string): void => {
    set({
      pending: state.pending.filter((p) => p.id !== id),
      errors: [...state.errors, { id, message: `Could not upload ${name}: ${message}` }],
    });
  };

  const finish = (id: number, file: File, url: string): void => {
    const current = view;
    if (current === undefined || current.isDestroyed) return;
    if (!current.editable) {
      // Editing access was lost while the file travelled (the read-only provider would ignore the
      // insertion, leaving a block that is gone after a reload): drop the placeholder and say so.
      current.dispatch(current.state.tr.setMeta(uploadsKey, { remove: id } satisfies Meta));
      fail(id, file.name, 'you can no longer edit this page.');
      return;
    }
    const found = uploadsKey.getState(current.state)?.find(undefined, undefined, withId(id));
    const pos = found?.[0]?.from;
    const match = FILE_URL.exec(url);
    const fileId = match?.[1]?.toLowerCase();
    if (fileId === undefined || !isUuid(fileId)) {
      current.dispatch(current.state.tr.setMeta(uploadsKey, { remove: id } satisfies Meta));
      fail(id, file.name, 'the server returned an unexpected file address.');
      return;
    }
    const { schema } = current.state;
    const image = IMAGE_TYPES.has(file.type.toLowerCase());
    const type = schema.nodes[image ? 'harnessImage' : 'harnessFile'];
    const tr = current.state.tr.setMeta(uploadsKey, { remove: id } satisfies Meta);
    // The place was deleted while the file travelled: nothing to insert.
    if (type !== undefined && pos !== undefined) {
      const node = image
        ? type.create({ file_id: fileId })
        : type.create({ file_id: fileId, name: file.name, size: file.size });
      tr.replaceRangeWith(pos, pos, node);
    }
    current.dispatch(tr);
    set({ ...state, pending: state.pending.filter((p) => p.id !== id) });
  };

  const store: UploadsStore = {
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    getState: () => state,
    start(files, at) {
      const current = view;
      const services = options.services();
      if (
        current === undefined ||
        current.isDestroyed ||
        !current.editable ||
        services.uploadFile === undefined
      ) {
        return;
      }
      const pos = Math.min(at ?? current.state.selection.to, current.state.doc.content.size);
      for (const file of files) {
        const id = ++counter;
        current.dispatch(
          current.state.tr
            .setMeta(uploadsKey, { add: { id, pos, name: file.name } } satisfies Meta)
            .setMeta('addToHistory', false),
        );
        set({ ...state, pending: [...state.pending, { id, name: file.name }] });
        services.uploadFile(file).then(
          (result) => {
            finish(id, file, result.url);
          },
          (error: unknown) => {
            if (view !== undefined && !view.isDestroyed) {
              view.dispatch(view.state.tr.setMeta(uploadsKey, { remove: id } satisfies Meta));
            }
            fail(id, file.name, error instanceof Error ? error.message : String(error));
          },
        );
      }
    },
    dismiss(id) {
      set({ ...state, errors: state.errors.filter((e) => e.id !== id) });
    },
  };

  const enabled = (): boolean => options.services().uploadFile !== undefined;

  const plugin = new Plugin<DecorationSet>({
    key: uploadsKey,
    state: {
      init: () => DecorationSet.empty,
      apply(tr, set) {
        // Every transaction, remote ones too, moves the pending widgets with the text.
        let next = set.map(tr.mapping, tr.doc);
        const meta = tr.getMeta(uploadsKey) as Meta | undefined;
        if (meta !== undefined && 'add' in meta) {
          const { id, pos, name } = meta.add;
          next = next.add(tr.doc, [Decoration.widget(pos, () => widget(name), { id, side: -1 })]);
        } else if (meta !== undefined) {
          next = next.remove(next.find(undefined, undefined, withId(meta.remove)));
        }
        return next;
      },
    },
    view(editorView) {
      view = editorView;
      return {
        destroy() {
          // Also called when another plugin is registered later (the note gutter and toolbar do
          // that): the next plugin view sets `view` again, and the subscribers stay.
          if (view === editorView) view = undefined;
        },
      };
    },
    props: {
      decorations: (editorState) => uploadsKey.getState(editorState) ?? null,
      handleDOMEvents: {
        paste(editorView, event) {
          const data = event.clipboardData;
          if (!enabled() || !editorView.editable || !hasFiles(data)) return false;
          // Text wins: cells copied from a spreadsheet carry a picture of themselves too.
          if (data.types.includes('text/plain') && data.getData('text/plain') !== '') return false;
          event.preventDefault();
          store.start(Array.from(data.files));
          return true;
        },
        dragover(editorView, event) {
          const transfer = event.dataTransfer;
          if (editorView.editable || transfer == null || !transfer.types.includes('Files')) {
            return false;
          }
          // A read-only page accepts nothing, and the browser must not open the file instead.
          transfer.dropEffect = 'none';
          event.preventDefault();
          return true;
        },
        drop(editorView, event) {
          const drag = event;
          if (!hasFiles(drag.dataTransfer)) return false;
          if (!editorView.editable) {
            event.preventDefault();
            return true;
          }
          if (!enabled()) return false;
          event.preventDefault();
          let pos: number | undefined;
          try {
            pos = editorView.posAtCoords({ left: drag.clientX, top: drag.clientY })?.pos;
          } catch {
            pos = undefined;
          }
          store.start(Array.from(drag.dataTransfer.files), pos);
          return true;
        },
      },
    },
  });

  const extension = Extension.create({
    name: 'wraptUploads',
    addProseMirrorPlugins() {
      return [plugin];
    },
  });
  return { store, extension };
}
