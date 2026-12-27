import type { Point } from '../geometry/rect.ts';
import { DEFAULT_GRID_SIZE, SNAP_PIXELS } from './snap.ts';
import type { Guide } from './snap.ts';

export interface WaypointSnapOptions {
  /** The viewport zoom; the alignment distance is 5 screen pixels, so `5 / zoom` world units. */
  zoom: number;
  /** Master switch; false returns the point untouched. Default true. */
  enabled?: boolean;
  /** Snap to the grid on an axis where nothing aligned. Default false. */
  grid?: boolean;
  gridSize?: number;
  /** The other waypoints of the connector. */
  others?: readonly Point[];
  /** The anchor points of the two ends. */
  anchors?: readonly Point[];
}

export interface WaypointSnapResult {
  point: Point;
  guides: Guide[];
}

interface Hit {
  value: number;
  /** The candidate on the other axis, to span the guide to. */
  across: number;
  distance: number;
}

function nearest(
  value: number,
  candidates: readonly Point[],
  axis: 'x' | 'y',
  limit: number,
): Hit | undefined {
  let best: Hit | undefined;
  for (const candidate of candidates) {
    const line = candidate[axis];
    const distance = Math.abs(line - value);
    if (!Number.isFinite(line) || distance > limit) continue;
    if (!best || distance < best.distance) {
      best = { value: line, across: axis === 'x' ? candidate.y : candidate.x, distance };
    }
  }
  return best;
}

/**
 * Snaps a dragged waypoint. Per axis it first aligns to the nearest of the other waypoints and the
 * end anchors within `5 / zoom`, drawing a guide; where nothing aligned and the grid is on it
 * snaps to the grid. With `enabled: false` the point is returned untouched.
 */
export function snapWaypoint(point: Point, options: WaypointSnapOptions): WaypointSnapResult {
  if (options.enabled === false) return { point, guides: [] };
  const limit =
    SNAP_PIXELS / (Number.isFinite(options.zoom) && options.zoom > 0 ? options.zoom : 1);
  const candidates = [...(options.others ?? []), ...(options.anchors ?? [])];
  const gridSize =
    options.gridSize !== undefined && options.gridSize > 0 ? options.gridSize : DEFAULT_GRID_SIZE;
  const guides: Guide[] = [];
  const result: Point = { x: point.x, y: point.y };
  const hitX = nearest(point.x, candidates, 'x', limit);
  const hitY = nearest(point.y, candidates, 'y', limit);
  if (hitX) {
    result.x = hitX.value;
    guides.push({
      axis: 'x',
      pos: hitX.value,
      from: Math.min(point.y, hitX.across),
      to: Math.max(point.y, hitX.across),
    });
  } else if (options.grid === true) {
    result.x = Math.round(point.x / gridSize) * gridSize;
  }
  if (hitY) {
    result.y = hitY.value;
    guides.push({
      axis: 'y',
      pos: hitY.value,
      from: Math.min(point.x, hitY.across),
      to: Math.max(point.x, hitY.across),
    });
  } else if (options.grid === true) {
    result.y = Math.round(point.y / gridSize) * gridSize;
  }
  return { point: result, guides };
}
