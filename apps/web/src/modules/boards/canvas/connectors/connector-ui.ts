import {
  connectorHeads,
  connectorLabel,
  connectorWaypoints,
  setConnectorHeads,
  setConnectorShape,
  setItemStyle,
  type ArrowHead,
  type BoardItem,
  type BoardStore,
  type ConnectorShape,
  type Point,
  type ResolvedConnector,
  type WorldRect,
} from '@wrapt/board-engine';
import { cssColor } from '../item-style';

/*
 * What the DOM needs to draw a connector (mockup `.bc`): the SVG path of its route, the arrowhead
 * shapes, the stroke, and the label chip. Pure functions of the engine's `ResolvedConnector`, so
 * the layer is tested without a renderer and a view re-renders only when `key` changes (an attached
 * item moving changes the route, not the connector item).
 */

/** The stroke of an unselected connector with no colour of its own (mockup `.bc-line`). */
export const CONNECTOR_STROKE = 'var(--fg-2)';
export const CONNECTOR_SELECTED = 'var(--accent)';
/** The width of the invisible line that picks a connector (mockup `.bc-hit`: 14). */
export const CONNECTOR_HIT_WIDTH = 14;

export interface HeadShape {
  /** The SVG path of the head. */
  d: string;
  /** Filled with the line colour; false for the open arrow, which is stroked. */
  filled: boolean;
  /** Which end of the connector it sits on. */
  end: 'a' | 'b';
}

export interface ConnectorModel {
  id: string;
  /** The SVG path of the route (cubic segments for a curved one). */
  d: string;
  stroke: string;
  width: number;
  /** The `stroke-dasharray`, or undefined for a solid line. */
  dash: string | undefined;
  heads: HeadShape[];
  /** The label text ('' for none) and where its chip is centred (world). */
  label: string;
  labelAt: Point;
  /** Everything above in one string: equal keys mean an identical drawing. */
  key: string;
}

function num(value: number): string {
  return String(Math.round(value * 100) / 100);
}

/** The SVG path of a resolved route. */
export function routePath(resolved: ResolvedConnector): string {
  const curves = resolved.route.curves;
  const first = curves[0];
  if (first) {
    let d = `M${num(first.p0.x)} ${num(first.p0.y)}`;
    for (const curve of curves) {
      d += `C${num(curve.c1.x)} ${num(curve.c1.y)} ${num(curve.c2.x)} ${num(curve.c2.y)} ${num(curve.p1.x)} ${num(curve.p1.y)}`;
    }
    return d;
  }
  return resolved.points
    .map((point, index) => `${index === 0 ? 'M' : 'L'}${num(point.x)} ${num(point.y)}`)
    .join('');
}

/** The unit direction of travel into the end of a route, from the nearest earlier point. */
export function directionInto(points: readonly Point[], atEnd: boolean): Point | undefined {
  const count = points.length;
  const tip = atEnd ? points[count - 1] : points[0];
  if (!tip) return undefined;
  for (let i = 1; i < count; i += 1) {
    const other = atEnd ? points[count - 1 - i] : points[i];
    if (!other) continue;
    const dx = tip.x - other.x;
    const dy = tip.y - other.y;
    const length = Math.hypot(dx, dy);
    if (length > 0.5) return { x: dx / length, y: dy / length };
  }
  return undefined;
}

/** The shape of one arrowhead at `tip` travelling along `direction`, as the engine's painter draws it. */
export function headShape(
  head: ArrowHead,
  tip: Point,
  direction: Point,
  size: number,
  end: 'a' | 'b',
): HeadShape | undefined {
  if (head === 'none') return undefined;
  const nx = -direction.y;
  const ny = direction.x;
  const bx = tip.x - direction.x * size;
  const by = tip.y - direction.y * size;
  const half = size * 0.5;
  if (head === 'dot') {
    const cx = tip.x - direction.x * half;
    const cy = tip.y - direction.y * half;
    return {
      d: `M${num(cx - half)} ${num(cy)}a${num(half)} ${num(half)} 0 1 0 ${num(size)} 0a${num(half)} ${num(half)} 0 1 0 ${num(-size)} 0z`,
      filled: true,
      end,
    };
  }
  if (head === 'diamond') {
    const mx = tip.x - direction.x * half;
    const my = tip.y - direction.y * half;
    return {
      d: `M${num(tip.x)} ${num(tip.y)}L${num(mx + nx * half * 0.7)} ${num(my + ny * half * 0.7)}L${num(bx)} ${num(by)}L${num(mx - nx * half * 0.7)} ${num(my - ny * half * 0.7)}z`,
      filled: true,
      end,
    };
  }
  const wing = `M${num(bx + nx * half)} ${num(by + ny * half)}L${num(tip.x)} ${num(tip.y)}L${num(bx - nx * half)} ${num(by - ny * half)}`;
  return head === 'triangle'
    ? { d: `${wing}z`, filled: true, end }
    : { d: wing, filled: false, end };
}

