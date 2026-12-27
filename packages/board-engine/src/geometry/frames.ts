import { resolveWorldRect } from '../model/items.ts';
import { compareKeys, compareRank } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';
import { containsPoint, rectCentre } from './rect.ts';
import type { Point, RotatedRect } from './rect.ts';

/** What the frame helpers need from an item. */
export type FrameItem = Pick<BoardItem, 'id' | 't' | 'g' | 'z' | 'pr'>;

function frameRect(frame: FrameItem): RotatedRect {
  const [x, y, w, h, r] = frame.g;
  return { x, y, w, h, r };
}

function frameList(items: readonly FrameItem[]): FrameItem[] {
  return items.filter((item) => item.t === 'frame');
}

/**
 * The frame that contains a world point: of the frames that contain it, the one highest in
 * `(z, id)` order wins. Frames never nest, so there is one answer. Undefined for none.
 */
export function frameAtPoint(items: readonly FrameItem[], point: Point): string | undefined {
  let best: FrameItem | undefined;
  for (const frame of frameList(items)) {
    if (!containsPoint(frameRect(frame), point)) continue;
    if (!best || compareRank(best, frame) < 0) best = frame;
  }
  return best?.id;
}

/**
 * The frame an item dropped at a world rectangle belongs to: the frame that contains the
 * rectangle's centre (highest rank wins). A frame is never placed into a frame; `ignoreId` skips
 * the dragged item itself.
 */
export function frameForRect(
  items: readonly FrameItem[],
  rect: RotatedRect,
  ignoreId?: string,
): string | undefined {
  return frameAtPoint(
    items.filter((item) => item.id !== ignoreId),
    rectCentre(rect),
  );
}

/** The frame an item (any type but frame) belongs to by its centre, from its stored geometry. */
export function frameForItem(items: readonly FrameItem[], id: string): string | undefined {
  const byId = new Map(items.map((item) => [item.id, item]));
  const item = byId.get(id);
  if (!item || item.t === 'frame') return undefined;
  const world = resolveWorldRect(byId, id);
  return world ? frameForRect(items, world, id) : undefined;
}

/** Ids of the children of a frame (`g[5] === frameId`) in `(z, id)` order. */
export function frameMembers(items: readonly FrameItem[], frameId: string): string[] {
  return items
    .filter((item) => item.g[5] === frameId)
    .sort(compareRank)
    .map((item) => item.id);
}

/** Members of every frame at once: frame id to child ids in `(z, id)` order. */
export function membersByFrame(items: readonly FrameItem[]): Map<string, string[]> {
  const result = new Map<string, string[]>();
  for (const item of [...items].sort(compareRank)) {
    const parent = item.g[5];
    if (parent === null) continue;
    const list = result.get(parent);
    if (list) list.push(item.id);
    else result.set(parent, [item.id]);
  }
  return result;
}

function comparePresentation(a: FrameItem, b: FrameItem): number {
  return compareKeys(a.pr ?? '', b.pr ?? '') || compareKeys(a.id, b.id);
}

/** Frames in the presentation (those with a `pr`), in presentation order `(pr, id)`. */
export function presentedFrames(items: readonly FrameItem[]): string[] {
  return frameList(items)
    .filter((frame) => frame.pr !== null)
    .sort(comparePresentation)
    .map((frame) => frame.id);
}

/**
 * The frame outline: presented frames in presentation order, then the other frames in `(z, id)`
 * order.
 */
export function frameOutline(items: readonly FrameItem[]): string[] {
  const rest = frameList(items)
    .filter((frame) => frame.pr === null)
    .sort(compareRank)
    .map((frame) => frame.id);
  return [...presentedFrames(items), ...rest];
}
