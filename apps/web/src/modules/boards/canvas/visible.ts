import {
  compareRank,
  expandRect,
  shouldUseCanvasMode,
  visibleWorldRect,
  type BoardItem,
  type BoardStore,
  type Rect,
  type Size,
  type Viewport,
} from '@wrapt/board-engine';
import { isInteractive } from './edit-store';

/** Screen px around the viewport in which items are still mounted, so a pan does not pop. */
export const CULL_MARGIN_PX = 240;

/** What the viewport shows: the items to mount in DOM mode and whether canvas mode is on. */
export interface VisibleSet {
  /** Ids of the DOM items to mount, in stacking order (empty in canvas mode). */
  ids: readonly string[];
  /** Items inside the viewport (the number `shouldUseCanvasMode` is asked about). */
  count: number;
  canvas: boolean;
}

/** The world rectangle whose items are mounted: the viewport and a margin. */
export function cullRect(viewport: Viewport, size: Size): Rect {
  return expandRect(visibleWorldRect(viewport, size), CULL_MARGIN_PX / viewport.zoom);
}

/**
 * Culling by the engine's spatial index (ADR-0100): only items that intersect the viewport (plus
 * a margin) are mounted. Above 400 items in the viewport, or below 30% zoom, the board is drawn on
 * a canvas instead (`shouldUseCanvasMode`) and no DOM item is mounted. Connectors are mounted with
 * the items (by their route, in rank order); the types the board does not edit (`file`, `table`,
 * ...) are never mounted (they are still painted in canvas mode).
 */
export function computeVisible(store: BoardStore, size: Size): VisibleSet {
  const viewport = store.viewport;
  const inView = store.index
    .search(visibleWorldRect(viewport, size))
    .filter((entry) => entry.kind === 'item');
  const count = inView.length;
  const canvas = shouldUseCanvasMode(count, viewport.zoom);
  if (canvas) return { ids: [], count, canvas };
  // Connectors are indexed by the bounds of their route, so they are culled like items. The hits
  // are filtered first and only those are sorted into stacking order: no pass over every item.
  const seen = new Set<string>();
  const hits: BoardItem[] = [];
  for (const entry of store.index.search(cullRect(viewport, size))) {
    if (seen.has(entry.id)) continue;
    seen.add(entry.id);
    const item = store.item(entry.id);
    if (item && isInteractive(item.t)) hits.push(item);
  }
  const ids = hits.sort(compareRank).map((item) => item.id);
  return { ids, count, canvas };
}

export function sameVisible(a: VisibleSet, b: VisibleSet): boolean {
  return (
    a.canvas === b.canvas &&
    a.ids.length === b.ids.length &&
    a.ids.every((id, index) => id === b.ids[index])
  );
}
