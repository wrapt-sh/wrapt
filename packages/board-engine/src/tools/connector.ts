import type { Point } from '../geometry/rect.ts';
import { resolveWorldRect } from '../model/items.ts';
import type { BoardItem } from '../model/types.ts';
import { anchorOnRect, nearestSide } from '../router/anchors.ts';
import { resolveConnectorItem } from '../router/connector.ts';
import { createConnector } from '../store/commands.ts';
import type { ConnectorEnd } from '../store/commands.ts';
import type { BoardStore } from '../store/store.ts';
import { hitItem } from './hit.ts';
import { DRAG_THRESHOLD, emptyPreview, makeOutput, screenDistance } from './types.ts';
import type { PointerInput, Tool, ToolHost, ToolOutput } from './types.ts';

/** Distance in screen pixels within which a pointer snaps to a connection dot. */
export const DOT_REACH = 14;

export interface EndTarget {
  end: ConnectorEnd;
  /** The item under the pointer; null for a free end. */
  itemId: string | null;
}

/**
 * Where a connector end dropped at `point` would go: attached to the item under it (to the side
 * whose dot is within reach, else 'auto'), or free at the point.
 */
export function endTarget(
  store: BoardStore,
  point: Point,
  exclude: ReadonlySet<string> = new Set<string>(),
): EndTarget {
  const id = hitItem(store, point, { noConnectors: true, exclude });
  const rect = id === undefined ? undefined : resolveWorldRect(store.items(), id);
  if (id === undefined || !rect) return { end: { x: point.x, y: point.y }, itemId: null };
  const side = nearestSide(rect, point);
  const dot = anchorOnRect(rect, side, 0.5);
  const near = Math.hypot(dot.x - point.x, dot.y - point.y) * store.viewport.zoom <= DOT_REACH;
  return { end: near ? { i: id, s: side, o: 0.5 } : { i: id, s: 'auto' }, itemId: id };
}

function storedEnd(end: ConnectorEnd): Record<string, unknown> {
  if ('i' in end) return { i: end.i, s: end.s ?? 'auto', o: end.o ?? 0.5 };
  return { x: end.x, y: end.y };
}

/** The routed polyline of a connector from one end to another, for previews. */
export function previewRoute(store: BoardStore, from: ConnectorEnd, to: ConnectorEnd): Point[] {
  const fake: BoardItem = {
    id: 'preview_____',
    t: 'connector',
    g: [0, 0, 0, 0, 0, null],
    z: 'a0',
    lock: false,
    s: {},
    d: {},
    c: { a: storedEnd(from), b: storedEnd(to), shape: 'elbow' },
    by: store.userId,
    ts: 0,
    up: 0,
    pr: null,
    text: '',
  };
  const resolved = resolveConnectorItem(fake, store.items());
  return resolved ? resolved.points : [];
}

interface Press {
  from: ConnectorEnd;
  fromId: string;
  startScreen: Point;
  dragging: boolean;
}

/**
 * The connector tool: press on an item (or its dot), drag to preview the route, release over
 * another item to attach (to a dot's side or 'auto') or on empty canvas for a free end. One
 * `createConnector` command per gesture; a click without drag does nothing.
 */
export class ConnectorTool implements Tool {
  private press: Press | undefined;

  constructor(private readonly host: ToolHost) {}

  get active(): boolean {
    return this.press !== undefined;
  }

  idle(): ToolOutput {
    return makeOutput(null, 'crosshair');
  }

  cancel(): ToolOutput {
    this.press = undefined;
    return this.idle();
  }

  pointer(input: PointerInput): ToolOutput {
    const store = this.host.store;
    if (input.type === 'down') {
      if (input.button !== 0) return this.idle();
      const target = endTarget(store, input.world);
      if (target.itemId === null) return this.idle();
      this.press = {
        from: target.end,
        fromId: target.itemId,
        startScreen: input.screen,
        dragging: false,
      };
      return this.idle();
    }
    const press = this.press;
    if (!press) return this.idle();
    if (input.type === 'move') {
      if (!press.dragging && screenDistance(press.startScreen, input.screen) > DRAG_THRESHOLD) {
        press.dragging = true;
      }
      if (!press.dragging) return this.idle();
      const target = endTarget(store, input.world, new Set([press.fromId]));
      const preview = emptyPreview();
      preview.connectorPreview = {
        points: previewRoute(store, press.from, target.end),
        targetId: target.itemId,
      };
      return makeOutput(preview, 'crosshair');
    }
    if (input.type !== 'up') return this.idle();
    this.press = undefined;
    if (!press.dragging) return this.idle();
    const target = endTarget(store, input.world, new Set([press.fromId]));
    store.gestureEnd();
    const id = createConnector(store, press.from, target.end, 'elbow');
    store.gestureEnd();
    if (id !== undefined) store.select([id]);
    if (!input.shift && !this.host.toolLocked) this.host.requestTool('select');
    return makeOutput(null, 'crosshair', id !== undefined);
  }
}
