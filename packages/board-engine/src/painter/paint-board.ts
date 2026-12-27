import type { Rect } from '../geometry/rect.ts';
import { expandRect, rectsIntersect, rotatedBBox, unionRects } from '../geometry/rect.ts';
import type { Size, Viewport } from '../geometry/viewport.ts';
import { visibleWorldRect } from '../geometry/viewport.ts';
import { resolveWorldRect } from '../model/items.ts';
import type { WorldRect } from '../model/items.ts';
import { compareRank } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';
import { resolveConnectorItem } from '../router/connector.ts';
import type { ResolvedConnector } from '../router/connector.ts';
import type { Ctx2D } from './ctx.ts';
import { paintConnector } from './paint-connector.ts';
import { paintItem } from './paint-item.ts';
import { resolveColor } from './palette.ts';
import type { Theme } from './palette.ts';
import type { BoardScene } from './scene.ts';

export interface PaintBoardOptions {
  theme: Theme;
  /** Level of detail: flat shapes with a title line (see `shouldUseCanvasMode`). */
  lod?: boolean | undefined;
  /** Fill the whole canvas with the theme background first. */
  background?: boolean | undefined;
  resolveImage?: ((fileId: string) => unknown) | undefined;
  /** Called with the id of every item as it is painted (tests, hit overlays). */
  onPaint?: ((id: string) => void) | undefined;
}

/** More than this many visible items switches the renderer to canvas mode (ADR-0100). */
export const CANVAS_MODE_ITEMS = 400;
/** Below this zoom the renderer is in canvas mode (ADR-0100). */
export const CANVAS_MODE_ZOOM = 0.3;

/** Whether the board should be drawn on the canvas (true) or as DOM items (false). */
export function shouldUseCanvasMode(visibleCount: number, zoom: number): boolean {
  return visibleCount > CANVAS_MODE_ITEMS || zoom < CANVAS_MODE_ZOOM;
}

/**
 * The paint order: frames first and always below the rest, then everything else (items and
 * connectors) by rank; each group by `(z, id)`.
 */
export function paintOrder(items: readonly BoardItem[]): BoardItem[] {
  const frames = items.filter((item) => item.t === 'frame').sort(compareRank);
  const others = items.filter((item) => item.t !== 'frame').sort(compareRank);
  return [...frames, ...others];
}

/**
 * Paints one item (or connector) when it passes the visibility test. Geometry resolves against
 * `byId`; `route` resolves a connector; `project` changes what is painted, not where.
 */
function paintOne(
  ctx: Ctx2D,
  item: BoardItem,
  byId: ReadonlyMap<string, BoardItem>,
  route: (connector: BoardItem) => ResolvedConnector | undefined,
  visible: Rect | undefined,
  scale: number,
  opts: PaintBoardOptions,
  project: ((item: BoardItem) => BoardItem) | undefined,
): void {
  if (item.t === 'connector') {
    const resolved = route(item);
    if (!resolved) return;
    if (visible && !rectsIntersect(expandRect(resolved.bbox, 8 / scale), visible)) return;
    paintConnector(ctx, resolved, project ? project(item) : item, scale, {
      theme: opts.theme,
      lod: opts.lod,
    });
    opts.onPaint?.(item.id);
    return;
  }
  const rect: WorldRect | undefined = resolveWorldRect(byId, item.id);
  if (!rect) return;
  if (visible && !rectsIntersect(rotatedBBox(rect), visible)) return;
  paintItem(ctx, project ? project(item) : item, scale, {
    theme: opts.theme,
    lod: opts.lod,
    rect,
    resolveImage: opts.resolveImage,
  });
  opts.onPaint?.(item.id);
}

function paintItems(
  ctx: Ctx2D,
  items: readonly BoardItem[],
  visible: Rect | undefined,
  scale: number,
  opts: PaintBoardOptions,
  geometry: readonly BoardItem[] = items,
): void {
  // Geometry (frame parents, connector endpoints) resolves against `geometry`; only `items` paint.
  const byId = new Map(geometry.map((item) => [item.id, item]));
  const route = (connector: BoardItem): ResolvedConnector | undefined =>
    resolveConnectorItem(connector, byId);
  for (const item of paintOrder(items)) {
    paintOne(ctx, item, byId, route, visible, scale, opts, undefined);
  }
}

/**
 * Paints the visible part of a board: the viewport transform is applied here, so the context
 * should start untransformed (`size` is in CSS pixels). Items that do not intersect the visible
 * rectangle are skipped; the order is `paintOrder`.
 */
export function paintBoard(
  ctx: Ctx2D,
  items: readonly BoardItem[],
  viewport: Viewport,
  size: Size,
  opts: PaintBoardOptions,
): void {
  ctx.save();
  if (opts.background === true) {
    ctx.fillStyle = opts.theme.background;
    ctx.fillRect(0, 0, size.width, size.height);
  }
  ctx.translate(viewport.x, viewport.y);
  ctx.scale(viewport.zoom, viewport.zoom);
  // The margin keeps frame titles (above their frame) and thick strokes from popping.
  const visible = expandRect(visibleWorldRect(viewport, size), 40 / viewport.zoom);
  paintItems(ctx, items, visible, viewport.zoom, opts);
  ctx.restore();
}

