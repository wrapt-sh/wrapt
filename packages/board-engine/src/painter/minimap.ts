import type { Point, Rect } from '../geometry/rect.ts';
import { fromLocalPoint, rotatedBBox, unionRect, unionRects } from '../geometry/rect.ts';
import { strokeLocalPoints } from '../geometry/stroke.ts';
import type { Size } from '../geometry/viewport.ts';
import { resolveWorldRect } from '../model/items.ts';
import type { WorldRect } from '../model/items.ts';
import { compareRank } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';
import { resolveConnectorItem } from '../router/connector.ts';
import type { ResolvedConnector } from '../router/connector.ts';
import { RouteCache } from '../router/route-cache.ts';
import type { Ctx2D } from './ctx.ts';
import { LIGHT_THEME, resolveColor } from './palette.ts';
import type { Theme } from './palette.ts';

/** The mapping between world space and the minimap: `screen = (world - origin) * scale + offset`. */
export interface MinimapTransform {
  scale: number;
  /** World point at the minimap's top-left of the mapped area. */
  worldX: number;
  worldY: number;
  /** Where that point sits inside the minimap, in pixels (centres the content). */
  offsetX: number;
  offsetY: number;
}

const PADDING = 4;

/** The union of the items' rotated bounding boxes, connectors excluded. */
function contentBounds(
  items: readonly BoardItem[],
  byId: ReadonlyMap<string, BoardItem>,
): Rect | undefined {
  const rects: Rect[] = [];
  for (const item of items) {
    const world = item.t === 'connector' ? undefined : resolveWorldRect(byId, item.id);
    if (world) rects.push(rotatedBBox(world));
  }
  return unionRects(rects);
}

/**
 * The transform that fits the content and the viewport rectangle into a minimap of `size` with a
 * fixed 4 px margin, keeping the aspect ratio.
 */
export function transformFor(
  content: Rect | undefined,
  viewportWorldRect: Rect,
  size: Size,
): MinimapTransform {
  const all = content ? unionRect(content, viewportWorldRect) : viewportWorldRect;
  const availableW = Math.max(1, size.width - 2 * PADDING);
  const availableH = Math.max(1, size.height - 2 * PADDING);
  const scale = Math.min(availableW / Math.max(1, all.w), availableH / Math.max(1, all.h));
  return {
    scale,
    worldX: all.x,
    worldY: all.y,
    offsetX: (size.width - all.w * scale) / 2,
    offsetY: (size.height - all.h * scale) / 2,
  };
}

/**
 * The transform that fits all the items and the viewport rectangle into a minimap of `size` with
 * a fixed 4 px margin, keeping the aspect ratio (so the map never distorts and the viewport
 * rectangle moves one to one with panning while it is inside the content).
 */
export function minimapTransform(
  items: readonly BoardItem[],
  viewportWorldRect: Rect,
  size: Size,
): MinimapTransform {
  const byId = new Map(items.map((item) => [item.id, item]));
  return transformFor(contentBounds(items, byId), viewportWorldRect, size);
}

/** The world point under a minimap pixel (to centre the viewport on a click or drag). */
export function minimapPointToWorld(transform: MinimapTransform, point: Point): Point {
  return {
    x: (point.x - transform.offsetX) / transform.scale + transform.worldX,
    y: (point.y - transform.offsetY) / transform.scale + transform.worldY,
  };
}

/** The minimap pixel of a world point. */
export function worldToMinimapPoint(transform: MinimapTransform, point: Point): Point {
  return {
    x: (point.x - transform.worldX) * transform.scale + transform.offsetX,
    y: (point.y - transform.worldY) * transform.scale + transform.offsetY,
  };
}

function miniFill(item: BoardItem, theme: Theme): string {
  if (item.t === 'frame') return resolveColor(theme, 'line2');
  if (item.t === 'text') return resolveColor(theme, 'subtle');
  const fill = item.s['fill'];
  if (fill !== undefined) return resolveColor(theme, fill, resolveColor(theme, 'muted'));
  return item.t === 'sticky' ? resolveColor(theme, 'light_yellow') : resolveColor(theme, 'muted');
}

/** The most points a stroke keeps on the minimap (a stroke has up to 1000). */
const MINI_STROKE_POINTS = 64;

// A stroke is a thin line in its own colour, thinned to a few points.
function paintMiniStroke(
  ctx: Ctx2D,
  item: BoardItem,
  world: WorldRect,
  transform: MinimapTransform,
  theme: Theme,
): void {
  const local = strokeLocalPoints(item, { w: world.w, h: world.h });
  const stride = Math.max(1, Math.ceil(local.length / MINI_STROKE_POINTS));
  const picked = local.filter((_, index) => index % stride === 0);
  const last = local[local.length - 1];
  if (last && picked[picked.length - 1] !== last) picked.push(last);
  const [first, ...rest] = picked.map((point) =>
    worldToMinimapPoint(transform, fromLocalPoint(world, point)),
  );
  if (!first) return;
  ctx.beginPath();
  ctx.moveTo(first.x, first.y);
  for (const point of rest) ctx.lineTo(point.x, point.y);
  if (rest.length === 0) ctx.lineTo(first.x + 1, first.y);
  ctx.strokeStyle = resolveColor(theme, item.s['color'], resolveColor(theme, 'ink'));
  ctx.lineWidth = 1;
  ctx.stroke();
}

