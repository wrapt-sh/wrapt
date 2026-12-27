import { ITEM_KIND_INFO, type BoardItem } from '@wrapt/board-engine';
import { isInteractive } from '../edit-store';
import { frameName, outlineLabel } from '../frames/frame-ui';

/*
 * What a screen reader hears for an item. The names are built from the document, never from the
 * rendered nodes, so they are the same in DOM mode, in Canvas level-of-detail mode and for items
 * the viewport culls. The text part is the Outline tab's label (one helper, two surfaces).
 */

/** The kind of an item as people name it: "Sticky note", "Frame", "Wrapt card". */
export function kindName(item: Pick<BoardItem, 't'>): string {
  return ITEM_KIND_INFO[item.t].label;
}

/** The text of an item (a frame its name, a Wrapt card its key), `Untitled` when it has none. */
export function itemText(item: BoardItem): string {
  return outlineLabel(item);
}

/** "A sticky note", "An image": the kind with its article, for sentences. */
export function withArticle(kind: string): string {
  const lower = kind.toLowerCase();
  return `${/^[aeiou]/.test(lower) ? 'An' : 'A'} ${lower}`;
}

/** The base name of an item: "Sticky note: text". */
export function itemName(item: BoardItem): string {
  return `${kindName(item)}: ${itemText(item)}`;
}

/** One item of the hidden list. */
export interface ItemEntry {
  id: string;
  /** "Sticky note: text". */
  name: string;
  /** The frame the item sits in, by name. */
  frame: string | null;
  /** 1-based position in the reading (z) order. */
  index: number;
  total: number;
  /** The whole accessible name: name, frame and position. */
  label: string;
}

/**
 * The entries of the list in reading order: the items the canvas lets people select, bottom to top
 * (`(z, id)`, the stacking order), each with its frame and its place in the list.
 */
export function listEntries(sorted: readonly BoardItem[]): ItemEntry[] {
  const byId = new Map(sorted.map((item) => [item.id, item]));
  const items = sorted.filter((item) => isInteractive(item.t));
  return items.map((item, position) => {
    const parent = item.g[5];
    const holder = parent === null ? undefined : byId.get(parent);
    const frame = holder?.t === 'frame' ? frameName(holder) : null;
    const index = position + 1;
    const name = itemName(item);
    const where = frame === null ? '' : `, in frame ${frame}`;
    return {
      id: item.id,
      name,
      frame,
      index,
      total: items.length,
      label: `${name}${where}, ${String(index)} of ${String(items.length)}`,
    };
  });
}

/** What the live region says about the person's own selection. */
export function selectionMessage(ids: readonly string[], entries: readonly ItemEntry[]): string {
  if (ids.length === 0) return 'Selection cleared';
  const first = entries.find((entry) => entry.id === ids[0]);
  if (ids.length === 1) return first ? `Selected ${first.name}` : 'Selected 1 item';
  return `${String(ids.length)} items selected`;
}
