import type { Editor, JSONContent } from '@tiptap/core';
import { vi } from 'vitest';
import type { EditorHostServices } from '../types.ts';

/** Helpers shared by the jsdom tests of the component; not part of the package API. */

export function makeServices(overrides: Partial<EditorHostServices> = {}): EditorHostServices {
  return {
    searchRefs: () => Promise.resolve([]),
    searchPeople: () => Promise.resolve([]),
    renderChip: (ref) => <span data-testid="chip">{ref}</span>,
    openRef: vi.fn(),
    ...overrides,
  };
}

/** The TipTap editor behind a rendered `.ProseMirror` element (TipTap stores it on the DOM node). */
export function editorIn(root: ParentNode = document): Editor {
  const dom = root.querySelector<HTMLElement & { editor?: Editor }>('.ProseMirror');
  if (dom?.editor === undefined) throw new Error('no editor mounted');
  return dom.editor;
}

/** Types text the way a keyboard does: input rules first (`handleTextInput`), then a plain insert. */
export function typeText(editor: Editor, text: string): void {
  for (const char of text) {
    const { view } = editor;
    const { from, to } = view.state.selection;
    const handled = view.someProp('handleTextInput', (f) =>
      f(view, from, to, char, () => view.state.tr.insertText(char, from, to)),
    );
    if (!handled) view.dispatch(view.state.tr.insertText(char, from, to));
  }
}

export type Key = {
  key: string;
  keyCode: number;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
};

export const KEYS = {
  bold: { key: 'b', keyCode: 66, ctrlKey: true },
  italic: { key: 'i', keyCode: 73, ctrlKey: true },
  submit: { key: 'Enter', keyCode: 13, ctrlKey: true },
  enter: { key: 'Enter', keyCode: 13 },
} satisfies Record<string, Key>;

/** Presses a key on the editor DOM; returns true when the editor handled it (default prevented). */
export function press(editor: Editor, key: Key): boolean {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...key });
  editor.view.dom.dispatchEvent(event);
  return event.defaultPrevented;
}

/** The names of the toolbar buttons. */
export function toolbarNames(root: ParentNode = document): string[] {
  const group = root.querySelector('[role="group"][aria-label="Formatting"]');
  return Array.from(group?.querySelectorAll('button') ?? []).map(
    (b) => b.getAttribute('aria-label') ?? '',
  );
}

/** The top-level blocks of the document, as JSON. */
export const blocksOf = (editor: Editor): JSONContent[] => editor.getJSON().content;