type MinimapMark =
  | { readonly kind: 'box'; readonly item: BoardItem; readonly box: Rect }
  | { readonly kind: 'stroke'; readonly item: BoardItem; readonly world: WorldRect }
  | { readonly kind: 'line'; readonly points: readonly Point[] };

/** What the minimap draws, independent of the viewport: the content bounds and the marks. */
export interface MinimapModel {
  readonly content: Rect | undefined;
  /** In paint order: frames first, then everything else, each by rank. */
  readonly marks: readonly MinimapMark[];
}

/**
 * Builds the minimap model of a board. `route` resolves a connector (the default routes it
 * afresh; the painter passes a cached resolver).
 */
export function buildMinimapModel(
  items: readonly BoardItem[],
  byId: ReadonlyMap<string, BoardItem>,
  route: (connector: BoardItem) => ResolvedConnector | undefined = (connector) =>
    resolveConnectorItem(connector, byId),
): MinimapModel {
  const frames = items.filter((item) => item.t === 'frame').sort(compareRank);
  const others = items.filter((item) => item.t !== 'frame').sort(compareRank);
  const marks: MinimapMark[] = [];
  for (const item of [...frames, ...others]) {
    if (item.t === 'connector') {
      const points = route(item)?.points ?? [];
      if (points.length > 0) marks.push({ kind: 'line', points });
      continue;
    }
    const world = resolveWorldRect(byId, item.id);
    if (!world) continue;
    if (item.t === 'stroke') marks.push({ kind: 'stroke', item, world });
    else marks.push({ kind: 'box', item, box: rotatedBBox(world) });
  }
  return { content: contentBounds(items, byId), marks };
}

/** Fills the background and draws every mark; the caller owns `save` and `restore`. */
export function paintMarks(
  ctx: Ctx2D,
  model: MinimapModel,
  transform: MinimapTransform,
  size: Size,
  theme: Theme,
): void {
  ctx.fillStyle = resolveColor(theme, 'sunken');
  ctx.fillRect(0, 0, size.width, size.height);
  for (const mark of model.marks) {
    if (mark.kind === 'line') {
      const [first, ...rest] = mark.points;
      if (!first) continue;
      ctx.beginPath();
      const start = worldToMinimapPoint(transform, first);
      ctx.moveTo(start.x, start.y);
      for (const point of rest) {
        const p = worldToMinimapPoint(transform, point);
        ctx.lineTo(p.x, p.y);
      }
      ctx.strokeStyle = resolveColor(theme, 'subtle');
      ctx.lineWidth = 1;
      ctx.stroke();
    } else if (mark.kind === 'stroke') {
      paintMiniStroke(ctx, mark.item, mark.world, transform, theme);
    } else {
      const topLeft = worldToMinimapPoint(transform, { x: mark.box.x, y: mark.box.y });
      ctx.fillStyle = miniFill(mark.item, theme);
      ctx.fillRect(
        topLeft.x,
        topLeft.y,
        Math.max(1, mark.box.w * transform.scale),
        Math.max(1, mark.box.h * transform.scale),
      );
    }
  }
}

/** Draws the viewport rectangle; the caller owns `save` and `restore`. */
export function paintViewportRect(
  ctx: Ctx2D,
  viewportWorldRect: Rect,
  transform: MinimapTransform,
  theme: Theme,
): void {
  const view = viewportWorldRect;
  const corner = worldToMinimapPoint(transform, { x: view.x, y: view.y });
  const w = view.w * transform.scale;
  const h = view.h * transform.scale;
  ctx.fillStyle = resolveColor(theme, 'accentSoft');
  ctx.globalAlpha = 0.5;
  ctx.fillRect(corner.x, corner.y, w, h);
  ctx.globalAlpha = 1;
  ctx.strokeStyle = resolveColor(theme, 'accent');
  ctx.lineWidth = 1.5;
  ctx.strokeRect(corner.x, corner.y, w, h);
}

/**
 * Paints the minimap into a context at the origin: every item as a small filled rectangle (frames
 * first, as on the board), connectors as thin lines, then the viewport rectangle. Returns the
 * transform for `minimapPointToWorld`.
 */
export function paintMinimap(
  ctx: Ctx2D,
  items: readonly BoardItem[],
  viewportWorldRect: Rect,
  size: Size,
  theme: Theme = LIGHT_THEME,
): MinimapTransform {
  const byId = new Map(items.map((item) => [item.id, item]));
  const model = buildMinimapModel(items, byId);
  const transform = transformFor(model.content, viewportWorldRect, size);
  ctx.save();
  paintMarks(ctx, model, transform, size, theme);
  paintViewportRect(ctx, viewportWorldRect, transform, theme);
  ctx.restore();
  return transform;
}

