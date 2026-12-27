import type { Editor } from '@tiptap/core';
import { useEffect, useRef } from 'react';
import type { EditorHostServices, NoteActions } from '../../types.ts';
import type { UploadsStore } from '../uploads.ts';
import { BlockGutter } from './BlockGutter.tsx';
import { SelectionToolbar } from './SelectionToolbar.tsx';
import { SlashMenu } from './SlashMenu.tsx';
import type { SlashStore } from './slash-menu.ts';

/**
 * Everything the `note` preset draws besides the text (UI5): the slash menu, the block gutter and
 * the selection toolbar. It lives in the note chunk, so `comment`, `description` and `draft`
 * never load it.
 */
export type NoteUIProps = {
  editor: Editor;
  slash: SlashStore;
  uploads: UploadsStore;
  services: EditorHostServices;
  readOnly: boolean;
  actions: NoteActions | undefined;
  /** Floating chrome on a preset other than `note`: the slash menu and the selection toolbar only. */
  floating?: boolean;
};

export function NoteUI({
  editor,
  slash,
  uploads,
  services,
  readOnly,
  actions,
  floating = false,
}: NoteUIProps) {
  const input = useRef<HTMLInputElement>(null);
  const canUpload = !floating && services.uploadFile !== undefined;

  // The slash menu's Image and File rows open the system file chooser.
  useEffect(() => {
    if (!canUpload) return;
    slash.setFilePicker((kind) => {
      const el = input.current;
      if (el === null) return;
      el.accept = kind === 'image' ? 'image/*' : '';
      el.click();
    });
    return () => {
      slash.setFilePicker(undefined);
    };
  }, [slash, canUpload]);

  return (
    <>
      {canUpload && !readOnly && (
        <input
          ref={input}
          type="file"
          multiple
          hidden
          tabIndex={-1}
          aria-label="Choose files to insert"
          onChange={(event) => {
            const el = event.currentTarget;
            const files = Array.from(el.files ?? []);
            el.value = '';
            if (files.length > 0) uploads.start(files);
          }}
        />
      )}
      {!readOnly && <SlashMenu store={slash} />}
      {!readOnly && !floating && <BlockGutter editor={editor} slash={slash} />}
      {!readOnly && <SelectionToolbar editor={editor} slash={slash} actions={actions} />}
    </>
  );
}
