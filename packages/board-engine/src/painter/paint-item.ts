import { strokeLocalPoints, strokeWidth } from '../geometry/stroke.ts';
import { DEFAULT_COL_WIDTH, fitWidths, normalizeCells, urlHost } from '../model/item-data.ts';
import type { WorldRect } from '../model/items.ts';
import type { BoardItem } from '../model/types.ts';
import type { Ctx2D } from './ctx.ts';
import { resolveColor, textColorOn } from './palette.ts';
import type { Theme } from './palette.ts';

export interface PaintItemOptions {
  theme: Theme;
  /** Level of detail: draw flat shapes with a title line instead of the full item. */
  lod?: boolean | undefined;
  /** The item's world rectangle (needed for an item inside a frame); defaults to `item.g`. */
  rect?: WorldRect | undefined;
  /**
   * Looks up a decoded image by its file id (`d.file`). Whatever it returns is handed to
   * `ctx.drawImage`; undefined shows the placeholder.
   */
  resolveImage?: ((fileId: string) => unknown) | undefined;
}

export const SHAPE_KINDS = [
  'rect',
  'roundrect',
  'ellipse',
  'diamond',
  'triangle',
  'parallelogram',
  'hexagon',
  'star',
  'cylinder',
  'arrow',
  'callout',
  'process',
  'decision',
  'terminator',
  'document',
] as const;

export type ShapeKind = (typeof SHAPE_KINDS)[number];

/** Every value `s.shape` may take: the fifteen engine kinds and `pill` (full-radius ends). */
export const SHAPE_VALUES: readonly string[] = [...SHAPE_KINDS, 'pill'];

const LINE_HEIGHT = 1.3;
const PI = Math.PI;

function str(value: unknown, fallback: string): string {
  return typeof value === 'string' && value !== '' ? value : fallback;
}

function num(value: unknown, fallback: number): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : fallback;
}

function worldRectOf(item: BoardItem, opts: PaintItemOptions): WorldRect {
  if (opts.rect) return opts.rect;
  const [x, y, w, h, r] = item.g;
  return { x, y, w, h, r };
}

// ---------------------------------------------------------------- text

/**
 * Wraps text into lines no wider than `maxWidth` using a width function: paragraphs break at
 * newlines, lines at spaces, and a word wider than a line is split by characters.
 */
export function wrapText(
  measure: (text: string) => number,
  text: string,
  maxWidth: number,
): string[] {
  const lines: string[] = [];
  for (const paragraph of text.split('\n')) {
    if (paragraph === '') {
      lines.push('');
      continue;
    }
    let line = '';
    for (const word of paragraph.split(' ')) {
      const candidate = line === '' ? word : `${line} ${word}`;
      if (measure(candidate) <= maxWidth) {
        line = candidate;
        continue;
      }
      if (line !== '') lines.push(line);
      line = '';
      let rest = word;
      while (measure(rest) > maxWidth && rest.length > 1) {
        let cut = rest.length - 1;
        while (cut > 1 && measure(rest.slice(0, cut)) > maxWidth) cut -= 1;
        lines.push(rest.slice(0, cut));
        rest = rest.slice(cut);
      }
      line = rest;
    }
    lines.push(line);
  }
  return lines;
}

interface TextBlock {
  text: string;
  x: number;
  y: number;
  w: number;
  h: number;
  padding: number;
  fs: number;
  weight: string;
  color: string;
  align: string;
  valign: string;
}

function fontOf(theme: Theme, style: Record<string, unknown>, fs: number, weight: string): string {
  return `${weight} ${fs}px ${str(style['font'], theme.fontFamily)}`;
}

function paintTextBlock(ctx: Ctx2D, block: TextBlock, font: string): void {
  if (block.text === '') return;
  ctx.font = font;
  ctx.fillStyle = block.color;
  ctx.textBaseline = 'top';
  const align = block.align === 'center' || block.align === 'right' ? block.align : 'left';
  ctx.textAlign = align;
  const inner = Math.max(1, block.w - 2 * block.padding);
  const lines = wrapText((s) => ctx.measureText(s).width, block.text, inner);
  const lineHeight = block.fs * LINE_HEIGHT;
  const total = lines.length * lineHeight;
  let y = block.y + block.padding;
  if (block.valign === 'middle') y = block.y + (block.h - total) / 2;
  else if (block.valign === 'bottom') y = block.y + block.h - block.padding - total;
  let x = block.x + block.padding;
  if (align === 'center') x = block.x + block.w / 2;
  else if (align === 'right') x = block.x + block.w - block.padding;
  for (const line of lines) {
    if (y > block.y + block.h) break;
    if (line !== '' && y + lineHeight >= block.y) ctx.fillText(line, x, y);
    y += lineHeight;
  }
}

