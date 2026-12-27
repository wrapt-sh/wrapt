import type { Extensions } from '@tiptap/core';
import { Table } from '@tiptap/extension-table/table';

/**
 * The `tables` chunk (D7): TipTap's `Table` with prosemirror-tables (cell selection, Tab
 * navigation, row and column commands). Passed as `options.tables` to `wraptExtensions`, which
 * swaps it in for the base-set `WraptTable`. Not re-exported from `index.ts`: importing this
 * module is what pulls prosemirror-tables into a bundle.
 */
export function tablesExtensions(): Extensions {
  return [Table.configure({ resizable: false })];
}
