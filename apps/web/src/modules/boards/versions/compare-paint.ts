import {
  expandRect,
  paintForExport,
  resolveConnectorItem,
  resolveWorldRect,
  rotatedBBox,
  unionRects,
  type BoardItem,
  type CardFaceResolver,
  type Ctx2D,
  type Rect,
  type Theme,
} from '@wrapt/board-engine';
import { projectCardItems } from '../canvas/cards/card-display';
import type { ItemDiff } from './diff';
import { snapshotBounds, snapshotSize, type SnapshotBox, type SnapshotSize } from './snapshot';

/*
 * The compare picture (BRD-FR-81): version B (or the current board) painted by the snapshot
 * painter, with an outline over every item that was added (green) or changed (amber) and a dashed
 * red outline where an item of A was removed. Outlines are in the same Canvas 2D transform as the
 * items, so they stay on the items at any size.
 */

export type OutlineKind = 'added' | 'changed' | 'removed';

export interface Outline {
  id: string;
  kind: OutlineKind;
  /** World rectangle (frame-relative geometry resolved in the version the item is read from). */
  rect: Rect;
}

/* Canvas 2D takes literal colours; the values mirror the mockup tokens (--good, --warn, --bad). */
export const OUTLINE_COLOURS: Readonly<Record<OutlineKind, string>> = {
  added: '#4cb782', // color-check-ignore: Canvas 2D takes literal colours; mirrors mockup --good
  changed: '#f2c94c', // color-check-ignore: Canvas 2D takes literal colours; mirrors mockup --warn
  removed: '#eb5757', // color-check-ignore: Canvas 2D takes literal colours; mirrors mockup --bad
};

function worldBox(item: BoardItem, byId: ReadonlyMap<string, BoardItem>): Rect | undefined {
  if (item.t === 'connector') return resolveConnectorItem(item, byId)?.bbox;
  const world = resolveWorldRect(byId, item.id);
  return world === undefined ? undefined : rotatedBBox(world);
}

/** The outlines of a diff: added and changed read from B's geometry, removed from A's. */
export function compareOutlines(
  diff: ItemDiff,
  a: readonly BoardItem[],
  b: readonly BoardItem[],
): Outline[] {
  const inA = new Map(a.map((item) => [item.id, item]));
  const inB = new Map(b.map((item) => [item.id, item]));
  const out: Outline[] = [];
  const push = (kind: OutlineKind, item: BoardItem, from: ReadonlyMap<string, BoardItem>): void => {
    const rect = worldBox(item, from);
    if (rect !== undefined) out.push({ id: item.id, kind, rect });
  };
  for (const item of diff.added) push('added', item, inB);
  for (const change of diff.changed) push('changed', change.after, inB);
  for (const item of diff.removed) push('removed', item, inA);
  return out;
}

/** The world rectangle that holds B's content and every outline, or undefined for two empty sets. */
export function compareBounds(
  b: readonly BoardItem[],
  outlines: readonly Outline[],
): Rect | undefined {
  const content = snapshotBounds(b);
  const rects = outlines.map((outline) => expandRect(outline.rect, 8));
  if (content !== undefined) rects.push(content);
  return unionRects(rects);
}

/**
 * Paints B and the outlines into `ctx` (a canvas sized by `snapshotSize` of `compareBounds`);
 * returns the size, undefined and nothing painted when both sets are empty.
 */
export function paintCompare(
  ctx: Ctx2D,
  diff: ItemDiff,
  a: readonly BoardItem[],
  b: readonly BoardItem[],
  box: SnapshotBox,
  theme: Theme,
  face: CardFaceResolver,
  resolveImage?: (file: string) => unknown,
): SnapshotSize | undefined {
  const outlines = compareOutlines(diff, a, b);
  const bounds = compareBounds(b, outlines);
  if (bounds === undefined) return undefined;
  const size = snapshotSize(bounds, box.maxWidth, box.maxHeight, box.ratio);
  const shown = projectCardItems(b, face);
  paintForExport(ctx, shown, bounds, size.scale, {
    theme,
    transparent: false,
    board: shown,
    resolveImage,
  });
  // One CSS pixel in world units, so outlines keep their width at any fit.
  const px = box.ratio / size.scale;
  ctx.save();
  ctx.scale(size.scale, size.scale);
  ctx.translate(-bounds.x, -bounds.y);
  ctx.lineWidth = 2 * px;
  for (const outline of outlines) {
    const pad = 3 * px;
    ctx.strokeStyle = OUTLINE_COLOURS[outline.kind];
    ctx.setLineDash(outline.kind === 'removed' ? [6 * px, 4 * px] : []);
    ctx.strokeRect(
      outline.rect.x - pad,
      outline.rect.y - pad,
      outline.rect.w + pad * 2,
      outline.rect.h + pad * 2,
    );
  }
  ctx.restore();
  return size;
}
