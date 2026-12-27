import type { Editor } from '@tiptap/core';
import { Fragment, Slice, type Node as PMNode, type NodeType, type Schema } from '@tiptap/pm/model';
import { TextSelection } from '@tiptap/pm/state';
import type { NoteEditorHandle, TemplateBlock } from '../../types.ts';

/**
 * The host handle of the `note` preset (UI5 D3). The editor builds the ProseMirror nodes itself,
 * so empty paragraphs (the writing slots under each template heading) survive, which a Markdown
 * round trip would drop.
 */

type Group = 'bulletList' | 'orderedList' | 'taskList';
const GROUP_OF: Partial<Record<TemplateBlock['type'], Group>> = {
  li: 'bulletList',
  ol: 'orderedList',
  todo: 'taskList',
};

function typeOf(schema: Schema, name: string): NodeType {
  const type = schema.nodes[name];
  if (type === undefined) throw new Error(`the schema has no ${name} node`);
  return type;
}

function build(schema: Schema, blocks: readonly TemplateBlock[]): PMNode[] {
  const para = (text: string | undefined): PMNode =>
    typeOf(schema, 'paragraph').create(
      null,
      text === undefined || text === '' ? undefined : schema.text(text),
    );
  const out: PMNode[] = [];
  let run: { group: Group; items: PMNode[] } | undefined;
  const flush = (): void => {
    if (run === undefined) return;
    out.push(typeOf(schema, run.group).create(null, run.items));
    run = undefined;
  };
  for (const block of blocks) {
    const group = GROUP_OF[block.type];
    if (group !== undefined) {
      const itemType = group === 'taskList' ? 'taskItem' : 'listItem';
      const item = typeOf(schema, itemType).create(
        group === 'taskList' ? { checked: false } : null,
        para(block.text),
      );
      if (run?.group !== group) {
        flush();
        run = { group, items: [] };
      }
      run.items.push(item);
      continue;
    }
    flush();
    switch (block.type) {
      case 'h1':
      case 'h2':
      case 'h3':
        out.push(
          typeOf(schema, 'heading').create(
            { level: Number(block.type.slice(1)) },
            block.text === undefined || block.text === '' ? undefined : schema.text(block.text),
          ),
        );
        break;
      case 'quote':
        out.push(typeOf(schema, 'blockquote').create(null, para(block.text)));
        break;
      case 'callout':
        out.push(typeOf(schema, 'callout').create({ variant: 'info' }, para(block.text)));
        break;
      case 'hr':
        out.push(typeOf(schema, 'horizontalRule').create());
        break;
      default:
        out.push(para(block.text));
    }
  }
  flush();
  return out;
}

export const isEmptyDoc = (doc: PMNode): boolean =>
  doc.childCount === 1 && doc.child(0).type.name === 'paragraph' && doc.child(0).content.size === 0;

export function createNoteHandle(options: {
  editor: Editor;
  /** False while a collaborative editor has not received the server's document. */
  isSynced: () => boolean;
}): NoteEditorHandle {
  const { editor } = options;
  return {
    isEmpty: () => !editor.isDestroyed && isEmptyDoc(editor.state.doc),
    applyTemplate(blocks) {
      // All of it is re-checked now: the editor can have changed since the host last looked.
      if (editor.isDestroyed || !options.isSynced() || !editor.isEditable) return false;
      const { state, view } = editor;
      if (!isEmptyDoc(state.doc) || blocks.length === 0) return false;
      const nodes = build(state.schema, blocks);
      const tr = state.tr.replace(
        0,
        state.doc.content.size,
        new Slice(Fragment.fromArray(nodes), 0, 0),
      );
      let caret: number | undefined;
      tr.doc.descendants((node, pos) => {
        if (caret !== undefined) return false;
        if (node.isTextblock && node.content.size === 0) {
          caret = pos + 1;
          return false;
        }
        return true;
      });
      if (caret !== undefined) tr.setSelection(TextSelection.create(tr.doc, caret));
      view.dispatch(tr.scrollIntoView());
      view.focus();
      return true;
    },
    focus() {
      if (!editor.isDestroyed) editor.commands.focus();
    },
  };
}
