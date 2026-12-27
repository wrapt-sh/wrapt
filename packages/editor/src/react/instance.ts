import { Editor, type Extensions } from '@tiptap/core';
import type { CollabUser } from '../collab/types.ts';
import { parseMarkdown, serializeMarkdown } from '../markdown/index.ts';
import { PRESETS, type WraptPreset } from '../schema/index.ts';
import type { NoteEditorHandle, RichTextEditorProps } from '../types.ts';
import { editorExtensions } from './extensions.ts';
import { finalizePendingMention, mentionInputKey } from './input-rules.ts';
import { createPasteHandlers } from './paste.ts';
import { createRefPicker, type RefPickerStore } from './ref-picker.ts';

/** The lazily loaded chunks an editor needs before it can be created (D7). */
export type Chunks = {
  tables?: Extensions;
  /** Uploads (`note` only). */
  note?: typeof import('./note-chunk.ts');
  collab?: {
    module: typeof import('../collab/index.ts');
    Y: typeof import('yjs');
    Awareness: typeof import('y-protocols/awareness').Awareness;
  };
};

export type InstanceOptions = {
  preset: WraptPreset;
  chunks: Chunks;
  /** The latest props, read at call time (callbacks and values change without a new editor). */
  props: () => RichTextEditorProps;
  /** The initial Markdown (non-collaborative). */
  initialValue: string;
  /** Content the editor cannot represent without loss. */
  onContentError: (error: Error) => void;
  /** `aria-label` for the textbox. */
  label: () => string;
  /** Floating chrome on a non-`note` preset: the note chunk holds the slash menu only. */
  floating?: boolean;
};

export type Instance = {
  editor: Editor;
  /** The `[[` and `@` suggestion list; the component renders it. */
  picker: RefPickerStore | undefined;
  /** The uploads the `note` preset adds; the component renders their UI. */
  note: import('./note-chunk.ts').NoteFeatures | undefined;
  /** `note` only: the host handle, and the mount-time `onReady` and `onEmptyChange` calls. */
  handle: NoteEditorHandle | undefined;
  announce: () => void;
  /** Re-applies `editable` from `readOnly`, the content check and the collab state. */
  applyEditable: () => void;
  /** Replaces the content from a new `value` prop unless the editor already shows it. */
  setValue: (value: string) => void;
  /** Emits the pending `onChange` now. */
  flush: () => void;
  destroy: () => void;
};

const CHANGE_DELAY_MS = 150;

