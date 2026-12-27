import type { BoardItem, CardFace, CardFaceResolver } from '@wrapt/board-engine';

/*
 * The card display projection as find sees it (BD4 T8).
 *
 * Contract with group C (T4): the permission-aware projection `cardDisplay(item, resolved)` of
 * `canvas/cards/card-display.ts` returns a `CardFace` (`{ available: boolean; title: string }`,
 * from `@wrapt/board-engine`): `available: false` for a denied or unresolved entity, otherwise
 * the live title. Find must match card text only through it, so group C calls
 *
 *   setCardFaceResolver((item: BoardItem) => CardFace): () => void
 *
 * once (the returned function removes it) with a resolver that reads the entity from the query
 * cache and applies `cardDisplay`. Until one is set, every `ref_card` is unavailable and is not
 * matched, which is the safe default.
 */

const UNAVAILABLE: CardFace = { available: false, title: '' };

let current: CardFaceResolver = () => UNAVAILABLE;
const listeners = new Set<() => void>();

/** The resolver find uses for `ref_card` items. */
export const cardFaceResolver: CardFaceResolver = (item: BoardItem) => current(item);

/** Sets the resolver (group C); the result puts the default back. */
export function setCardFaceResolver(resolver: CardFaceResolver): () => void {
  current = resolver;
  for (const listener of Array.from(listeners)) listener();
  return () => {
    if (current === resolver) {
      current = () => UNAVAILABLE;
      for (const listener of Array.from(listeners)) listener();
    }
  };
}

/** Calls `listener` when the resolver is replaced, so an open find bar searches again. */
export function onCardFaceResolverChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
