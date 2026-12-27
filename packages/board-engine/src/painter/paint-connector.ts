import type { Point } from '../geometry/rect.ts';
import type { ResolvedConnector } from '../router/connector.ts';
import type { BoardItem } from '../model/types.ts';
import type { Ctx2D } from './ctx.ts';
import { LIGHT_THEME, resolveColor } from './palette.ts';
import type { Theme } from './palette.ts';

export type ArrowHead = 'none' | 'arrow' | 'triangle' | 'dot' | 'diamond';

export interface PaintConnectorOptions {
  theme?: Theme | undefined;
  /** Level of detail: only the line, no arrowheads or label. */
  lod?: boolean | undefined;
}

function headOf(value: unknown, fallback: ArrowHead): ArrowHead {
  if (typeof value !== 'string') return fallback;
  if (value === 'arrow' || value === 'open') return 'arrow';
  if (value === 'triangle' || value === 'filled') return 'triangle';
  if (value === 'dot' || value === 'circle') return 'dot';
  if (value === 'diamond') return 'diamond';
  return 'none';
}

/** The arrowheads of a connector: `ah` at end a (default none), `bh` at end b (default arrow). */
export function connectorHeads(connector: BoardItem): { a: ArrowHead; b: ArrowHead } {
  const c = connector.c ?? {};
  return { a: headOf(c['ah'], 'none'), b: headOf(c['bh'], 'arrow') };
}

/**
 * The label text of a connector: `c.lb` (a snapshot projects the text fragment to plain text), or
 * a legacy scalar `c.label` (read-only), '' for none.
 */
export function connectorLabel(connector: BoardItem): string {
  const c = connector.c ?? {};
  const lb = c['lb'];
  if (typeof lb === 'string') return lb;
  const label = c['label'];
  return typeof label === 'string' ? label : '';
}

// The unit direction of travel into `tip`, from the nearest earlier point that is not on it.
function directionInto(points: readonly Point[], fromEnd: boolean): Point | undefined {
  const count = points.length;
  const tip = fromEnd ? points[count - 1] : points[0];
  if (!tip) return undefined;
  for (let i = 1; i < count; i += 1) {
    const other = fromEnd ? points[count - 1 - i] : points[i];
    if (!other) continue;
    const dx = tip.x - other.x;
    const dy = tip.y - other.y;
    const length = Math.hypot(dx, dy);
    if (length > 0.5) return { x: dx / length, y: dy / length };
  }
  return undefined;
}

function paintHead(
  ctx: Ctx2D,
  head: ArrowHead,
  tip: Point,
  direction: Point,
  size: number,
  color: string,
  width: number,
): void {
  if (head === 'none') return;
  const nx = -direction.y;
  const ny = direction.x;
  const bx = tip.x - direction.x * size;
  const by = tip.y - direction.y * size;
  const half = size * 0.5;
  ctx.beginPath();
  if (head === 'dot') {
    ctx.arc(tip.x - direction.x * half, tip.y - direction.y * half, half, 0, 2 * Math.PI);
    ctx.fillStyle = color;
    ctx.fill();
    return;
  }
  if (head === 'diamond') {
    ctx.moveTo(tip.x, tip.y);
    ctx.lineTo(
      tip.x - direction.x * half + nx * half * 0.7,
      tip.y - direction.y * half + ny * half * 0.7,
    );
    ctx.lineTo(bx, by);
    ctx.lineTo(
      tip.x - direction.x * half - nx * half * 0.7,
      tip.y - direction.y * half - ny * half * 0.7,
    );
    ctx.closePath();
    ctx.fillStyle = color;
    ctx.fill();
    return;
  }
  ctx.moveTo(bx + nx * half, by + ny * half);
  ctx.lineTo(tip.x, tip.y);
  ctx.lineTo(bx - nx * half, by - ny * half);
  if (head === 'triangle') {
    ctx.closePath();
    ctx.fillStyle = color;
    ctx.fill();
  } else {
    ctx.strokeStyle = color;
    ctx.lineWidth = width;
    ctx.setLineDash([]);
    ctx.stroke();
  }
}

function dashOf(style: Record<string, unknown>, width: number): number[] {
  const dash = style['dash'];
  if (dash === 'dashed') return [width * 4 + 4, width * 3 + 2];
  if (dash === 'dotted') return [width, width * 2 + 2];
  if (Array.isArray(dash)) {
    return (dash as unknown[]).filter((n): n is number => typeof n === 'number' && n >= 0);
  }
  return [];
}

/**
 * Paints a resolved connector: the route (cubic curves for a curved one), arrowheads, dash, width
 * and the label on a surface-coloured plate at the label point. Like `paintItem`, the context
 * carries the viewport transform and `scale` is the zoom.
 */
export function paintConnector(
  ctx: Ctx2D,
  resolved: ResolvedConnector,
  item: BoardItem,
  scale: number,
  opts: PaintConnectorOptions = {},
): void {
  const theme = opts.theme ?? LIGHT_THEME;
  const style = item.s;
  const sw = typeof style['sw'] === 'number' && Number.isFinite(style['sw']) ? style['sw'] : 2;
  const width = Math.max(sw, 1 / scale);
  const color = resolveColor(theme, style['stroke'], resolveColor(theme, 'muted'));
  ctx.save();
  const opacity = style['opacity'];
  if (typeof opacity === 'number' && opacity < 1) ctx.globalAlpha = Math.max(0, opacity);
  ctx.beginPath();
  const curves = resolved.route.curves;
  const firstCurve = curves[0];
  if (firstCurve) {
    ctx.moveTo(firstCurve.p0.x, firstCurve.p0.y);
    for (const curve of curves) {
      ctx.bezierCurveTo(curve.c1.x, curve.c1.y, curve.c2.x, curve.c2.y, curve.p1.x, curve.p1.y);
    }
  } else {
    const [first, ...rest] = resolved.points;
    if (first) ctx.moveTo(first.x, first.y);
    for (const point of rest) ctx.lineTo(point.x, point.y);
  }
  ctx.strokeStyle = color;
  ctx.lineWidth = width;
  ctx.setLineDash(opts.lod === true ? [] : dashOf(style, width));
  ctx.stroke();
  ctx.setLineDash([]);
  if (opts.lod !== true) {
    const heads = connectorHeads(item);
    const size = Math.max(8, width * 4);
    const out = directionInto(resolved.points, true);
    const back = directionInto(resolved.points, false);
    const last = resolved.points[resolved.points.length - 1];
    const first = resolved.points[0];
    if (out && last) paintHead(ctx, heads.b, last, out, size, color, width);
    if (back && first) paintHead(ctx, heads.a, first, back, size, color, width);
    const label = connectorLabel(item);
    if (label !== '') {
      const fs = 12;
      ctx.font = `400 ${fs}px ${theme.fontFamily}`;
      const textWidth = ctx.measureText(label).width;
      const plateW = textWidth + 10;
      const plateH = fs * 1.5;
      const at = resolved.labelPoint;
      ctx.fillStyle = resolveColor(theme, 'surface');
      ctx.fillRect(at.x - plateW / 2, at.y - plateH / 2, plateW, plateH);
      ctx.fillStyle = resolveColor(theme, 'ink');
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText(label, at.x, at.y);
    }
  }
  ctx.restore();
}
