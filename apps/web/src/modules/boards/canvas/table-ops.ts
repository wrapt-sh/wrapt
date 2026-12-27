import {
  addCol,
  addRow,
  normalizeCells,
  removeCol,
  removeRow,
  resizeItem,
  type BoardStore,
} from '@wrapt/board-engine';

/** The smallest a table may shrink to when a row or a column is taken out. */
const MIN_TABLE_SIDE = 24;

export type TableOp = 'add-row' | 'add-col' | 'remove-row' | 'remove-col';

/**
 * Adds a row at the bottom, a column at the right, or removes the last one, as the mockup's item
 * menu does. The table grows or shrinks by one row or column of its current size, so the other
 * cells keep theirs (the engine paints rows and columns as shares of the box). The cells and the
 * size are written in one transaction: one undo step. False when the table is missing, locked or
 * at its limit (20 x 20, one row, one column).
 */
export function tableStructure(store: BoardStore, id: string, op: TableOp): boolean {
  const item = store.item(id);
  if (item?.t !== 'table' || item.lock) return false;
  const cells = normalizeCells(item.d['cells']);
  const rows = cells.length;
  const cols = cells[0]?.length ?? 1;
  const [x, y, w, h] = item.g;
  store.gestureEnd();
  const done = store.transact(() => {
    let changed = false;
    let size = { w, h };
    switch (op) {
      case 'add-row':
        changed = addRow(store, id);
        size = { w, h: h + h / rows };
        break;
      case 'add-col':
        changed = addCol(store, id);
        size = { w: w + w / cols, h };
        break;
      case 'remove-row':
        changed = removeRow(store, id, rows - 1);
        size = { w, h: Math.max(MIN_TABLE_SIDE, h - h / rows) };
        break;
      case 'remove-col':
        changed = removeCol(store, id, cols - 1);
        size = { w: Math.max(MIN_TABLE_SIDE, w - w / cols), h };
        break;
    }
    if (changed) resizeItem(store, id, { x, y, w: Math.round(size.w), h: Math.round(size.h) });
    return changed;
  });
  store.gestureEnd();
  return done;
}