export function createInstance(options: InstanceOptions): Instance {
  const { preset, chunks, props, initialValue } = options;
  const floating = options.floating === true && preset !== 'note';
  const collabChunk = chunks.collab;
  const collabProps = props().collab;
  let failed = false;
  let pendingError: Error | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  /** The last Markdown emitted to or received from the host. */
  let last: string | undefined;

  // Collaboration: the document, awareness, connection and extensions exist before the editor.
  let session:
    | {
        doc: InstanceType<typeof import('yjs').Doc>;
        awareness: InstanceType<typeof import('y-protocols/awareness').Awareness>;
        connection: import('../collab/types.ts').CollabConnection;
        ext: ReturnType<typeof import('../collab/index.ts').collaborationExtensions>;
      }
    | undefined;
  if (collabChunk !== undefined && collabProps !== undefined) {
    const doc = new collabChunk.Y.Doc();
    const awareness = new collabChunk.Awareness(doc);
    const connection = collabProps.connect({ docRef: collabProps.docRef, doc, awareness });
    const user: CollabUser = collabProps.user;
    const ext = collabChunk.module.collaborationExtensions({ doc, awareness, connection, user });
    session = { doc, awareness, connection, ext };
  }

  const markdown = (): string => serializeMarkdown(editor.getJSON());

  const emit = (): void => {
    timer = undefined;
    if (session !== undefined || failed || editor.isDestroyed) return;
    const md = markdown();
    if (md === last) return;
    last = md;
    props().onChange?.(md);
  };
  const flush = (): void => {
    if (timer === undefined) return;
    clearTimeout(timer);
    emit();
  };

  const placeholderText = (): string => {
    if (session !== undefined && !session.connection.synced) return 'Loading…';
    return props().placeholder ?? '';
  };

  const note = chunks.note?.createNoteFeatures({
    services: () => props().services,
    placeholder: placeholderText,
    actions: () => props().noteActions,
    picker: () => picker?.store,
    ...(floating ? { floating: preset } : {}),
  });
  const people = PRESETS[preset].nodes.includes('mention');
  const picker =
    preset === 'note' || people
      ? createRefPicker({
          services: () => props().services,
          refs: preset === 'note' || preset === 'comment',
          people,
        })
      : undefined;
  const paste = createPasteHandlers(preset);
  let built: Editor | undefined;
  const editor: Editor = (built = new Editor({
    extensions: editorExtensions({
      preset,
      ...(chunks.tables === undefined ? {} : { tables: chunks.tables }),
      ...(session === undefined ? {} : { collab: session.ext }),
      note: [...(picker === undefined ? [] : [picker.extension]), ...(note?.extensions ?? [])],
      placeholder: placeholderText,
      ...(note === undefined || floating ? {} : { ownPlaceholder: true }),
      openRef: (ref, mode) => {
        props().services.openRef(ref, mode);
      },
      submit: () => {
        if (props().onSubmit === undefined || !editor.isEditable) return false;
        flush();
        props().onSubmit?.(markdown());
        return true;
      },
      escape: () => {
        const onEscape = props().onEscape;
        if (onEscape === undefined) return false;
        onEscape();
        return true;
      },
    }),
    ...(session === undefined
      ? { content: parseMarkdown(initialValue), enableContentCheck: true }
      : {}),
    editable: false,
    // Plain-text paste stays text (plan 4.6): no Markdown-looking paste is turned into marks.
    enablePasteRules: false,
    editorProps: {
      attributes: (): Record<string, string> => ({
        role: 'textbox',
        'aria-multiline': 'true',
        'aria-label': options.label(),
        // the view reads the attributes while the editor is still being constructed
        'aria-readonly': String(!(built?.isEditable ?? false)),
        class: 'wrapt-prose',
      }),
      transformPastedHTML: paste.transformPastedHTML,
      transformPasted: paste.transformPasted,
    },
    onContentError: ({ error }) => {
      failed = true;
      pendingError = error;
    },
    onUpdate: () => {
      if (session !== undefined || failed) return;
      if (timer !== undefined) clearTimeout(timer);
      timer = setTimeout(emit, CHANGE_DELAY_MS);
    },
    onBlur: () => {
      finalizePendingMention(editor.view);
      flush();
    },
  }));
  last = session === undefined ? markdown() : undefined;

  let focusPending = props().autoFocus === true;
  const applyEditable = (): void => {
    const synced = session === undefined || session.connection.synced;
    const compatible = session === undefined || !session.ext.guard.incompatible;
    const editable = props().readOnly !== true && !failed && synced && compatible;
    editor.setEditable(editable, false);
    // A detached view cannot take focus: the component re-applies once EditorContent mounted it.
    if (editable && focusPending && editor.view.dom.isConnected) {
      focusPending = false;
      editor.commands.focus('end');
    }
  };

  const handle =
    chunks.note === undefined || floating
      ? undefined
      : chunks.note.createNoteHandle({
          editor,
          isSynced: () => session === undefined || session.connection.synced,
        });
  let lastEmpty: boolean | undefined;
  const checkEmpty = (): void => {
    if (handle === undefined || editor.isDestroyed) return;
    const empty = handle.isEmpty();
    if (empty === lastEmpty) return;
    lastEmpty = empty;
    props().onEmptyChange?.(empty);
  };
  let announced = false;
  if (handle !== undefined)
    editor.on('transaction', () => {
      if (announced) checkEmpty();
    });

  let stopSync: (() => void) | undefined;
  let stopGuard: (() => void) | undefined;
  if (session !== undefined) {
    const { module } = collabChunk as NonNullable<Chunks['collab']>;
    // The helper follows the connection and the guard; every change goes through applyEditable,
    // which adds `readOnly` to the decision.
    stopSync = module.syncEditable(
      {
        setEditable: () => {
          applyEditable();
        },
      },
      session.connection,
      session.ext.guard,
    );
    stopGuard = session.ext.guard.subscribe(({ description }) => {
      options.onContentError(new Error(description));
    });
  } else {
    applyEditable();
  }
  if (pendingError !== undefined) options.onContentError(pendingError);

  return {
    editor,
    picker: picker?.store,
    note,
    handle,
    announce() {
      if (handle === undefined || announced) return;
      announced = true;
      props().onReady?.(handle);
      checkEmpty();
    },
    applyEditable,
    setValue(value) {
      if (session !== undefined || failed) return;
      if (value === last) return;
      const incoming = serializeMarkdown(parseMarkdown(value));
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
      last = incoming;
      if (incoming === markdown()) return;
      editor
        .chain()
        .setContent(parseMarkdown(value), { emitUpdate: false })
        .command(({ tr }) => {
          tr.setMeta(mentionInputKey, 'reset');
          return true;
        })
        .run();
    },
    flush,
    destroy() {
      flush();
      if (timer !== undefined) clearTimeout(timer);
      stopSync?.();
      stopGuard?.();
      editor.destroy();
      if (session !== undefined) {
        session.connection.destroy();
        session.ext.guard.destroy();
        session.awareness.destroy();
        session.doc.destroy();
      }
    },
  };
}
