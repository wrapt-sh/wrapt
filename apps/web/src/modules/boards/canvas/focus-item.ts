import { fitRect, resolveConnector, resolveWorldRect } from '@wrapt/board-engine';
import type { BoardUi } from './board-ui';

/** The item id of a board link's hash (`#bd0000000001`), or undefined for no or a malformed one. */
export function itemIdFromHash(hash: string | undefined): string | undefined {
  const id = (hash ?? '').replace(/^#/, '');
  return /^[A-Za-z0-9_-]{6,64}$/.test(id) ? id : undefined;
}

const PADDING = 120;

/**
 * Brings an item to the middle of the canvas (the zoom shows it with room around it, never above
 * 100%) and selects it. False, and nothing changes, when the board has no such item.
 */
export function focusItem(ui: BoardUi, id: string): boolean {
  const store = ui.session.store;
  const items = store.items();
  // A connector's route follows the items it is attached to; its stored rectangle does not.
  const rect =
    items.get(id)?.t === 'connector'
      ? (resolveConnector(items, id)?.bbox ?? resolveWorldRect(items, id))
      : resolveWorldRect(items, id);
  if (!rect) return false;
  const { size } = ui.state.get();
  store.setViewport(fitRect(size, { x: rect.x, y: rect.y, w: rect.w, h: rect.h }, PADDING));
  store.select([id]);
  return true;
}
