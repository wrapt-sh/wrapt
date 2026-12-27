import type { Ctx2D, TextMetricsLike } from '../painter/ctx.ts';

/** The drawing state at the time of a recorded call. */
export interface RecordedState {
  fillStyle: string;
  strokeStyle: string;
  lineWidth: number;
  globalAlpha: number;
  font: string;
  textAlign: string;
  textBaseline: string;
  lineDash: number[];
}

export interface RecordedCall {
  name: string;
  args: unknown[];
  state: RecordedState;
}

/**
 * A fake canvas context that records every call with its arguments and the drawing state at that
 * moment. `save` and `restore` keep a state stack like a real context. `measureText` returns a
 * width of 7 per character, so text wrapping is deterministic.
 */
export class RecordingContext implements Ctx2D {
  calls: RecordedCall[] = [];
  fillStyle = '#000000'; // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  strokeStyle = '#000000'; // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  lineWidth = 1;
  globalAlpha = 1;
  font = '10px sans-serif';
  textAlign = 'start';
  textBaseline = 'alphabetic';
  private lineDash: number[] = [];
  private readonly stack: RecordedState[] = [];

  private state(): RecordedState {
    return {
      fillStyle: this.fillStyle,
      strokeStyle: this.strokeStyle,
      lineWidth: this.lineWidth,
      globalAlpha: this.globalAlpha,
      font: this.font,
      textAlign: this.textAlign,
      textBaseline: this.textBaseline,
      lineDash: [...this.lineDash],
    };
  }

  private record(name: string, args: unknown[]): void {
    this.calls.push({ name, args, state: this.state() });
  }

  /** The recorded call names, in order. */
  names(): string[] {
    return this.calls.map((call) => call.name);
  }

  /** The recorded calls with this name. */
  named(name: string): RecordedCall[] {
    return this.calls.filter((call) => call.name === name);
  }

  /** The strings passed to `fillText`, in order. */
  texts(): string[] {
    return this.named('fillText').map((call) => String(call.args[0]));
  }

  clear(): void {
    this.calls = [];
  }

  save(): void {
    this.record('save', []);
    this.stack.push(this.state());
  }

  restore(): void {
    this.record('restore', []);
    const saved = this.stack.pop();
    if (!saved) return;
    this.fillStyle = saved.fillStyle;
    this.strokeStyle = saved.strokeStyle;
    this.lineWidth = saved.lineWidth;
    this.globalAlpha = saved.globalAlpha;
    this.font = saved.font;
    this.textAlign = saved.textAlign;
    this.textBaseline = saved.textBaseline;
    this.lineDash = saved.lineDash;
  }

  translate(x: number, y: number): void {
    this.record('translate', [x, y]);
  }

  rotate(angle: number): void {
    this.record('rotate', [angle]);
  }

  scale(x: number, y: number): void {
    this.record('scale', [x, y]);
  }

  setTransform(a: number, b: number, c: number, d: number, e: number, f: number): void {
    this.record('setTransform', [a, b, c, d, e, f]);
  }

  beginPath(): void {
    this.record('beginPath', []);
  }

  moveTo(x: number, y: number): void {
    this.record('moveTo', [x, y]);
  }

  lineTo(x: number, y: number): void {
    this.record('lineTo', [x, y]);
  }

  bezierCurveTo(c1x: number, c1y: number, c2x: number, c2y: number, x: number, y: number): void {
    this.record('bezierCurveTo', [c1x, c1y, c2x, c2y, x, y]);
  }

  closePath(): void {
    this.record('closePath', []);
  }

  rect(x: number, y: number, w: number, h: number): void {
    this.record('rect', [x, y, w, h]);
  }

  arc(
    x: number,
    y: number,
    radius: number,
    start: number,
    end: number,
    counterclockwise?: boolean,
  ): void {
    this.record('arc', [x, y, radius, start, end, counterclockwise]);
  }

  ellipse(
    x: number,
    y: number,
    rx: number,
    ry: number,
    rotation: number,
    start: number,
    end: number,
    counterclockwise?: boolean,
  ): void {
    this.record('ellipse', [x, y, rx, ry, rotation, start, end, counterclockwise]);
  }

  fill(): void {
    this.record('fill', []);
  }

  stroke(): void {
    this.record('stroke', []);
  }

  fillRect(x: number, y: number, w: number, h: number): void {
    this.record('fillRect', [x, y, w, h]);
  }

  strokeRect(x: number, y: number, w: number, h: number): void {
    this.record('strokeRect', [x, y, w, h]);
  }

  clip(): void {
    this.record('clip', []);
  }

  fillText(text: string, x: number, y: number, maxWidth?: number): void {
    this.record('fillText', [text, x, y, maxWidth]);
  }

  measureText(text: string): TextMetricsLike {
    return { width: 7 * text.length };
  }

  drawImage(image: unknown, x: number, y: number, w: number, h: number): void {
    this.record('drawImage', [image, x, y, w, h]);
  }

  setLineDash(segments: number[]): void {
    this.lineDash = [...segments];
    this.record('setLineDash', [segments]);
  }
}
