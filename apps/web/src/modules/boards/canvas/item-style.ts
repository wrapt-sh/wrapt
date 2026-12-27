import {
  isLiteralColor,
  LIGHT_THEME,
  STICKY_COLORS,
  STICKY_NAMES,
  textColorOn,
  type BoardItem,
} from '@wrapt/board-engine';

/*
 * How an item's style becomes CSS. The engine stores colours as tokens (`light_yellow`, `surface`,
 * `muted`) or literals; the painter resolves tokens against a fixed hex theme for the canvas, and
 * the DOM resolves them against the app's CSS variables, so a board follows light and dark mode
 * without a repaint. The sixteen sticky names are the engine's (Miro's names): their colour is the
 * same in both themes, as in the mockup.
 */

/** The theme tokens the engine's styles use, as the app's CSS variables. */
const TOKEN_VARS: Readonly<Record<string, string>> = {
  ink: 'var(--fg)',
  muted: 'var(--fg-2)',
  subtle: 'var(--fg-3)',
  line: 'var(--line)',
  line2: 'var(--line-2)',
  surface: 'var(--surface)',
  sunken: 'var(--sunken)',
  bg: 'var(--bg)',
  accent: 'var(--accent)',
  accentSoft: 'var(--accent-soft)',
  good: 'var(--good)',
  warn: 'var(--warn)',
  bad: 'var(--bad)',
  frame: 'var(--sunken)',
  frameLine: 'var(--line-2)',
};

/** The sticky colour names, in the engine's order (the style toolbar's palette is built from it). */
export const STICKY_PALETTE: readonly string[] = STICKY_NAMES;

/** A style token as a CSS colour: sticky name, literal, theme token, else `fallback`. */
export function cssColor(token: unknown, fallback: string): string {
  if (typeof token !== 'string' || token === '') return fallback;
  if (token === 'none') return 'transparent';
  if (Object.hasOwn(STICKY_COLORS, token)) return STICKY_COLORS[token] ?? fallback;
  if (isLiteralColor(token)) return token;
  return Object.hasOwn(TOKEN_VARS, token) ? (TOKEN_VARS[token] ?? fallback) : fallback;
}

export const DEFAULT_STICKY = 'light_yellow';

/** The sticky's background, and the ink that reads on it (white on the six dark colours). */
export function stickyColors(item: BoardItem): { background: string; color: string } {
  const fill = typeof item.s['fill'] === 'string' ? item.s['fill'] : DEFAULT_STICKY;
  return {
    background: cssColor(fill, STICKY_COLORS[DEFAULT_STICKY] ?? ''),
    color: textColorOn(LIGHT_THEME, fill),
  };
}

export function numberStyle(item: BoardItem, key: string, fallback: number): number {
  const value = item.s[key];
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : fallback;
}

export function stringStyle(item: BoardItem, key: string, fallback: string): string {
  const value = item.s[key];
  return typeof value === 'string' && value !== '' ? value : fallback;
}

export function stringData(item: BoardItem, key: string): string {
  const value = item.d[key];
  return typeof value === 'string' ? value : '';
}

const TEXT_ALIGN: Readonly<Record<string, 'left' | 'center' | 'right'>> = {
  left: 'left',
  center: 'center',
  right: 'right',
};

/** `s.align` as CSS (`left` when unset or unknown). */
export function textAlign(item: BoardItem, fallback: 'left' | 'center' | 'right' = 'left') {
  return TEXT_ALIGN[stringStyle(item, 'align', fallback)] ?? fallback;
}

/** The shape kinds drawn with border and radius; the others are drawn with a clip. */
export type ShapeKind =
  | 'rect'
  | 'roundrect'
  | 'pill'
  | 'ellipse'
  | 'diamond'
  | 'triangle'
  | 'parallelogram'
  | 'hexagon'
  | 'star'
  | 'cylinder'
  | 'arrow'
  | 'callout'
  | 'process'
  | 'document';

/** The engine's kind names mapped to what the DOM draws (unknown kinds are rectangles). */
export function shapeKind(item: BoardItem): ShapeKind {
  switch (stringStyle(item, 'shape', 'rect')) {
    case 'roundrect':
      return 'roundrect';
    case 'pill':
    case 'terminator':
      return 'pill';
    case 'ellipse':
      return 'ellipse';
    case 'diamond':
    case 'decision':
      return 'diamond';
    case 'triangle':
      return 'triangle';
    case 'parallelogram':
      return 'parallelogram';
    case 'hexagon':
      return 'hexagon';
    case 'star':
      return 'star';
    case 'cylinder':
      return 'cylinder';
    case 'arrow':
      return 'arrow';
    case 'callout':
      return 'callout';
    case 'process':
      return 'process';
    case 'document':
      return 'document';
    default:
      return 'rect';
  }
}

/** The clip of the shapes a border cannot draw. */
export const SHAPE_CLIPS: Readonly<Partial<Record<ShapeKind, string>>> = {
  triangle: 'polygon(50% 0, 100% 100%, 0 100%)',
  parallelogram: 'polygon(20% 0, 100% 0, 80% 100%, 0 100%)',
};
