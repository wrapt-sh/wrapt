import {
  BoardStore,
  ITEM_KIND_INFO,
  ITEM_TYPES,
  type BoardItem,
  type ItemType,
} from '@wrapt/board-engine';

/*
 * The interaction filter (BD3 plan review M1, lifted type by type in BD4 and BD7a). It lists the
 * item types the canvas draws and lets people select and edit, so an unknown type that arrives in
 * a document (a newer client's) stays in the document untouched. Types the filter excludes are
 * left out of everything that goes through the selection: hit testing, marquee, Select All, move,
 * resize, duplicate, copy and delete all act on the selection, and the selection never holds an
 * inert item. The list is the `interactive` flag of the engine's kind registry
 * (`ITEM_KIND_INFO`), so a new kind is one edit there, plus its view in `ITEM_VIEWS`.
 */

/** The item types the canvas draws and lets people select and edit. */
export const INTERACTIVE_TYPES: readonly ItemType[] = ITEM_TYPES.filter(
  (type) => ITEM_KIND_INFO[type].interactive,
);

export function isInteractive(type: ItemType): boolean {
  return INTERACTIVE_TYPES.includes(type);
}

export function isInteractiveItem(item: BoardItem | undefined): item is BoardItem {
  return item !== undefined && isInteractive(item.t);
}

/** The engine store with a selection that holds interactive items only. */
export class BoardEditStore extends BoardStore {
  override select(ids: readonly string[]): void {
    super.select(ids.filter((id) => isInteractiveItem(this.item(id))));
  }
}
