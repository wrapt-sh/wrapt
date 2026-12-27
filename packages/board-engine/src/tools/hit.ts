import type { Point, Rect } from '../geometry/rect.ts';
import { resolveWorldRect } from '../model/items.ts';
import { compareRank } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';
import type { BoardStore } from '../store/store.ts';

/** Slack in screen pixels around items for picking. */
export const HIT_SLOP = 4;
/** Width in screen pixels of the border band that picks a frame. */
const FRAME_BORDER = 8;
/** Height in screen pixels of the title strip above a frame that picks it. */
const FRAME_TITLE = 28;

export interface HitFilter {
  /** Skip connectors. */
  noConnectors?: boolean;
  /** Skip these ids. */
  exclude?: ReadonlySet<string>;
}

// A frame is picked by its border band or its title strip, not by its body, so the body can be
// marquee-selected and its children clicked. Candidates come from the spatial index: an unrotated
// frame's entry is exactly its rect, so the probe (the band and the title strip around the point,
// grown by one unit so rounding can only add candidates) finds it; rotated frames, whose bounding
// box does not cover the unrotated band and title, are always candidates.
function frameHit(store: BoardStore, point: Point, filter: HitFilter): string | undefined {
  const zoom = store.viewport.zoom;
  const border = FRAME_BORDER / zoom;
  const title = FRAME_TITLE / zoom;
  const probe: Rect = {
    x: point.x - border - 1,
    y: point.y - border - 1,
    w: 2 * border + 2,
    h: border + title + 2,
  };
  const candidates = new Set<string>(store.index.rotatedFrameIds());
  for (const entry of store.index.search(probe)) {
    if (entry.kind === 'item') candidates.add(entry.id);
  }
  const frames: BoardItem[] = [];
  for (const id of candidates) {
    const item = store.item(id);
    if (item?.t === 'frame' && filter.exclude?.has(id) !== true) frames.push(item);
  }
  frames.sort((a, b) => compareRank(b, a));
  for (const item of frames) {
    const rect = resolveWorldRect(store.items(), item.id);
    if (!rect) continue;
    const inOuter =
      point.x >= rect.x - border &&
      point.x <= rect.x + rect.w + border &&
      point.y >= rect.y - title &&
      point.y <= rect.y + rect.h + border;
    if (!inOuter) continue;
    const inInner =
      point.x > rect.x + border &&
      point.x < rect.x + rect.w - border &&
      point.y > rect.y &&
      point.y < rect.y + rect.h - border;
    const inTitle = point.y < rect.y && point.x >= rect.x && point.x <= rect.x + rect.w;
    if (!inInner || inTitle) return item.id;
  }
  return undefined;
}

/**
 * The topmost item under a world point for selection or connecting: any item or connector, but
 * frames only by their border or title strip.
 */
export function hitItem(
  store: BoardStore,
  point: Point,
  filter: HitFilter = {},
): string | undefined {
  const tolerance = HIT_SLOP / store.viewport.zoom;
  const hit = store.index.hitTest(point, {
    tolerance,
    filter: (item) =>
      item.t !== 'frame' &&
      !(filter.noConnectors === true && item.t === 'connector') &&
      filter.exclude?.has(item.id) !== true,
  });
  return hit ?? frameHit(store, point, filter);
}
