import { presentedFrames } from '../geometry/frames.ts';
import { rotatedBBox } from '../geometry/rect.ts';
import type { Rect } from '../geometry/rect.ts';
import { resolveWorldRect } from '../model/items.ts';
import { compareKeys, compareRank } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';
import { exportBounds } from '../painter/paint-board.ts';

/** One page of a PDF export: a frame and what it holds, in world units. */
export interface FramePage {
  frameId: string;
  /** The frame title, `Frame n` (its place among the board's frames) when it has none. */
  title: string;
  /** The frame's own rectangle, no padding. */
  bounds: Rect;
  /** The frame id plus the ids of the items placed in it; pass them to the painter. */
  ids: string[];
}

export interface WholeBoardPage {
  bounds: Rect;
  ids: string[];
}

export interface FramePagesOptions {
  /** Keep only the frames in the presentation (those with a presentation rank). */
  onlyPresented: boolean;
}

function compareByPosition(a: BoardItem, b: BoardItem): number {
  return a.g[1] - b.g[1] || a.g[0] - b.g[0] || compareKeys(a.id, b.id);
}

/**
 * The frames in export order: presented frames in presentation order (as Present mode orders
 * them), then the others from top to bottom and left to right.
 */
function orderedFrames(items: readonly BoardItem[]): BoardItem[] {
  const byId = new Map(items.map((item) => [item.id, item]));
  const presented: BoardItem[] = [];
  for (const id of presentedFrames(items)) {
    const frame = byId.get(id);
    if (frame) presented.push(frame);
  }
  const rest = items
    .filter((item) => item.t === 'frame' && item.pr === null)
    .sort(compareByPosition);
  return [...presented, ...rest];
}

/**
 * One page per frame, in presentation order. An empty frame is still a page. Frames outside the
 * presentation follow the presented ones unless `onlyPresented` drops them. With no frames the
 * result is empty; the caller then exports the whole board (`wholeBoardPage`).
 */
export function framePages(items: readonly BoardItem[], opts: FramePagesOptions): FramePage[] {
  const byId = new Map(items.map((item) => [item.id, item]));
  const pages: FramePage[] = [];
  orderedFrames(items).forEach((frame, index) => {
    if (opts.onlyPresented && frame.pr === null) return;
    const world = resolveWorldRect(byId, frame.id);
    if (!world) return;
    const title = typeof frame.d['title'] === 'string' ? frame.d['title'].trim() : '';
    const children = items
      .filter((item) => item.g[5] === frame.id)
      .sort(compareRank)
      .map((item) => item.id);
    pages.push({
      frameId: frame.id,
      title: title === '' ? `Frame ${index + 1}` : title,
      bounds: rotatedBBox(world),
      ids: [frame.id, ...children],
    });
  });
  return pages;
}

/** The single page that holds everything (with the export padding); null for an empty board. */
export function wholeBoardPage(items: readonly BoardItem[]): WholeBoardPage | null {
  const bounds = exportBounds(items);
  if (!bounds) return null;
  return { bounds, ids: items.map((item) => item.id) };
}
