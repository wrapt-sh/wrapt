import { getSchema, type Extensions } from '@tiptap/core';
import { Blockquote } from '@tiptap/extension-blockquote';
import { Bold } from '@tiptap/extension-bold';
import { Code } from '@tiptap/extension-code';
import { CodeBlock } from '@tiptap/extension-code-block';
import { Details, DetailsContent, DetailsSummary } from '@tiptap/extension-details';
import { Document } from '@tiptap/extension-document';
import { HardBreak } from '@tiptap/extension-hard-break';
import { Heading } from '@tiptap/extension-heading';
import { Highlight } from '@tiptap/extension-highlight';
import { HorizontalRule } from '@tiptap/extension-horizontal-rule';
import { Italic } from '@tiptap/extension-italic';
import { BulletList, ListItem, OrderedList, TaskItem, TaskList } from '@tiptap/extension-list';
import { Paragraph } from '@tiptap/extension-paragraph';
import { Strike } from '@tiptap/extension-strike';
import { TableCell } from '@tiptap/extension-table/cell';
import { TableHeader } from '@tiptap/extension-table/header';
import { TableRow } from '@tiptap/extension-table/row';
import { Text } from '@tiptap/extension-text';
import { Underline } from '@tiptap/extension-underline';
import {
  CharacterCount,
  Dropcursor,
  Gapcursor,
  Placeholder,
  TrailingNode,
  UndoRedo,
} from '@tiptap/extensions';
import type { Schema } from '@tiptap/pm/model';
import { BlockId } from './ids.ts';
import { WraptLink } from './link.ts';
import {
  Callout,
  ChildPage,
  EntityCard,
  EntityRef,
  WraptFile,
  WraptImage,
  WraptTable,
  Mention,
} from './nodes.ts';
import type { WraptPreset } from './presets.ts';

export const WRAPT_DOC_SCHEMA = 'harness-doc';
export const WRAPT_DOC_VERSION = 1;

/**
 * Our `code` mark is exclusive only with itself (ProseMirror's default), not with every mark as
 * TipTap's `excludes: '_'`: a code span can also be bold, linked, and so on, and still round-trip.
 */
const WraptCode = Code.extend({ excludes: 'code' });

/** Ordered lists without TipTap's `type` attribute: Markdown cannot carry it. */
const WraptOrderedList = OrderedList.extend({
  addAttributes() {
    return {
      start: {
        default: 1,
        parseHTML: (element) => {
          const start = parseInt(element.getAttribute('start') ?? '', 10);
          return Number.isFinite(start) ? start : 1;
        },
      },
    };
  },
});

/** Table cells hold exactly one paragraph (D3). */
const WraptTableCell = TableCell.extend({ content: 'paragraph' });
const WraptTableHeader = TableHeader.extend({ content: 'paragraph' });

export interface WraptExtensionOptions {
  /** The `tables` chunk (`tablesExtensions()`): replaces the base-set `table` node. */
  tables?: Extensions;
  /**
   * The `collab` chunk (Collaboration, CollaborationCaret, UniqueID, ...): appended, and the
   * `UndoRedo` extension is dropped because collaborative undo replaces it.
   */
  collab?: Extensions;
}

/**
 * The extension set of schema `harness-doc` v1. Every preset gets the same schema (D2); `preset`
 * is accepted so callers state which one they build, and later tasks use it for editing behaviour.
 */
export function wraptExtensions(
  _preset: WraptPreset,
  options: WraptExtensionOptions = {},
): Extensions {
  const base: Extensions = [
    Document,
    Paragraph,
    Text,
    Heading.configure({ levels: [1, 2, 3] }),
    Blockquote,
    BulletList,
    WraptOrderedList,
    ListItem,
    TaskList,
    TaskItem.configure({ nested: true }),
    CodeBlock,
    HorizontalRule,
    HardBreak,
    WraptTable,
    TableRow,
    WraptTableHeader,
    WraptTableCell,
    Details.configure({ persist: false }),
    DetailsSummary,
    DetailsContent,
    Callout,
    EntityRef,
    Mention,
    EntityCard,
    ChildPage,
    WraptImage,
    WraptFile,
    // Marks, in rank order: the order is the schema's mark rank and fixes nesting in Markdown.
    WraptLink,
    Bold,
    Italic,
    Underline,
    Strike,
    Highlight,
    WraptCode,
    BlockId,
    Placeholder,
    CharacterCount,
    Dropcursor,
    Gapcursor,
    TrailingNode,
    UndoRedo,
  ];

  let extensions = base;
  if (options.tables !== undefined) {
    const at = extensions.findIndex((e) => e.name === 'table');
    extensions = [...extensions.slice(0, at), ...options.tables, ...extensions.slice(at + 1)];
  }
  if (options.collab !== undefined) {
    extensions = [...extensions.filter((e) => e.name !== 'undoRedo'), ...options.collab];
  }
  return extensions;
}

let cached: Schema | undefined;

/** The ProseMirror schema of `harness-doc` v1 (the base set; identical with the chunks). */
export function getWraptSchema(): Schema {
  cached ??= getSchema(wraptExtensions('note'));
  return cached;
}
