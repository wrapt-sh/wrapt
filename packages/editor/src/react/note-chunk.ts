import { Extension, type Extensions } from '@tiptap/core';
import { NodeSelection, Plugin } from '@tiptap/pm/state';
import { Decoration, DecorationSet } from '@tiptap/pm/view';
import type { EditorHostServices, NoteActions } from '../types.ts';
import type { RefPickerStore } from './ref-picker.ts';
import { moveBlock } from './note-ui/move-block.ts';
import { NoteUI } from './note-ui/NoteUI.tsx';
import { createSlashMenu, type SlashStore } from './note-ui/slash-menu.ts';
export { createNoteHandle, isEmptyDoc } from './note-ui/handle.ts';
import { orderedStart } from './note-ui/ordered-start.ts';
import { notePlaceholder } from './note-ui/placeholders.ts';
import { kindAllowedIn, type SlashKind } from './note-ui/slash-items.ts';
import type { WraptPreset } from '../schema/presets.ts';
import { createUploads, type UploadsStore } from './uploads.ts';
import { UploadStatus } from './UploadStatus.tsx';

/**
 * The `note` preset's extras: uploads (the suggestion list lives in the base chunk since `@` serves every preset). This module is a lazy chunk of its own
 * (`import()` from the implementation), so `comment`, `draft` and `description` never load it
 * (WK2b B4; `scripts/check-size.ts` counts it in the `note` group only).
 */

/**
 * Marks the top-level block that holds the selection with a class; the stylesheet tints it while
 * the editor has focus (the mockup's `.blocks [contenteditable]:focus`). A decoration only: the
 * document and the schema do not change.
 */
const currentBlock = Extension.create({
  name: 'wraptCurrentBlock',
  addProseMirrorPlugins() {
    return [
      new Plugin({
        props: {
          decorations(state) {
            const { selection } = state;
            let range: [number, number] | undefined;
            if (selection.$from.depth >= 1) {
              range = [selection.$from.before(1), selection.$from.after(1)];
            } else if (selection instanceof NodeSelection) {
              range = [selection.from, selection.to];
            }
            if (range === undefined) return null;
            return DecorationSet.create(state.doc, [
              Decoration.node(range[0], range[1], { class: 'wrapt-current-block' }),
            ]);
          },
        },
      }),
    ];
  },
});

export type NoteFeatures = {
  extensions: Extensions;
  uploads: UploadsStore;
  slash: SlashStore;
  UploadStatus: typeof UploadStatus;
  NoteUI: typeof NoteUI;
};

export function createNoteFeatures(options: {
  services: () => EditorHostServices;
  placeholder: () => string;
  actions: () => NoteActions | undefined;
  picker: () => RefPickerStore | undefined;
  /**
   * Floating chrome on a preset other than `note`: only the slash menu, limited to what the preset
   * lets a person create. No uploads, block moving or note placeholders (ADR-0027 amendment).
   */
  floating?: WraptPreset;
}): NoteFeatures {
  const floating = options.floating;
  const uploads = createUploads({ services: options.services });
  const slash = createSlashMenu({
    actions: options.actions,
    canUpload: () => floating === undefined && options.services().uploadFile !== undefined,
    picker: options.picker,
    ...(floating === undefined
      ? {}
      : { allowed: (kind: SlashKind) => kindAllowedIn(floating, kind) }),
  });
  return {
    extensions:
      floating !== undefined
        ? [slash.extension]
        : [
            slash.extension,
            moveBlock,
            uploads.extension,
            currentBlock,
            notePlaceholder(options.placeholder),
            orderedStart,
          ],
    uploads: uploads.store,
    slash: slash.store,
    UploadStatus,
    NoteUI,
  };
}