export interface PaintSceneOptions extends PaintBoardOptions {
  /**
   * Maps an item that is about to be painted to the item to paint (display changes only: the
   * geometry and the routes still come from the unprojected snapshots).
   */
  project?: ((item: BoardItem) => BoardItem) | undefined;
}

/**
 * Like `paintBoard`, but the items are the scene's index candidates for the visible rectangle, so
 * the work follows what is on screen, not the size of the board. The painted set, order and calls
 * equal `paintBoard` over the whole board.
 */
export function paintScene(
  ctx: Ctx2D,
  scene: BoardScene,
  viewport: Viewport,
  size: Size,
  opts: PaintSceneOptions,
): void {
  ctx.save();
  if (opts.background === true) {
    ctx.fillStyle = opts.theme.background;
    ctx.fillRect(0, 0, size.width, size.height);
  }
  ctx.translate(viewport.x, viewport.y);
  ctx.scale(viewport.zoom, viewport.zoom);
  const visible = expandRect(visibleWorldRect(viewport, size), 40 / viewport.zoom);
  // A connector is tested with 8 / zoom of slack; the extra unit only guards float rounding.
  const reach = expandRect(visible, 8 / viewport.zoom + 1);
  const byId = scene.items();
  const route = (connector: BoardItem): ResolvedConnector | undefined => scene.route(connector);
  for (const item of scene.candidates(reach)) {
    paintOne(ctx, item, byId, route, visible, viewport.zoom, opts, opts.project);
  }
  ctx.restore();
}

// ---------------------------------------------------------------- export

export interface ExportBoundsOptions {
  /** Export only these items (a frame brings its children); every item when omitted. */
  ids?: readonly string[] | undefined;
  /** World units added on every side (default 32). */
  padding?: number | undefined;
}

/**
 * The items an export includes: the selected ids plus the children of selected frames, and the
 * connectors that are selected or whose two attached items are both included. Every item when
 * `ids` is omitted.
 */
export function exportItems(items: readonly BoardItem[], ids?: readonly string[]): BoardItem[] {
  if (!ids) return [...items];
  const chosen = new Set(ids);
  for (const item of items) {
    const parent = item.g[5];
    if (parent !== null && chosen.has(parent)) chosen.add(item.id);
  }
  const result = items.filter((item) => item.t !== 'connector' && chosen.has(item.id));
  const included = new Set(result.map((item) => item.id));
  for (const item of items) {
    if (item.t !== 'connector' || !item.c) continue;
    const ends = ['a', 'b'].map((key) => {
      const end = item.c?.[key];
      if (typeof end !== 'object' || end === null) return undefined;
      const record = end as Record<string, unknown>;
      const target = record['i'];
      return typeof target === 'string' ? target : undefined;
    });
    const bothIn = ends.every((end) => end === undefined || included.has(end));
    if (chosen.has(item.id) || (bothIn && ends.some((end) => end !== undefined))) {
      result.push(item);
    }
  }
  return result;
}

/** The world rectangle an export covers (the union of the included items) plus the padding. */
export function exportBounds(
  items: readonly BoardItem[],
  opts: ExportBoundsOptions = {},
): Rect | undefined {
  const chosen = exportItems(items, opts.ids);
  const byId = new Map(items.map((item) => [item.id, item]));
  const rects: Rect[] = [];
  for (const item of chosen) {
    if (item.t === 'connector') {
      const resolved = resolveConnectorItem(item, byId);
      if (resolved) rects.push(resolved.bbox);
    } else {
      const world = resolveWorldRect(byId, item.id);
      if (world) rects.push(rotatedBBox(world));
    }
  }
  const union = unionRects(rects);
  return union ? expandRect(union, opts.padding ?? 32) : undefined;
}

export interface PaintExportOptions {
  theme: Theme;
  /** Leave the background clear (PNG with alpha) instead of the theme background. */
  transparent?: boolean | undefined;
  /**
   * The complete board. Geometry (frame-relative positions, connector endpoints) resolves against
   * it while only `items` are painted; defaults to `items`.
   */
  board?: readonly BoardItem[] | undefined;
  resolveImage?: ((fileId: string) => unknown) | undefined;
}

/**
 * Paints `items` into a canvas that is `bounds.w * scale` by `bounds.h * scale` pixels, with
 * `bounds` mapped to its full area, at full detail. Pass the result of `exportItems` to export a
 * selection. The context should start untransformed.
 */
export function paintForExport(
  ctx: Ctx2D,
  items: readonly BoardItem[],
  bounds: Rect,
  scale: number,
  opts: PaintExportOptions,
): void {
  ctx.save();
  if (opts.transparent !== true) {
    ctx.fillStyle = resolveColor(opts.theme, 'bg', opts.theme.background);
    ctx.fillRect(0, 0, bounds.w * scale, bounds.h * scale);
  }
  ctx.scale(scale, scale);
  ctx.translate(-bounds.x, -bounds.y);
  paintItems(
    ctx,
    items,
    undefined,
    scale,
    { theme: opts.theme, lod: false, resolveImage: opts.resolveImage },
    opts.board ?? items,
  );
  ctx.restore();
}