// ---------------------------------------------------------------- paths

function polygon(ctx: Ctx2D, points: readonly (readonly [number, number])[]): void {
  const [first, ...rest] = points;
  if (!first) return;
  ctx.moveTo(first[0], first[1]);
  for (const point of rest) ctx.lineTo(point[0], point[1]);
  ctx.closePath();
}

function roundRectPath(
  ctx: Ctx2D,
  x: number,
  y: number,
  w: number,
  h: number,
  radius: number,
): void {
  const r = Math.max(0, Math.min(radius, w / 2, h / 2));
  if (r === 0) {
    ctx.rect(x, y, w, h);
    return;
  }
  ctx.moveTo(x + r, y);
  ctx.lineTo(x + w - r, y);
  ctx.arc(x + w - r, y + r, r, -PI / 2, 0);
  ctx.lineTo(x + w, y + h - r);
  ctx.arc(x + w - r, y + h - r, r, 0, PI / 2);
  ctx.lineTo(x + r, y + h);
  ctx.arc(x + r, y + h - r, r, PI / 2, PI);
  ctx.lineTo(x, y + r);
  ctx.arc(x + r, y + r, r, PI, (3 * PI) / 2);
  ctx.closePath();
}

/** Adds the outline of a shape kind to the current path (an unknown kind is a rectangle). */
export function traceShape(
  ctx: Ctx2D,
  kind: string,
  x: number,
  y: number,
  w: number,
  h: number,
): void {
  const cx = x + w / 2;
  const cy = y + h / 2;
  switch (kind) {
    case 'roundrect':
      roundRectPath(ctx, x, y, w, h, Math.min(w, h) * 0.18);
      return;
    case 'terminator':
    case 'pill':
      roundRectPath(ctx, x, y, w, h, h / 2);
      return;
    case 'ellipse':
      ctx.ellipse(cx, cy, w / 2, h / 2, 0, 0, 2 * PI);
      return;
    case 'diamond':
    case 'decision':
      polygon(ctx, [
        [cx, y],
        [x + w, cy],
        [cx, y + h],
        [x, cy],
      ]);
      return;
    case 'triangle':
      polygon(ctx, [
        [cx, y],
        [x + w, y + h],
        [x, y + h],
      ]);
      return;
    case 'parallelogram': {
      const skew = w * 0.2;
      polygon(ctx, [
        [x + skew, y],
        [x + w, y],
        [x + w - skew, y + h],
        [x, y + h],
      ]);
      return;
    }
    case 'hexagon':
      polygon(ctx, [
        [x + w * 0.25, y],
        [x + w * 0.75, y],
        [x + w, cy],
        [x + w * 0.75, y + h],
        [x + w * 0.25, y + h],
        [x, cy],
      ]);
      return;
    case 'star': {
      const points: [number, number][] = [];
      for (let i = 0; i < 10; i += 1) {
        const angle = -PI / 2 + (i * PI) / 5;
        const k = i % 2 === 0 ? 1 : 0.42;
        points.push([cx + (Math.cos(angle) * w * k) / 2, cy + (Math.sin(angle) * h * k) / 2]);
      }
      polygon(ctx, points);
      return;
    }
    case 'cylinder': {
      const ry = Math.min(h * 0.18, 24);
      ctx.moveTo(x, y + ry);
      ctx.lineTo(x, y + h - ry);
      ctx.ellipse(cx, y + h - ry, w / 2, ry, 0, PI, 0, true);
      ctx.lineTo(x + w, y + ry);
      ctx.ellipse(cx, y + ry, w / 2, ry, 0, 0, PI, true);
      ctx.closePath();
      // the visible front rim of the lid
      ctx.moveTo(x, y + ry);
      ctx.ellipse(cx, y + ry, w / 2, ry, 0, PI, 0, true);
      return;
    }
    case 'arrow': {
      const head = Math.min(h * 0.9, w * 0.5);
      const shaft = h * 0.3;
      polygon(ctx, [
        [x, cy - shaft],
        [x + w - head, cy - shaft],
        [x + w - head, y],
        [x + w, cy],
        [x + w - head, y + h],
        [x + w - head, cy + shaft],
        [x, cy + shaft],
      ]);
      return;
    }
    case 'callout': {
      const body = h * 0.8;
      polygon(ctx, [
        [x, y],
        [x + w, y],
        [x + w, y + body],
        [x + w * 0.4, y + body],
        [x + w * 0.2, y + h],
        [x + w * 0.25, y + body],
        [x, y + body],
      ]);
      return;
    }
    case 'process':
      ctx.rect(x, y, w, h);
      ctx.moveTo(x + w * 0.1, y);
      ctx.lineTo(x + w * 0.1, y + h);
      ctx.moveTo(x + w * 0.9, y);
      ctx.lineTo(x + w * 0.9, y + h);
      return;
    case 'document': {
      const wave = h * 0.1;
      ctx.moveTo(x, y);
      ctx.lineTo(x + w, y);
      ctx.lineTo(x + w, y + h - wave);
      ctx.bezierCurveTo(
        x + w * 0.75,
        y + h - wave * 3,
        x + w * 0.75,
        y + h + wave,
        cx,
        y + h - wave,
      );
      ctx.bezierCurveTo(
        x + w * 0.25,
        y + h - wave * 3,
        x + w * 0.25,
        y + h + wave,
        x,
        y + h - wave,
      );
      ctx.closePath();
      return;
    }
    default:
      ctx.rect(x, y, w, h);
  }
}

