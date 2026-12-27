import {
  blocksEqual,
  getItems,
  getRichText,
  patchRichText,
  setUpdatedAt,
  typeHasText,
  type BoardStore,
  type InlineNode,
  type TextBlock,
} from '@wrapt/board-engine';
import * as Y from 'yjs';

/** The item's text fragment (`tx`), when it has one. */
export function itemFragment(doc: Y.Doc, id: string): Y.XmlFragment | undefined {
  const tx = getItems(doc).get(id)?.get('tx');
  return tx instanceof Y.XmlFragment ? tx : undefined;
}

/** The item's text as blocks (none for an item without a fragment). */
export function modelBlocks(doc: Y.Doc, id: string): TextBlock[] {
  const fragment = itemFragment(doc, id);
  return fragment ? getRichText(fragment) : [];
}

function inlineLength(content: readonly InlineNode[]): number {
  let total = 0;
  for (const node of content) {
    if (node.kind === 'text') total += node.text.length;
    else total += (node.label !== '' ? node.label : node.ref).length;
  }
  return total;
}

/** The characters the blocks hold, lines joined by one newline (what the text limit counts). */
export function blocksLength(blocks: readonly TextBlock[]): number {
  const lines: number[] = [];
  for (const block of blocks) {
    if (block.kind === 'paragraph') lines.push(inlineLength(block.content));
    else for (const item of block.items) lines.push(inlineLength(item));
  }
  return lines.reduce((sum, n) => sum + n, 0) + Math.max(0, lines.length - 1);
}

/**
 * Writes the editor's blocks into the item's `tx` fragment in one transaction with the store's
 * local origin, so the board's undo manager tracks the text (typing within the capture window is
 * one step; the editor ends the step on blur). The write is a minimal edit (`patchRichText`), so a
 * peer typing in the same item merges. False for a missing item or one that has no text.
 */
export function writeItemText(
  store: BoardStore,
  id: string,
  blocks: readonly TextBlock[],
): boolean {
  const item = store.item(id);
  if (!item || !typeHasText(item.t)) return false;
  const itemMap = getItems(store.doc).get(id);
  if (!itemMap) return false;
  store.transact(() => {
    const existing = itemMap.get('tx');
    const tx = existing instanceof Y.XmlFragment ? existing : new Y.XmlFragment();
    if (tx !== existing) itemMap.set('tx', tx);
    patchRichText(tx, blocks);
    setUpdatedAt(store.doc, id, store.now());
  });
  return true;
}

/**
 * Writes the editor's blocks as an edit of the document as it was at `base` (an encoded state of
 * the whole document), merged into the current document like a peer's edit. An IME composition
 * keeps the DOM from following the document, so its result is relative to the text at the start of
 * the composition: a peer's edit made meanwhile survives instead of being overwritten.
 */
export function writeItemTextSince(
  store: BoardStore,
  id: string,
  base: Uint8Array,
  blocks: readonly TextBlock[],
): boolean {
  const item = store.item(id);
  if (!item || !typeHasText(item.t)) return false;
  const past = new Y.Doc();
  Y.applyUpdate(past, base);
  const fragment = itemFragment(past, id);
  if (!fragment) return writeItemText(store, id, blocks);
  if (blocksEqual(getRichText(fragment), blocks)) {
    past.destroy();
    return true;
  }
  const before = Y.encodeStateVector(past);
  patchRichText(fragment, blocks);
  const edit = Y.encodeStateAsUpdate(past, before);
  past.destroy();
  store.transact(() => {
    Y.applyUpdate(store.doc, edit);
    setUpdatedAt(store.doc, id, store.now());
  });
  return true;
}
