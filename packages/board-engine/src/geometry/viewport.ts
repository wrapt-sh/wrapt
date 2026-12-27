import type { Point, Rect } from './rect.ts';

/**
 * The camera: a world point `w` appears on screen at `w * zoom + (x, y)`, so `x` and `y` are the
 * screen position of the world origin.
 */
export interface Viewport {
  x: number;
  y: number;
  zoom: number;
}

export interface Size {
  width: number;
  height: number;
}

export const MIN_ZOOM = 0.02;
export const MAX_ZOOM = 8;

export function clampZoom(zoom: number): number {
  if (!Number.isFinite(zoom)) return 1;
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom));
}

export function screenToWorld(viewport: Viewport, point: Point): Point {
  return { x: (point.x - viewport.x) / viewport.zoom, y: (point.y - viewport.y) / viewport.zoom };
}

export function worldToScreen(viewport: Viewport, point: Point): Point {
  return { x: point.x * viewport.zoom + viewport.x, y: point.y * viewport.zoom + viewport.y };
}

/** The world rectangle that is visible on a screen of `size`. */
export function visibleWorldRect(viewport: Viewport, size: Size): Rect {
  return {
    x: -viewport.x / viewport.zoom,
    y: -viewport.y / viewport.zoom,
    w: size.width / viewport.zoom,
    h: size.height / viewport.zoom,
  };
}

export function panBy(viewport: Viewport, dx: number, dy: number): Viewport {
  return { x: viewport.x + dx, y: viewport.y + dy, zoom: viewport.zoom };
}

/**
 * Multiplies the zoom by `factor` (clamped to 2%..800%) while the world point under
 * `screenPoint` stays under it.
 */
export function zoomAround(viewport: Viewport, screenPoint: Point, factor: number): Viewport {
  const zoom = clampZoom(viewport.zoom * factor);
  const world = screenToWorld(viewport, screenPoint);
  return { x: screenPoint.x - world.x * zoom, y: screenPoint.y - world.y * zoom, zoom };
}

/** Sets the zoom (clamped) around a screen point. */
export function setZoomAround(viewport: Viewport, screenPoint: Point, zoom: number): Viewport {
  return zoomAround(viewport, screenPoint, clampZoom(zoom) / viewport.zoom);
}

/**
 * The viewport that shows `rect` centred on a screen of `size` with `padding` screen pixels around
 * it. The zoom is the largest that fits but at most `maxZoom` (1 by default, so "fit all" never
 * magnifies a small board), and within 2%..800%. A degenerate rectangle (zero width or height)
 * fits by its other side; a point is centred at `maxZoom`.
 */
export function fitRect(size: Size, rect: Rect, padding = 0, maxZoom = 1): Viewport {
  const availableW = Math.max(1, size.width - 2 * padding);
  const availableH = Math.max(1, size.height - 2 * padding);
  const candidates: number[] = [];
  if (rect.w > 0) candidates.push(availableW / rect.w);
  if (rect.h > 0) candidates.push(availableH / rect.h);
  const fitted = candidates.length > 0 ? Math.min(...candidates) : maxZoom;
  const zoom = clampZoom(Math.min(maxZoom, fitted));
  const centreX = rect.x + rect.w / 2;
  const centreY = rect.y + rect.h / 2;
  return { x: size.width / 2 - centreX * zoom, y: size.height / 2 - centreY * zoom, zoom };
}

/** Like `fitRect`, but may zoom in up to the 800% limit (zoom to selection, zoom to frame). */
export function zoomToRect(size: Size, rect: Rect, padding = 0): Viewport {
  return fitRect(size, rect, padding, MAX_ZOOM);
}