function dashOf(style: Record<string, unknown>, sw: number): number[] {
  const dash = style['dash'];
  if (dash === 'dashed') return [sw * 4 + 4, sw * 3 + 2];
  if (dash === 'dotted') return [sw, sw * 2 + 2];
  if (Array.isArray(dash)) {
    const list = (dash as unknown[]).filter((n): n is number => typeof n === 'number' && n >= 0);
    return list;
  }
  return [];
}

interface Look {
  fill: string;
  stroke: string;
  sw: number;
  dash: number[];
}

function fillStroke(ctx: Ctx2D, look: Look): void {
  if (look.fill !== 'transparent') {
    ctx.fillStyle = look.fill;
    ctx.fill();
  }
  if (look.stroke !== 'transparent' && look.sw > 0) {
    ctx.strokeStyle = look.stroke;
    ctx.lineWidth = look.sw;
    ctx.setLineDash(look.dash);
    ctx.stroke();
    ctx.setLineDash([]);
  }
}

// ---------------------------------------------------------------- per type

function shapeKindOf(item: BoardItem): string {
  return str(item.s['shape'], 'rect');
}

// The one line a flat (zoomed out) item shows.
function flatTitle(item: BoardItem): string {
  switch (item.t) {
    case 'ref_card':
      return str(item.d['title'], str(item.d['ref'], ''));
    case 'frame':
    case 'card':
      return str(item.d['title'], item.text);
    case 'file':
      return str(item.d['name'], '');
    case 'embed':
      return str(item.d['title'], urlHost(str(item.d['url'], '')));
    case 'table':
      return normalizeCells(item.d['cells'])[0]?.[0] ?? '';
    default:
      return item.text;
  }
}

