import type { Point } from '../geometry/rect.ts';
import { fitStrokePoints, simplifyPoints, strokeWidth } from '../geometry/stroke.ts';
import { createStroke } from '../store/commands.ts';
import { emptyPreview, makeOutput } from './types.ts';
import type { PointerInput, Tool, ToolHost, ToolOutput } from './types.ts';

/** Samples closer than this (world units) to the last one are ignored. */
const MIN_STEP = 0.5;
/** While recording, the samples are thinned once they pass this many (a very long gesture). */
const THIN_AT = 5000;

/** Colour and width the next stroke gets (the pen's style in the host's toolbar). */
export interface PenStyle {
  color: string;
  width: number;
}

/**
 * The pen tool (`P`, BD7a): press, drag and release record one freehand stroke. The document is
 * written once, on release: one `createStroke` (one item, one undo step). While the pointer is
 * down the host draws `Preview.stroke`. `Escape` (the controller calls `cancel`) throws the
 * recording away and writes nothing. The recording is simplified and held to at most 1000 points.
 * The pen stays active after a stroke; a press without a move leaves a dot.
 */
export class PenTool implements Tool {
  private points: Point[] | undefined;
  private style: PenStyle = { color: 'ink', width: 3 };

  constructor(private readonly host: ToolHost) {}

  get active(): boolean {
    return this.points !== undefined;
  }

  get penStyle(): Readonly<PenStyle> {
    return this.style;
  }

  setStyle(style: Partial<PenStyle>): void {
    this.style = {
      color: style.color ?? this.style.color,
      width: strokeWidth({ width: style.width ?? this.style.width }),
    };
  }

  idle(): ToolOutput {
    return makeOutput(null, 'crosshair');
  }

  cancel(): ToolOutput {
    this.points = undefined;
    return this.idle();
  }

  private preview(points: readonly Point[]): ToolOutput {
    const preview = emptyPreview();
    preview.stroke = { points: [...points], color: this.style.color, width: this.style.width };
    return makeOutput(preview, 'crosshair');
  }

  private record(point: Point): void {
    const points = this.points;
    if (!points) return;
    const last = points[points.length - 1];
    if (last && Math.hypot(point.x - last.x, point.y - last.y) < MIN_STEP) return;
    points.push(point);
    if (points.length > THIN_AT) this.points = simplifyPoints(points, MIN_STEP);
  }

  pointer(input: PointerInput): ToolOutput {
    if (input.type === 'down') {
      if (input.button !== 0) return this.idle();
      this.points = [input.world];
      return this.preview(this.points);
    }
    const points = this.points;
    if (!points) return this.idle();
    if (input.type === 'move') {
      this.record(input.world);
      return this.preview(this.points ?? points);
    }
    if (input.type !== 'up') return this.idle();
    this.record(input.world);
    const recorded = this.points ?? points;
    this.points = undefined;
    const store = this.host.store;
    store.gestureEnd();
    const id = createStroke(store, {
      points: fitStrokePoints(recorded),
      color: this.style.color,
      width: this.style.width,
    });
    store.gestureEnd();
    return makeOutput(null, 'crosshair', id !== undefined);
  }
}
