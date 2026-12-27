import { Extension } from '@tiptap/core';
import type { Node as PMNode } from '@tiptap/pm/model';
import { Plugin, PluginKey, type EditorState } from '@tiptap/pm/state';
import { Decoration, DecorationSet } from '@tiptap/pm/view';

/** The mockup's `BLOCK_PH` (mockup/views.js): the hint an empty block shows while it holds the caret. */
export const PARAGRAPH_HINT =
  'Type ‘/’ for commands, ‘[[’ to link a task, meeting, test or company';

/**
 * The placeholder text of an empty textblock in the `note` preset. `fallback` is the host's
 * `placeholder` prop (or the collab "Loading…"), used for a plain paragraph; every other block
 * names its kind.
 */
export function blockPlaceholder(node: PMNode, parent: PMNode, fallback: string): string {
  const name = node.type.name;
  if (name === 'heading') return `Heading ${String(node.attrs['level'])}`;
  if (name === 'codeBlock') return 'Code';
  if (name === 'paragraph') {
    switch (parent.type.name) {
      case 'listItem':
        return 'List';
      case 'taskItem':
        return 'To-do';
      case 'blockquote':
        return 'Quote';
      case 'callout':
        return 'Callout';
      case 'tableCell':
      case 'tableHeader':
        return '';
      default:
    }
  }
  return fallback === '' ? PARAGRAPH_HINT : fallback;
}

const key = new PluginKey<DecorationSet>('wraptNotePlaceholder');

function decorations(state: EditorState, fallback: string): DecorationSet | null {
  const { selection, doc } = state;
  if (!selection.empty) return null;
  const $anchor = selection.$anchor;
  const block = $anchor.parent;
  if (!block.isTextblock || block.content.size !== 0) return null;
  const parent = $anchor.depth > 0 ? $anchor.node(-1) : doc;
  const empty = doc.childCount === 1 && doc.firstChild === block;
  const classes = empty ? 'is-empty is-editor-empty' : 'is-empty';
  return DecorationSet.create(doc, [
    Decoration.node($anchor.before(), $anchor.after(), {
      class: classes,
      'data-placeholder': blockPlaceholder(block, parent, fallback),
    }),
  ]);
}

/**
 * Replaces TipTap's `Placeholder` for the `note` preset (which cannot see the parent of an empty
 * paragraph: the list item, the quote, the callout). It reads the document of the state it
 * decorates, so a block that has just become a list item shows "List" at once.
 */
export function notePlaceholder(fallback: () => string): Extension {
  return Extension.create({
    name: 'wraptNotePlaceholder',
    addProseMirrorPlugins() {
      return [
        new Plugin({
          key,
          props: { decorations: (state) => decorations(state, fallback()) },
        }),
      ];
    },
  });
}