function paintFlat(
  ctx: Ctx2D,
  item: BoardItem,
  rect: WorldRect,
  scale: number,
  theme: Theme,
): void {
  const style = item.s;
  const defaults: Record<string, string> = {
    sticky: 'light_yellow',
    shape: 'surface',
    card: 'surface',
    ref_card: 'surface',
    frame: 'frame',
    image: 'sunken',
    file: 'sunken',
    embed: 'surface',
    table: 'surface',
    text: 'transparent',
  };
  const fill = resolveColor(
    theme,
    style['fill'],
    resolveColor(theme, defaults[item.t], 'transparent'),
  );
  const stroke = resolveColor(theme, style['stroke'], resolveColor(theme, 'line2'));
  ctx.beginPath();
  traceShape(ctx, item.t === 'shape' ? shapeKindOf(item) : 'rect', rect.x, rect.y, rect.w, rect.h);
  fillStroke(ctx, { fill, stroke, sw: item.t === 'text' ? 0 : 1 / scale, dash: [] });
  const title = flatTitle(item);
  if (title.trim() !== '') {
    const pad = Math.min(rect.w, rect.h) * 0.12;
    ctx.fillStyle = textColorOn(theme, style['fill'] ?? defaults[item.t]);
    ctx.globalAlpha *= 0.55;
    ctx.fillRect(
      rect.x + pad,
      rect.y + pad,
      Math.max(0, Math.min(rect.w - 2 * pad, rect.w * 0.6)),
      Math.min(rect.h / 3, 3 / scale),
    );
  }
}

function paintSticky(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  const fillToken = item.s['fill'] ?? 'light_yellow';
  const fill = resolveColor(theme, fillToken, resolveColor(theme, 'light_yellow'));
  ctx.beginPath();
  ctx.rect(rect.x, rect.y, rect.w, rect.h);
  fillStroke(ctx, { fill, stroke: 'transparent', sw: 0, dash: [] });
  clipRect(ctx, rect);
  const fs = num(item.s['fs'], 18);
  paintTextBlock(
    ctx,
    {
      text: item.text,
      x: rect.x,
      y: rect.y,
      w: rect.w,
      h: rect.h,
      padding: 14,
      fs,
      weight: '400',
      color: textColorOn(theme, fillToken),
      align: str(item.s['align'], 'center'),
      valign: str(item.s['valign'], 'middle'),
    },
    fontOf(theme, item.s, fs, '400'),
  );
}

function clipRect(ctx: Ctx2D, rect: WorldRect): void {
  ctx.beginPath();
  ctx.rect(rect.x, rect.y, rect.w, rect.h);
  ctx.clip();
}

function paintTextItem(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  const fillToken = item.s['fill'];
  const fill = resolveColor(theme, fillToken, 'transparent');
  if (fill !== 'transparent') {
    ctx.beginPath();
    ctx.rect(rect.x, rect.y, rect.w, rect.h);
    fillStroke(ctx, { fill, stroke: 'transparent', sw: 0, dash: [] });
  }
  const fs = num(item.s['fs'], 16);
  const color = item.s['color'] === undefined ? undefined : resolveColor(theme, item.s['color']);
  paintTextBlock(
    ctx,
    {
      text: item.text,
      x: rect.x,
      y: rect.y,
      w: rect.w,
      h: rect.h,
      padding: 4,
      fs,
      weight: '400',
      color: color ?? textColorOn(theme, fillToken),
      align: str(item.s['align'], 'left'),
      valign: str(item.s['valign'], 'top'),
    },
    fontOf(theme, item.s, fs, '400'),
  );
}

function paintShape(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  const sw = num(item.s['sw'], 1.5);
  const fillToken = item.s['fill'] ?? 'surface';
  ctx.beginPath();
  traceShape(ctx, shapeKindOf(item), rect.x, rect.y, rect.w, rect.h);
  fillStroke(ctx, {
    fill: resolveColor(theme, fillToken, resolveColor(theme, 'surface')),
    stroke: resolveColor(theme, item.s['stroke'], resolveColor(theme, 'muted')),
    sw,
    dash: dashOf(item.s, sw),
  });
  const fs = num(item.s['fs'], 16);
  const pad = Math.max(8, rect.w * 0.1);
  ctx.save();
  clipRect(ctx, rect);
  paintTextBlock(
    ctx,
    {
      text: item.text,
      x: rect.x,
      y: rect.y,
      w: rect.w,
      h: rect.h,
      padding: pad,
      fs,
      weight: '400',
      color: textColorOn(theme, fillToken),
      align: str(item.s['align'], 'center'),
      valign: str(item.s['valign'], 'middle'),
    },
    fontOf(theme, item.s, fs, '400'),
  );
  ctx.restore();
}