/** The `stroke-dasharray` of `s.dash` (`dashed`, `dotted`, a list of lengths), undefined for solid. */
export function dashArray(item: BoardItem, width: number): string | undefined {
  const dash = item.s['dash'];
  if (dash === 'dashed') return `${num(width * 4 + 4)} ${num(width * 3 + 2)}`;
  if (dash === 'dotted') return `${num(width)} ${num(width * 2 + 2)}`;
  if (Array.isArray(dash)) {
    const lengths = (dash as unknown[]).filter((n): n is number => typeof n === 'number' && n >= 0);
    return lengths.length === 0 ? undefined : lengths.map(num).join(' ');
  }
  return undefined;
}

/** The stroke width of a connector (`s.sw`, 2 by default). */
export function connectorWidth(item: BoardItem): number {
  const sw = item.s['sw'];
  return typeof sw === 'number' && Number.isFinite(sw) && sw > 0 ? sw : 2;
}

/** The drawing of a resolved connector. */
export function connectorModel(item: BoardItem, resolved: ResolvedConnector): ConnectorModel {
  const width = connectorWidth(item);
  const size = Math.max(8, width * 4);
  const heads = connectorHeads(item);
  const shapes: HeadShape[] = [];
  const out = directionInto(resolved.points, true);
  const back = directionInto(resolved.points, false);
  const last = resolved.points[resolved.points.length - 1];
  const first = resolved.points[0];
  if (out && last) {
    const shape = headShape(heads.b, last, out, size, 'b');
    if (shape) shapes.push(shape);
  }
  if (back && first) {
    const shape = headShape(heads.a, first, back, size, 'a');
    if (shape) shapes.push(shape);
  }
  const base = {
    id: item.id,
    d: routePath(resolved),
    stroke: cssColor(item.s['stroke'], CONNECTOR_STROKE),
    width,
    dash: dashArray(item, width),
    heads: shapes,
    label: connectorLabel(item),
    labelAt: { x: num2(resolved.labelPoint.x), y: num2(resolved.labelPoint.y) },
  };
  return { ...base, key: JSON.stringify(base) };
}

function num2(value: number): number {
  return Math.round(value * 100) / 100;
}

/** The size of the label chip (mockup: 12 px of padding and 6.8 px a character, 20 px high). */
export function labelBox(label: string): { width: number; height: number } {
  return { width: 12 + label.length * 6.8, height: 20 };
}

/**
 * The items as the router should see them while a gesture is under way: a ghost with an id
 * overrides that item's rectangle (world coordinates), so an attached connector follows the drag
 * on screen without anything being written to the document.
 */
export function ghostedItems(
  items: ReadonlyMap<string, BoardItem>,
  ghosts: ReadonlyMap<string, { rect: WorldRect }>,
): ReadonlyMap<string, BoardItem> {
  if (ghosts.size === 0) return items;
  return new GhostOverlay(items, ghosts);
}

/**
 * The base map with the ghost overrides on top, without copying the base: construction touches
 * only the ghosts. A map is built (once) only if someone iterates the whole overlay.
 */
class GhostOverlay implements ReadonlyMap<string, BoardItem> {
  private readonly base: ReadonlyMap<string, BoardItem>;
  private readonly overrides = new Map<string, BoardItem>();
  private merged: Map<string, BoardItem> | undefined;

  constructor(
    base: ReadonlyMap<string, BoardItem>,
    ghosts: ReadonlyMap<string, { rect: WorldRect }>,
  ) {
    this.base = base;
    for (const [id, ghost] of ghosts) {
      const item = base.get(id);
      if (!item) continue;
      const { x, y, w, h, r } = ghost.rect;
      this.overrides.set(id, { ...item, g: [x, y, w, h, r, null] });
    }
  }

  get size(): number {
    return this.base.size;
  }

  get(id: string): BoardItem | undefined {
    return this.overrides.get(id) ?? this.base.get(id);
  }

  has(id: string): boolean {
    return this.base.has(id);
  }

