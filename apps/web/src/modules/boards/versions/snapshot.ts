import {
  exportBounds,
  paintForExport,
  type BoardItem,
  type CardFaceResolver,
  type Ctx2D,
  type Rect,
  type Theme,
} from '@wrapt/board-engine';
import { projectCardItems } from '../canvas/cards/card-display';
import { imageFiles } from '../canvas/export-png';

/*
 * The read-only picture of a saved version (BRD-FR-80): the engine's Canvas 2D painter over the
 * version's items, fit to their content. Wrapt cards go through the viewer's own card projection
 * (`projectCardItems`), so a card the viewer cannot read is "Unavailable"; the title stored in the
 * snapshot is never drawn. Images are drawn once `loadSnapshotImages` has loaded their files with
 * the same authorized loader the board uses; until then, or when a file is unavailable, an image
 * shows the painter's placeholder.
 */

export interface SnapshotBox {
  /** The largest the picture may be, in CSS pixels. */
  maxWidth: number;
  maxHeight: number;
  /** Device pixels per CSS pixel. */
  ratio: number;
}

export interface SnapshotSize {
  /** The canvas size in device pixels. */
  width: number;
  height: number;
  /** World units to device pixels. */
  scale: number;
}

/** The world rectangle of the content, or undefined for an empty version. */
export function snapshotBounds(items: readonly BoardItem[]): Rect | undefined {
  return exportBounds(items);
}

/** The canvas size that fits `bounds` in the box, keeping the aspect ratio (never enlarged). */
export function snapshotSize(
  bounds: Rect,
  maxWidth: number,
  maxHeight: number,
  ratio: number,
): SnapshotSize {
  const fit = Math.min(maxWidth / Math.max(bounds.w, 1), maxHeight / Math.max(bounds.h, 1), 1);
  const scale = fit * ratio;
  return {
    width: Math.max(1, Math.ceil(bounds.w * scale)),
    height: Math.max(1, Math.ceil(bounds.h * scale)),
    scale,
  };
}

/**
 * Paints the version into `ctx` (a canvas already sized by `snapshotSize` for the same box) and
 * returns that size; undefined, painting nothing, when the version is empty. `resolveImage` gives
 * the loaded picture of an image item's file, undefined for the placeholder.
 */
export function paintSnapshot(
  ctx: Ctx2D,
  items: readonly BoardItem[],
  box: SnapshotBox,
  theme: Theme,
  face: CardFaceResolver,
  resolveImage?: (file: string) => unknown,
): SnapshotSize | undefined {
  const bounds = snapshotBounds(items);
  if (items.length === 0 || bounds === undefined) return undefined;
  const size = snapshotSize(bounds, box.maxWidth, box.maxHeight, box.ratio);
  const shown = projectCardItems(items, face);
  paintForExport(ctx, shown, bounds, size.scale, {
    theme,
    transparent: false,
    board: shown,
    resolveImage,
  });
  return size;
}

/**
 * Loads the pictures of the version's image items by file id with `load` (the board's authorized
 * loader). A file that fails to load is left out, so its image keeps the placeholder.
 */
export async function loadSnapshotImages(
  items: readonly BoardItem[],
  load: (fileId: string) => Promise<unknown>,
): Promise<Map<string, unknown>> {
  const files = imageFiles(items);
  const loaded = await Promise.allSettled(files.map((file) => load(file)));
  const images = new Map<string, unknown>();
  loaded.forEach((result, index) => {
    const file = files[index];
    if (file !== undefined && result.status === 'fulfilled') images.set(file, result.value);
  });
  return images;
}