function cardLook(item: BoardItem, theme: Theme): Look {
  const sw = num(item.s['sw'], 1);
  return {
    fill: resolveColor(theme, item.s['fill'], resolveColor(theme, 'surface')),
    stroke: resolveColor(theme, item.s['stroke'], resolveColor(theme, 'line2')),
    sw,
    dash: dashOf(item.s, sw),
  };
}

function paintCard(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  ctx.beginPath();
  roundRectPath(ctx, rect.x, rect.y, rect.w, rect.h, 8);
  fillStroke(ctx, cardLook(item, theme));
  const title = str(item.d['title'], '');
  const body = item.text !== '' ? item.text : str(item.d['body'], '');
  const fs = num(item.s['fs'], 14);
  ctx.save();
  clipRect(ctx, rect);
  const ink = textColorOn(theme, item.s['fill']);
  const block = {
    x: rect.x,
    y: rect.y,
    w: rect.w,
    padding: 12,
    fs,
    align: str(item.s['align'], 'left'),
    valign: 'top',
  };
  ctx.font = fontOf(theme, item.s, fs, '600');
  const titleHeight =
    title === ''
      ? 0
      : Math.max(1, wrapText((s) => ctx.measureText(s).width, title, rect.w - 24).length) *
          fs *
          LINE_HEIGHT +
        4;
  if (title !== '') {
    paintTextBlock(
      ctx,
      { ...block, text: title, h: rect.h, weight: '600', color: ink },
      fontOf(theme, item.s, fs, '600'),
    );
  }
  if (body.trim() !== '') {
    paintTextBlock(
      ctx,
      {
        ...block,
        text: body,
        y: rect.y + titleHeight,
        h: Math.max(0, rect.h - titleHeight),
        weight: '400',
        color: title === '' ? ink : resolveColor(theme, 'muted'),
      },
      fontOf(theme, item.s, fs - 1, '400'),
    );
  }
  ctx.restore();
}

function paintRefCard(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  ctx.beginPath();
  roundRectPath(ctx, rect.x, rect.y, rect.w, rect.h, 8);
  fillStroke(ctx, cardLook(item, theme));
  const unavailable = item.d['unavailable'] === true;
  const ref = str(item.d['ref'], '');
  const title = unavailable ? 'Unavailable' : str(item.d['title'], ref);
  const muted = resolveColor(theme, 'muted');
  ctx.save();
  clipRect(ctx, rect);
  const common = { x: rect.x, y: rect.y, w: rect.w, h: rect.h, padding: 12, align: 'left' };
  if (!unavailable && ref !== '' && title !== ref) {
    paintTextBlock(
      ctx,
      { ...common, text: ref, fs: 12, weight: '400', color: muted, valign: 'top' },
      fontOf(theme, item.s, 12, '400'),
    );
  }
  paintTextBlock(
    ctx,
    {
      ...common,
      text: title,
      fs: 14,
      weight: '600',
      color: unavailable ? muted : textColorOn(theme, item.s['fill']),
      valign: 'middle',
    },
    fontOf(theme, item.s, 14, '600'),
  );
  ctx.restore();
}

function paintFrame(
  ctx: Ctx2D,
  item: BoardItem,
  rect: WorldRect,
  scale: number,
  theme: Theme,
): void {
  const fill = resolveColor(theme, item.s['fill'], resolveColor(theme, 'frame'));
  ctx.beginPath();
  ctx.rect(rect.x, rect.y, rect.w, rect.h);
  fillStroke(ctx, {
    fill,
    stroke: resolveColor(theme, item.s['stroke'], resolveColor(theme, 'frameLine')),
    sw: 1 / scale,
    dash: [],
  });
  const title = str(item.d['title'], '').split('\n')[0] ?? '';
  if (title.trim() === '') return;
  // The title bar sits above the frame and keeps its on-screen size at every zoom.
  const fs = 13 / scale;
  ctx.font = fontOf(theme, item.s, fs, '600');
  ctx.fillStyle = resolveColor(theme, 'muted');
  ctx.textAlign = 'left';
  ctx.textBaseline = 'bottom';
  ctx.fillText(title, rect.x, rect.y - 6 / scale, rect.w);
}