  private all(): Map<string, BoardItem> {
    if (this.merged === undefined) {
      const merged = new Map(this.base);
      for (const [id, item] of this.overrides) merged.set(id, item);
      this.merged = merged;
    }
    return this.merged;
  }

  forEach(
    callback: (value: BoardItem, key: string, map: ReadonlyMap<string, BoardItem>) => void,
    thisArg?: unknown,
  ): void {
    this.all().forEach((value, key) => {
      callback.call(thisArg, value, key, this);
    });
  }

  entries() {
    return this.all().entries();
  }

  keys() {
    return this.all().keys();
  }

  values() {
    return this.all().values();
  }

  [Symbol.iterator]() {
    return this.all()[Symbol.iterator]();
  }
}

/** The waypoints of a connector item. */
export function waypointsOf(item: BoardItem): Point[] {
  return item.c ? connectorWaypoints(item.c) : [];
}

function segmentDistance(a: Point, b: Point, p: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lengthSquared = dx * dx + dy * dy;
  const t =
    lengthSquared === 0
      ? 0
      : Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / lengthSquared));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

/**
 * Where a new waypoint at `at` goes in the list: after the waypoints that come before the segment
 * of the chain `start, ...waypoints, end` nearest to it.
 */
export function insertionIndex(
  start: Point,
  waypoints: readonly Point[],
  end: Point,
  at: Point,
): number {
  const chain = [start, ...waypoints, end];
  let best = 0;
  let bestDistance = Infinity;
  for (let i = 0; i < chain.length - 1; i += 1) {
    const a = chain[i];
    const b = chain[i + 1];
    if (!a || !b) continue;
    const distance = segmentDistance(a, b, at);
    if (distance < bestDistance) {
      bestDistance = distance;
      best = i;
    }
  }
  return best;
}

// The choices of the connector style toolbar ------------------------------------------------

export interface ConnectorChoice<T extends string = string> {
  value: T;
  label: string;
}

export const CONNECTOR_SHAPES: readonly ConnectorChoice<ConnectorShape>[] = [
  { value: 'straight', label: 'Straight' },
  { value: 'elbow', label: 'Elbow' },
  { value: 'curved', label: 'Curved' },
];

export const HEAD_CHOICES: readonly ConnectorChoice<ArrowHead>[] = [
  { value: 'none', label: 'None' },
  { value: 'arrow', label: 'Arrow' },
  { value: 'triangle', label: 'Triangle' },
  { value: 'dot', label: 'Dot' },
  { value: 'diamond', label: 'Diamond' },
];

export const CONNECTOR_COLORS: readonly ConnectorChoice[] = [
  { value: 'muted', label: 'Grey' },
  { value: 'ink', label: 'Black' },
  { value: 'accent', label: 'Accent' },
  { value: 'good', label: 'Green' },
  { value: 'warn', label: 'Amber' },
  { value: 'bad', label: 'Red' },
];

export const CONNECTOR_WIDTHS: readonly ConnectorChoice[] = [
  { value: '1', label: 'Thin' },
  { value: '2', label: 'Medium' },
  { value: '4', label: 'Thick' },
];

export const CONNECTOR_DASHES: readonly ConnectorChoice[] = [
  { value: 'solid', label: 'Solid' },
  { value: 'dashed', label: 'Dashed' },
  { value: 'dotted', label: 'Dotted' },
];

/** The shape of a connector item (elbow when unset, as the router reads it). */
export function shapeOfConnector(item: BoardItem): ConnectorShape {
  const shape = item.c?.['shape'];
  return shape === 'straight' || shape === 'curved' ? shape : 'elbow';
}

/** Runs one toolbar choice as its own undo step. */
function step(store: BoardStore, change: () => void): void {
  store.gestureEnd();
  change();
  store.gestureEnd();
}

export function chooseShape(store: BoardStore, id: string, shape: ConnectorShape): void {
  step(store, () => {
    setConnectorShape(store, id, shape);
  });
}

export function chooseHead(store: BoardStore, id: string, end: 'a' | 'b', head: ArrowHead): void {
  step(store, () => {
    setConnectorHeads(store, id, end === 'a' ? { ah: head } : { bh: head });
  });
}

/** Colour, width or dash: a patch of the connector's style (`stroke`, `sw`, `dash`). */
export function chooseStyle(store: BoardStore, id: string, patch: Record<string, unknown>): void {
  step(store, () => {
    setItemStyle(store, [id], patch);
  });
}
