import { fitRect, resolveWorldRect } from '@wrapt/board-engine';
import type { BoardUi } from '../board-ui';
import { jumpRect, type Pin } from './pin-model';

const PADDING = 120;

/**
 * Brings a pin into view (the zoom never goes above 100%) and, for an item, selects it. False,
 * and nothing changes, when the item is no longer on the board.
 */
export function jumpToPin(ui: BoardUi, pin: Pin): boolean {
  const store = ui.session.store;
  const items = store.items();
  const rect = jumpRect(pin, (id) => resolveWorldRect(items, id));
  if (!rect) return false;
  store.setViewport(fitRect(ui.state.get().size, rect, PADDING));
  if (pin.target.kind === 'item') store.select([pin.target.itemId]);
  return true;
}

/** The world rectangle of an item, for the pins. */
export function itemRect(ui: BoardUi, id: string) {
  return resolveWorldRect(ui.session.store.items(), id);
}