function paintPlaceholder(
  ctx: Ctx2D,
  rect: WorldRect,
  label: string,
  theme: Theme,
  look: Look,
): void {
  ctx.beginPath();
  roundRectPath(ctx, rect.x, rect.y, rect.w, rect.h, 6);
  fillStroke(ctx, look);
  paintTextBlock(
    ctx,
    {
      text: label,
      x: rect.x,
      y: rect.y,
      w: rect.w,
      h: rect.h,
      padding: 8,
      fs: 13,
      weight: '400',
      color: resolveColor(theme, 'muted'),
      align: 'center',
      valign: 'middle',
    },
    fontOf(theme, {}, 13, '400'),
  );
}

function paintImage(ctx: Ctx2D, item: BoardItem, rect: WorldRect, opts: PaintItemOptions): void {
  const theme = opts.theme;
  const fileId = str(item.d['file'], '');
  const image = fileId !== '' && opts.resolveImage ? opts.resolveImage(fileId) : undefined;
  if (image !== undefined && image !== null) {
    ctx.drawImage(image, rect.x, rect.y, rect.w, rect.h);
    return;
  }
  const alt = str(item.d['alt'], item.text);
  paintPlaceholder(ctx, rect, alt === '' ? 'Image' : alt, theme, {
    fill: resolveColor(theme, 'sunken'),
    stroke: resolveColor(theme, 'line2'),
    sw: 1,
    dash: [],
  });
}