/** What `MinimapPainter` reads from a board (a `BoardStore` satisfies it). */
export interface MinimapSource {
  readonly revision: number;
  sortedItems(): readonly BoardItem[];
  items(): ReadonlyMap<string, BoardItem>;
}

/** An offscreen surface the painter caches the marks in. */
export interface MinimapLayer {
  readonly ctx: Ctx2D;
  readonly image: unknown;
}

/** Creates a layer of the given size in device pixels, or null when there is none (no canvas). */
export type MinimapLayerFactory = (width: number, height: number) => MinimapLayer | null;

interface PaintedKey {
  readonly source: MinimapSource;
  readonly revision: number;
  readonly theme: Theme;
  readonly size: Size;
  readonly pixelRatio: number;
  readonly transform: MinimapTransform;
}

interface LayerState {
  readonly width: number;
  readonly height: number;
  readonly layer: MinimapLayer | null;
  /** What the layer's pixels were painted for; undefined until the first paint. */
  painted: PaintedKey | undefined;
}

interface CachedModel {
  readonly source: MinimapSource;
  readonly revision: number;
  readonly model: MinimapModel;
}

function sameTransform(a: MinimapTransform, b: MinimapTransform): boolean {
  return (
    a.scale === b.scale &&
    a.worldX === b.worldX &&
    a.worldY === b.worldY &&
    a.offsetX === b.offsetX &&
    a.offsetY === b.offsetY
  );
}

/**
 * Paints the minimap from a cached model and an offscreen layer: a pan costs one `drawImage` and
 * the viewport rectangle while the mapping stays, and nothing is re-read from the board until its
 * revision changes. Without a layer it paints directly, like `paintMinimap`.
 */
export class MinimapPainter {
  private readonly createLayer: MinimapLayerFactory | undefined;
  private readonly routes: RouteCache;
  private cached: CachedModel | undefined = undefined;
  private layerState: LayerState | undefined = undefined;

  constructor(createLayer?: MinimapLayerFactory, routes: RouteCache = new RouteCache()) {
    this.createLayer = createLayer;
    this.routes = routes;
  }

  private model(source: MinimapSource): MinimapModel {
    const cached = this.cached;
    if (cached?.source === source && cached.revision === source.revision) return cached.model;
    const items = source.items();
    this.routes.prune(items);
    const model = buildMinimapModel(source.sortedItems(), items, (connector) =>
      this.routes.get(connector, items),
    );
    this.cached = { source, revision: source.revision, model };
    return model;
  }

  /** The transform `paint` uses for this viewport, without painting. */
  transform(source: MinimapSource, viewportWorldRect: Rect, size: Size): MinimapTransform {
    return transformFor(this.model(source).content, viewportWorldRect, size);
  }

  private layerFor(size: Size, pixelRatio: number): LayerState {
    const width = Math.round(size.width * pixelRatio);
    const height = Math.round(size.height * pixelRatio);
    const current = this.layerState;
    if (current?.width === width && current.height === height) return current;
    const created: LayerState = {
      width,
      height,
      layer: this.createLayer ? this.createLayer(width, height) : null,
      painted: undefined,
    };
    this.layerState = created;
    return created;
  }

  paint(
    ctx: Ctx2D,
    source: MinimapSource,
    viewportWorldRect: Rect,
    size: Size,
    theme: Theme = LIGHT_THEME,
    pixelRatio = 1,
  ): MinimapTransform {
    const model = this.model(source);
    const transform = transformFor(model.content, viewportWorldRect, size);
    const state = ctx.setTransform === undefined ? undefined : this.layerFor(size, pixelRatio);
    const layer = state?.layer;
    if (!state || !layer || ctx.setTransform === undefined) {
      ctx.save();
      paintMarks(ctx, model, transform, size, theme);
      paintViewportRect(ctx, viewportWorldRect, transform, theme);
      ctx.restore();
      return transform;
    }
    const painted = state.painted;
    if (
      !painted ||
      painted.source !== source ||
      painted.revision !== source.revision ||
      painted.theme !== theme ||
      painted.size.width !== size.width ||
      painted.size.height !== size.height ||
      painted.pixelRatio !== pixelRatio ||
      !sameTransform(painted.transform, transform)
    ) {
      layer.ctx.save();
      layer.ctx.scale(pixelRatio, pixelRatio);
      paintMarks(layer.ctx, model, transform, size, theme);
      layer.ctx.restore();
      state.painted = {
        source,
        revision: source.revision,
        theme,
        size: { width: size.width, height: size.height },
        pixelRatio,
        transform,
      };
    }
    // Copy 1:1 in device pixels, whatever the pixel ratio.
    ctx.save();
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.drawImage(layer.image, 0, 0, state.width, state.height);
    ctx.restore();
    ctx.save();
    paintViewportRect(ctx, viewportWorldRect, transform, theme);
    ctx.restore();
    return transform;
  }
}
