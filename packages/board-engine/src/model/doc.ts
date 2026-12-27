import * as Y from 'yjs';

/** Origin of local user edits; the undo manager tracks it. */
export const LOCAL_ORIGIN = 'harness-board:local';
/** Origin of the normalizer's repairs (a system origin, never tracked by undo). */
export const NORMALIZER_ORIGIN = 'harness-board:normalizer';
/** Origin of the one-time document setup. */
export const INIT_ORIGIN = 'harness-board:init';

export const BOARD_FORMAT_V = 1;

/** A new board document: `meta {v: 1, bg: 'dots'}` and an empty `items` map. */
export function createBoardDoc(): Y.Doc {
  const doc = new Y.Doc();
  doc.transact(() => {
    const meta = doc.getMap<unknown>('meta');
    meta.set('v', BOARD_FORMAT_V);
    meta.set('bg', 'dots');
    doc.getMap<Y.Map<unknown>>('items');
  }, INIT_ORIGIN);
  return doc;
}

export function getItems(doc: Y.Doc): Y.Map<Y.Map<unknown>> {
  return doc.getMap<Y.Map<unknown>>('items');
}

export function getMeta(doc: Y.Doc): Y.Map<unknown> {
  return doc.getMap<unknown>('meta');
}
