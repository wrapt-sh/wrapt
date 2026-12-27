import type { BoardItem, CardFace, CardFaceResolver } from '@wrapt/board-engine';

/*
 * The permission-aware card display projection (BD4 T4).
 *
 * `cardDisplay(item, resolved)` is the only source of a Wrapt card's text. The DOM card, find
 * on the board and the PNG export all go through it, so a card the viewer cannot read never shows
 * the title stored in the document (`d.title` is only a cache of an earlier face and may belong
 * to an entity the viewer has lost access to). `resolved` is what the entity query says now:
 *  - `ready`: the viewer can read the entity, `title` is its live title;
 *  - `loading`: not known yet, treated as unreadable until it is;
 *  - `unavailable`: denied, deleted, unknown or gated (also a failed read, which errs safe).
 */

export type EntityState = 'ready' | 'loading' | 'unavailable';

export interface ResolvedEntity {
  state: EntityState;
  /** The live title, only for `ready`. */
  title?: string | undefined;
}

export interface CardDisplay extends CardFace {
  state: EntityState;
}

/** What the viewer has not been told about: used when nothing is resolved. */
export const UNRESOLVED: ResolvedEntity = { state: 'loading' };

/** The entity key of a `ref_card` (`d.ref`), or an empty string. */
export function cardRef(item: BoardItem): string {
  const ref = item.d['ref'];
  return typeof ref === 'string' ? ref : '';
}

/** The text of the card: the live title when readable, nothing otherwise. */
export function cardDisplay(item: BoardItem, resolved: ResolvedEntity = UNRESOLVED): CardDisplay {
  if (resolved.state !== 'ready') return { state: resolved.state, available: false, title: '' };
  const title = resolved.title?.trim() ?? '';
  return { state: 'ready', available: true, title: title === '' ? cardRef(item) : title };
}

/**
 * The items as drawn on a canvas (the level-of-detail view and the PNG export): each `ref_card` is
 * replaced by a copy whose `d` carries the projection (the painter draws "Unavailable" for
 * `d.unavailable` and never reads the stored title then). Other items are returned as they are.
 */
export function projectCardItems(
  items: readonly BoardItem[],
  face: CardFaceResolver,
): readonly BoardItem[] {
  if (!items.some((item) => item.t === 'ref_card')) return items;
  return items.map((item) => projectCardItem(item, face));
}

/** One item as drawn on a canvas: a `ref_card` gets its projection, any other item is itself. */
export function projectCardItem(item: BoardItem, face: CardFaceResolver): BoardItem {
  if (item.t !== 'ref_card') return item;
  const shown = face(item);
  if (!shown.available) return { ...item, d: { unavailable: true } };
  return { ...item, d: { ref: cardRef(item), title: shown.title } };
}
