/**
 * The sixteen sticky colour names (the Miro names, so imported colours map one to one, ADR-0102)
 * with the hex values of the design.
 */
export const STICKY_COLORS: Readonly<Record<string, string>> = {
  gray: '#e3e4e8', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  light_yellow: '#fdf3a7', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  yellow: '#f6cf40', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  orange: '#f9a35c', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  light_green: '#d2f1a3', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  green: '#93d35a', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  dark_green: '#2fae90', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  cyan: '#5fd3da', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  light_pink: '#f7cde0', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  pink: '#f27fb0', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  violet: '#c996e4', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  red: '#ee7585', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  light_blue: '#b4d4f6', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  blue: '#6fb4f2', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  dark_blue: '#5679d8', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  black: '#3a3c43', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
};

export const STICKY_NAMES: readonly string[] = Object.keys(STICKY_COLORS);

/** The sticky colours that take white text. */
export const STICKY_WHITE_TEXT: ReadonlySet<string> = new Set([
  'dark_green',
  'dark_blue',
  'black',
  'red',
  'violet',
  'pink',
]);

/**
 * The colours of one theme. The tokens used by item styles (`ink`, `muted`, `line`, `surface`,
 * `accent`, ...) resolve through `tokens`; the values are the variables of `packages/ui/src/tokens.css`
 * (`--fg`, `--fg-2`, `--line-2`, `--surface`, `--accent`, ...), light and dark.
 */
export interface Theme {
  name: 'light' | 'dark';
  tokens: Readonly<Record<string, string>>;
  /** The page behind the board. */
  background: string;
  /** Used for a token that is neither a theme token, a sticky name nor a colour. */
  fallback: string;
  fontFamily: string;
}

const FONT = "Inter, ui-sans-serif, system-ui, -apple-system, 'Segoe UI', sans-serif";

export const LIGHT_THEME: Theme = {
  name: 'light',
  background: '#ffffff', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  fallback: '#5f5f5c', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  fontFamily: FONT,
  tokens: {
    ink: '#1a1a19', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    muted: '#5f5f5c', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    subtle: '#6d6d6a', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    line: '#e8e8e6', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    line2: '#d9d9d6', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    surface: '#ffffff', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    sunken: '#f5f5f4', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    bg: '#ffffff', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    accent: '#1a1a19', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    accentSoft: '#efefed', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    good: '#4cb782', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    warn: '#f2c94c', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    bad: '#eb5757', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    // Frames: a sunken panel with a hairline border; their title uses `muted`.
    frame: '#f5f5f4', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    frameLine: '#d9d9d6', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  },
};

export const DARK_THEME: Theme = {
  name: 'dark',
  background: '#1b1b1b', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  fallback: '#a8a8a4', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  fontFamily: FONT,
  tokens: {
    ink: '#ececea', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    muted: '#a8a8a4', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    subtle: '#8c8c88', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    line: '#2a2a2a', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    line2: '#383838', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    surface: '#202020', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    sunken: '#161616', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    bg: '#1b1b1b', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    accent: '#ececea', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    accentSoft: '#2a2a2a', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    good: '#4cb782', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    warn: '#f2c94c', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    bad: '#f07272', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    frame: '#161616', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
    frameLine: '#383838', // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  },
};

function own(record: Readonly<Record<string, string>>, key: string): string | undefined {
  return Object.hasOwn(record, key) ? record[key] : undefined;
}

const COLOR_FUNCTION = /^(rgb|rgba|hsl|hsla|oklch)\(/i;
const HEX = /^#(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;

/** Whether the string is a literal colour (hex, rgb(), hsl(), oklch() or `transparent`). */
export function isLiteralColor(value: string): boolean {
  return HEX.test(value) || COLOR_FUNCTION.test(value) || value === 'transparent';
}

/**
 * Resolves a style token to a CSS colour: a literal colour passes through, a sticky name maps to
 * its design hex, a theme token to the theme value, and anything else (including a non-string)
 * falls back to `fallback` (the theme's fallback colour when omitted).
 */
export function resolveColor(theme: Theme, token: unknown, fallback?: string): string {
  const other = fallback ?? theme.fallback;
  if (typeof token !== 'string' || token === '') return other;
  if (token === 'none') return 'transparent';
  if (isLiteralColor(token)) return token;
  return own(STICKY_COLORS, token) ?? own(theme.tokens, token) ?? other;
}

/** Whether a hex colour is dark (relative luminance under one half); false for other colours. */
export function isDarkColor(color: string): boolean {
  const match = /^#([0-9a-f]{3}|[0-9a-f]{6})/i.exec(color);
  const digits = match?.[1];
  if (!digits) return false;
  const full =
    digits.length === 3
      ? digits
          .split('')
          .map((c) => c + c)
          .join('')
      : digits;
  const r = parseInt(full.slice(0, 2), 16);
  const g = parseInt(full.slice(2, 4), 16);
  const b = parseInt(full.slice(4, 6), 16);
  return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255 < 0.5;
}

/**
 * The text colour for a fill token: white on the dark sticky names and on dark literal fills,
 * otherwise the theme's `ink`.
 */
export function textColorOn(theme: Theme, fillToken: unknown): string {
  const ink = theme.tokens['ink'] ?? theme.fallback;
  if (typeof fillToken !== 'string') return ink;
  if (Object.hasOwn(STICKY_COLORS, fillToken))
    return STICKY_WHITE_TEXT.has(fillToken) ? '#ffffff' : '#1b1c1f'; // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  if (isLiteralColor(fillToken) && isDarkColor(fillToken)) return '#ffffff'; // color-check-ignore: Canvas 2D takes literal colours; values mirror the design
  return ink;
}
