import {
  exportBounds,
  exportItems,
  paintForExport,
  type BoardItem,
  type CardFaceResolver,
  type Ctx2D,
  type Rect,
  type Theme,
} from '@wrapt/board-engine';
import { projectCardItems } from './cards/card-display';
import { cardFaceResolver } from './find/card-face';
import { boardFileUrl } from './items/Image';

/** The longest side of an exported image, in pixels (browsers refuse larger canvases). */
export const MAX_EXPORT_SIDE = 8192;
/** The most pixels one exported image holds. */
export const MAX_EXPORT_PIXELS = 50_000_000;
const IMAGE_TIMEOUT_MS = 10_000;

export interface ExportPngOptions {
  scale: number;
  /** Leave the background clear (a PNG with alpha) instead of the theme's. */
  transparent: boolean;
  theme: Theme;
  /** Export only these items (a frame brings its children); the whole board when omitted. */
  ids?: readonly string[] | undefined;
}

/** The part of a canvas the export uses (a real `HTMLCanvasElement` has it; tests pass a fake). */
export interface ExportCanvas {
  width: number;
  height: number;
  getContext(kind: '2d'): unknown;
  toBlob(done: (blob: Blob | null) => void, type?: string, quality?: number): void;
}

export interface ExportDeps {
  createCanvas?: (width: number, height: number) => ExportCanvas;
  /** Loads the picture of an image item (by its file id); a failure leaves its placeholder. */
  loadImage?: (fileId: string) => Promise<unknown>;
  /**
   * What a Wrapt card may show (the permission-aware projection; default: the resolver the board
   * installed). An unreadable card is drawn as "Unavailable", never with its stored title.
   */
  cardFace?: CardFaceResolver;
}

export interface ExportSize {
  width: number;
  height: number;
  /** The scale actually used: lower than asked when the board is too large for one image. */
  scale: number;
  capped: boolean;
}

/** The pixel size of an export of `bounds` at `scale`, within the browser's limits. */
export function exportSize(bounds: Rect, scale: number): ExportSize {
  let effective = scale;
  const longest = Math.max(bounds.w, bounds.h, 1);
  if (longest * effective > MAX_EXPORT_SIDE) effective = MAX_EXPORT_SIDE / longest;
  const area = Math.max(bounds.w * bounds.h, 1);
  if (area * effective * effective > MAX_EXPORT_PIXELS) {
    effective = Math.min(effective, Math.sqrt(MAX_EXPORT_PIXELS / area));
  }
  return {
    width: Math.min(MAX_EXPORT_SIDE, Math.max(1, Math.ceil(bounds.w * effective))),
    height: Math.min(MAX_EXPORT_SIDE, Math.max(1, Math.ceil(bounds.h * effective))),
    scale: effective,
    capped: effective < scale,
  };
}

export function browserCanvas(width: number, height: number): ExportCanvas {
  const canvas = document.createElement('canvas');
  canvas.width = width;
  canvas.height = height;
  return canvas;
}

export function browserImage(fileId: string): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const image = new Image();
    const timer = setTimeout(() => {
      reject(new Error('The image took too long to load.'));
    }, IMAGE_TIMEOUT_MS);
    image.onload = () => {
      clearTimeout(timer);
      resolve(image);
    };
    image.onerror = () => {
      clearTimeout(timer);
      reject(new Error('The image could not be loaded.'));
    };
    image.crossOrigin = 'anonymous';
    image.src = boardFileUrl(fileId);
  });
}

export function imageFiles(items: readonly BoardItem[]): string[] {
  const files = new Set<string>();
  for (const item of items) {
    const file = item.t === 'image' ? item.d['file'] : undefined;
    if (typeof file === 'string' && file !== '') files.add(file);
  }
  return Array.from(files);
}

/** Loads the pictures of the image items among `items`; one that fails to load is left out. */
export async function loadExportImages(
  items: readonly BoardItem[],
  deps: ExportDeps = {},
  cache: Map<string, unknown> = new Map(),
): Promise<Map<string, unknown>> {
  const loadImage = deps.loadImage ?? browserImage;
  const files = imageFiles(items).filter((file) => !cache.has(file));
  const loaded = await Promise.allSettled(files.map((file) => loadImage(file)));
  loaded.forEach((result, index) => {
    const file = files[index];
    if (file !== undefined && result.status === 'fulfilled') cache.set(file, result.value);
  });
  return cache;
}

export interface PaintToCanvasOptions {
  theme: Theme;
  /** Leave the background clear instead of the theme's. */
  transparent: boolean;
  /** Fill the whole canvas with this colour first (the painter then leaves the background alone). */
  fill?: string | undefined;
}

/**
 * The shared painter of PNG and PDF export: draws `chosen` (already card-projected) into a new
 * canvas of `size`, with `bounds` mapped to its full area. `board` is the complete board, for
 * geometry that resolves against it. Pictures come from `images` (a missing one is the placeholder).
 */
export function paintToCanvas(
  board: readonly BoardItem[],
  chosen: readonly BoardItem[],
  bounds: Rect,
  size: ExportSize,
  options: PaintToCanvasOptions,
  images: ReadonlyMap<string, unknown>,
  deps: ExportDeps = {},
): ExportCanvas {
  const canvas = (deps.createCanvas ?? browserCanvas)(size.width, size.height);
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('This browser cannot draw the image.');
  if (options.fill !== undefined) {
    const context = ctx as Ctx2D;
    context.save();
    context.fillStyle = options.fill;
    context.fillRect(0, 0, size.width, size.height);
    context.restore();
  }
  paintForExport(ctx as Ctx2D, chosen, bounds, size.scale, {
    theme: options.theme,
    transparent: options.transparent || options.fill !== undefined,
    board,
    resolveImage: (file) => images.get(file),
  });
  return canvas;
}

/**
 * Paints the board (or the selection) with the engine's painter at full detail and returns it as a
 * PNG. An image that does not load is drawn as the painter's placeholder; everything else fails
 * the export with a message for the person.
 */
export async function exportBoardPng(
  items: readonly BoardItem[],
  options: ExportPngOptions,
  deps: ExportDeps = {},
): Promise<Blob> {
  const chosen = projectCardItems(
    exportItems(items, options.ids),
    deps.cardFace ?? cardFaceResolver,
  );
  const bounds = exportBounds(items, { ids: options.ids });
  if (chosen.length === 0 || !bounds) throw new Error('There is nothing to export.');
  const size = exportSize(bounds, options.scale);
  const images = await loadExportImages(chosen, deps);
  const canvas = paintToCanvas(
    items,
    chosen,
    bounds,
    size,
    { theme: options.theme, transparent: options.transparent },
    images,
    deps,
  );
  return new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((blob) => {
      if (blob) resolve(blob);
      else reject(new Error('The browser could not make a PNG.'));
    }, 'image/png');
  });
}

/** The file name of an export: the board's title, without what a file system refuses. */
export function exportFileName(title: string, extension = 'png'): string {
  const clean = title
    // eslint-disable-next-line no-control-regex
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, '')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, 120)
    .trim();
  return `${clean === '' ? 'board' : clean}.${extension}`;
}
