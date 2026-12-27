/** The text metrics the painter reads. */
export interface TextMetricsLike {
  width: number;
}

/**
 * The minimal subset of `CanvasRenderingContext2D` the painter uses, declared here so the engine
 * has no DOM dependency. A real 2D context satisfies it, and so does `RecordingContext` (tests).
 */
export interface Ctx2D {
  save(): void;
  restore(): void;
  translate(x: number, y: number): void;
  rotate(angle: number): void;
  scale(x: number, y: number): void;
  /** Optional so a minimal fake context still satisfies the interface. */
  setTransform?(a: number, b: number, c: number, d: number, e: number, f: number): void;
  beginPath(): void;
  moveTo(x: number, y: number): void;
  lineTo(x: number, y: number): void;
  bezierCurveTo(c1x: number, c1y: number, c2x: number, c2y: number, x: number, y: number): void;
  closePath(): void;
  rect(x: number, y: number, w: number, h: number): void;
  arc(
    x: number,
    y: number,
    radius: number,
    start: number,
    end: number,
    counterclockwise?: boolean,
  ): void;
  ellipse(
    x: number,
    y: number,
    rx: number,
    ry: number,
    rotation: number,
    start: number,
    end: number,
    counterclockwise?: boolean,
  ): void;
  fill(): void;
  stroke(): void;
  fillRect(x: number, y: number, w: number, h: number): void;
  strokeRect(x: number, y: number, w: number, h: number): void;
  clip(): void;
  fillText(text: string, x: number, y: number, maxWidth?: number): void;
  measureText(text: string): TextMetricsLike;
  drawImage(image: unknown, x: number, y: number, w: number, h: number): void;
  setLineDash(segments: number[]): void;
  fillStyle: string;
  strokeStyle: string;
  lineWidth: number;
  /** Optional so a minimal fake context still satisfies the interface. */
  lineCap?: string;
  lineJoin?: string;
  globalAlpha: number;
  font: string;
  textAlign: string;
  textBaseline: string;
}