/** A file size as people read it: `812 B`, `48.2 KB`, `3.1 MB`; empty for a missing size. */
export function formatFileSize(size: unknown): string {
  if (typeof size !== 'number' || !Number.isFinite(size) || size < 0) return '';
  if (size < 1024) return `${Math.round(size)} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
  if (size < 1024 * 1024 * 1024) return `${(size / (1024 * 1024)).toFixed(1)} MB`;
  return `${(size / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

function paintFile(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  ctx.beginPath();
  roundRectPath(ctx, rect.x, rect.y, rect.w, rect.h, 8);
  fillStroke(ctx, cardLook(item, theme));
  const name = str(item.d['name'], item.text === '' ? 'File' : item.text);
  const size = formatFileSize(item.d['size']);
  const muted = resolveColor(theme, 'muted');
  // The page icon: a sheet with a folded corner.
  const iconW = Math.min(24, rect.w / 4);
  const iconH = Math.min(30, rect.h - 20);
  const iconX = rect.x + 14;
  const iconY = rect.y + (rect.h - iconH) / 2;
  if (iconH > 4 && iconW > 4) {
    const fold = iconW * 0.35;
    ctx.beginPath();
    polygon(ctx, [
      [iconX, iconY],
      [iconX + iconW - fold, iconY],
      [iconX + iconW, iconY + fold],
      [iconX + iconW, iconY + iconH],
      [iconX, iconY + iconH],
    ]);
    fillStroke(ctx, { fill: 'transparent', stroke: muted, sw: 1.5, dash: [] });
  }
  const textX = iconX + iconW + 12;
  const textW = Math.max(1, rect.x + rect.w - textX);
  ctx.save();
  clipRect(ctx, rect);
  const ink = textColorOn(theme, item.s['fill']);
  const common = { x: textX, w: textW + 12, padding: 0, align: 'left' };
  paintTextBlock(
    ctx,
    {
      ...common,
      text: name,
      y: rect.y + (size === '' ? rect.h / 2 - 9 : rect.h / 2 - 20),
      h: 20,
      fs: 14,
      weight: '600',
      color: ink,
      valign: 'top',
    },
    fontOf(theme, item.s, 14, '600'),
  );
  if (size !== '') {
    paintTextBlock(
      ctx,
      {
        ...common,
        text: size,
        y: rect.y + rect.h / 2 + 2,
        h: 16,
        fs: 12,
        weight: '400',
        color: muted,
        valign: 'top',
      },
      fontOf(theme, item.s, 12, '400'),
    );
  }
  ctx.restore();
}

function paintEmbed(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  ctx.beginPath();
  roundRectPath(ctx, rect.x, rect.y, rect.w, rect.h, 8);
  fillStroke(ctx, cardLook(item, theme));
  const url = str(item.d['url'], '');
  const host = url === '' ? 'Embed' : urlHost(url);
  const title = str(item.d['title'], '');
  const description = str(item.d['description'], '');
  const site = str(item.d['site'], host);
  const muted = resolveColor(theme, 'muted');
  const ink = textColorOn(theme, item.s['fill']);
  ctx.save();
  clipRect(ctx, rect);
  const common = { x: rect.x, w: rect.w, padding: 14, align: 'left', valign: 'top' };
  if (title === '') {
    // No preview (an agent-created embed is never fetched): the host name only.
    paintTextBlock(
      ctx,
      {
        ...common,
        text: host,
        y: rect.y,
        h: rect.h,
        fs: 14,
        weight: '600',
        color: ink,
        valign: 'middle',
      },
      fontOf(theme, item.s, 14, '600'),
    );
    ctx.restore();
    return;
  }
  paintTextBlock(
    ctx,
    { ...common, text: site, y: rect.y, h: 24, fs: 12, weight: '400', color: muted },
    fontOf(theme, item.s, 12, '400'),
  );
  ctx.font = fontOf(theme, item.s, 14, '600');
  const titleLines = Math.min(
    2,
    Math.max(1, wrapText((text) => ctx.measureText(text).width, title, rect.w - 28).length),
  );
  const titleHeight = titleLines * 14 * LINE_HEIGHT;
  paintTextBlock(
    ctx,
    {
      ...common,
      text: title,
      y: rect.y + 22,
      h: titleHeight + 14,
      fs: 14,
      weight: '600',
      color: ink,
    },
    fontOf(theme, item.s, 14, '600'),
  );
  if (description !== '') {
    paintTextBlock(
      ctx,
      {
        ...common,
        text: description,
        y: rect.y + 22 + titleHeight + 4,
        h: Math.max(0, rect.h - 22 - titleHeight - 4),
        fs: 12,
        weight: '400',
        color: muted,
      },
      fontOf(theme, item.s, 12, '400'),
    );
  }
  ctx.restore();
}

function paintStroke(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  const points = strokeLocalPoints(item, { w: rect.w, h: rect.h });
  const first = points[0];
  if (!first) return;
  const color = resolveColor(theme, item.s['color'], resolveColor(theme, 'ink'));
  const width = strokeWidth(item.s);
  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineWidth = width;
  ctx.lineCap = 'round';
  ctx.lineJoin = 'round';
  ctx.setLineDash([]);
  ctx.beginPath();
  if (points.length === 1) {
    // A press without a move is a dot.
    ctx.arc(rect.x + first.x, rect.y + first.y, width / 2, 0, 2 * PI);
    ctx.fill();
    return;
  }
  ctx.moveTo(rect.x + first.x, rect.y + first.y);
  for (const point of points.slice(1)) ctx.lineTo(rect.x + point.x, rect.y + point.y);
  ctx.stroke();
}

function paintTable(ctx: Ctx2D, item: BoardItem, rect: WorldRect, theme: Theme): void {
  const cells = normalizeCells(item.d['cells']);
  const rows = cells.length;
  const cols = cells[0]?.length ?? 1;
  // Column widths are relative weights, so a resize (which writes only `g`) scales the columns.
  const weights = fitWidths(item.d['widths'], cols, DEFAULT_COL_WIDTH);
  const total = weights.reduce((sum, w) => sum + w, 0) || 1;
  const xs: number[] = [rect.x];
  for (const weight of weights) xs.push((xs[xs.length - 1] ?? rect.x) + (weight / total) * rect.w);
  const rowH = rect.h / rows;
  const line = resolveColor(theme, item.s['border'], resolveColor(theme, 'line2'));
  const header = item.s['header'] !== false;
  ctx.beginPath();
  ctx.rect(rect.x, rect.y, rect.w, rect.h);
  fillStroke(ctx, {
    fill: resolveColor(theme, item.s['fill'], resolveColor(theme, 'surface')),
    stroke: 'transparent',
    sw: 0,
    dash: [],
  });
  if (header) {
    ctx.beginPath();
    ctx.rect(rect.x, rect.y, rect.w, rowH);
    fillStroke(ctx, {
      fill: resolveColor(theme, 'sunken'),
      stroke: 'transparent',
      sw: 0,
      dash: [],
    });
  }
  // Grid lines, then the outer border.
  ctx.beginPath();
  for (let row = 1; row < rows; row += 1) {
    ctx.moveTo(rect.x, rect.y + row * rowH);
    ctx.lineTo(rect.x + rect.w, rect.y + row * rowH);
  }
  for (let col = 1; col < cols; col += 1) {
    const x = xs[col] ?? rect.x;
    ctx.moveTo(x, rect.y);
    ctx.lineTo(x, rect.y + rect.h);
  }
  ctx.strokeStyle = line;
  ctx.lineWidth = 1;
  ctx.setLineDash([]);
  ctx.stroke();
  ctx.beginPath();
  ctx.rect(rect.x, rect.y, rect.w, rect.h);
  ctx.strokeStyle = line;
  ctx.lineWidth = 1;
  ctx.stroke();
  const fs = num(item.s['fs'], 13);
  const ink = textColorOn(theme, item.s['fill']);
  cells.forEach((cellRow, row) => {
    cellRow.forEach((text, col) => {
      if (text === '') return;
      const cell: WorldRect = {
        x: xs[col] ?? rect.x,
        y: rect.y + row * rowH,
        w: (xs[col + 1] ?? rect.x + rect.w) - (xs[col] ?? rect.x),
        h: rowH,
        r: 0,
      };
      const bold = header && row === 0;
      ctx.save();
      clipRect(ctx, cell);
      paintTextBlock(
        ctx,
        {
          text,
          x: cell.x,
          y: cell.y,
          w: cell.w,
          h: cell.h,
          padding: 6,
          fs,
          weight: bold ? '600' : '400',
          color: ink,
          align: 'left',
          valign: 'middle',
        },
        fontOf(theme, item.s, fs, bold ? '600' : '400'),
      );
      ctx.restore();
    });
  });
}

/**
 * Paints one item (not a connector) with its rotation about its centre. The context is expected to
 * carry the viewport transform already: coordinates are world units and `scale` is the zoom (used
 * for hairlines and the frame title). Every kind has a painter; an unknown one shows a labelled
 * placeholder. With `opts.lod` the item is a flat shape with a title line (a stroke stays a line).
 */
export function paintItem(
  ctx: Ctx2D,
  item: BoardItem,
  scale: number,
  opts: PaintItemOptions,
): void {
  if (item.t === 'connector') return;
  const rect = worldRectOf(item, opts);
  const theme = opts.theme;
  ctx.save();
  const opacity = num(item.s['opacity'], 1);
  if (opacity < 1) ctx.globalAlpha = Math.max(0, opacity);
  if (rect.r % 360 !== 0) {
    ctx.translate(rect.x + rect.w / 2, rect.y + rect.h / 2);
    ctx.rotate((rect.r * PI) / 180);
    ctx.translate(-(rect.x + rect.w / 2), -(rect.y + rect.h / 2));
  }
  if (opts.lod === true && item.t !== 'stroke') {
    paintFlat(ctx, item, rect, scale, theme);
  } else {
    switch (item.t) {
      case 'sticky':
        paintSticky(ctx, item, rect, theme);
        break;
      case 'text':
        paintTextItem(ctx, item, rect, theme);
        break;
      case 'shape':
        paintShape(ctx, item, rect, theme);
        break;
      case 'card':
        paintCard(ctx, item, rect, theme);
        break;
      case 'ref_card':
        paintRefCard(ctx, item, rect, theme);
        break;
      case 'frame':
        paintFrame(ctx, item, rect, scale, theme);
        break;
      case 'image':
        paintImage(ctx, item, rect, opts);
        break;
      case 'file':
        paintFile(ctx, item, rect, theme);
        break;
      case 'embed':
        paintEmbed(ctx, item, rect, theme);
        break;
      case 'table':
        paintTable(ctx, item, rect, theme);
        break;
      case 'stroke':
        paintStroke(ctx, item, rect, theme);
        break;
      default:
        paintPlaceholder(ctx, rect, item.t, theme, {
          fill: resolveColor(theme, 'sunken'),
          stroke: resolveColor(theme, 'line2'),
          sw: 1,
          dash: [],
        });
    }
  }
  ctx.restore();
}
