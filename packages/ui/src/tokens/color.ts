/** An sRGB colour: r, g, b in 0..1 (gamma-encoded), a in 0..1. */
export interface Color {
  r: number;
  g: number;
  b: number;
  a: number;
}

const clamp01 = (n: number): number => Math.min(1, Math.max(0, n));

function parseAlpha(raw: string | undefined): number {
  if (raw === undefined) return 1;
  const t = raw.trim();
  return clamp01(t.endsWith('%') ? parseFloat(t) / 100 : parseFloat(t));
}

function parseHex(value: string): Color | undefined {
  const m = /^#([0-9a-f]{3,8})$/i.exec(value);
  const hex = m?.[1];
  if (hex === undefined) return undefined;
  let full: string;
  if (hex.length === 3 || hex.length === 4) {
    full = hex
      .split('')
      .map((c) => c + c)
      .join('');
  } else if (hex.length === 6 || hex.length === 8) {
    full = hex;
  } else {
    return undefined;
  }
  const n = (i: number): number => parseInt(full.slice(i, i + 2), 16) / 255;
  return { r: n(0), g: n(2), b: n(4), a: full.length === 8 ? n(6) : 1 };
}

/** Splits the inside of a colour function on commas, spaces and a `/` alpha separator. */
function splitArgs(inner: string): { parts: string[]; alpha: string | undefined } {
  const [main = '', alpha] = inner.split('/');
  const parts = main
    .trim()
    .split(/[\s,]+/)
    .filter((p) => p !== '');
  if (alpha !== undefined) return { parts, alpha };
  // legacy comma syntax: rgba(r, g, b, a)
  if (parts.length === 4) return { parts: parts.slice(0, 3), alpha: parts[3] };
  return { parts, alpha: undefined };
}

function parseRgb(value: string): Color | undefined {
  const m = /^rgba?\((.*)\)$/i.exec(value);
  if (m?.[1] === undefined) return undefined;
  const { parts, alpha } = splitArgs(m[1]);
  if (parts.length !== 3) return undefined;
  const [r, g, b] = parts.map((p) =>
    p.endsWith('%') ? clamp01(parseFloat(p) / 100) : clamp01(parseFloat(p) / 255),
  ) as [number, number, number];
  return { r, g, b, a: parseAlpha(alpha) };
}

const encode = (linear: number): number => {
  const c = clamp01(linear);
  return c <= 0.0031308 ? 12.92 * c : 1.055 * Math.pow(c, 1 / 2.4) - 0.055;
};

function parseOklch(value: string): Color | undefined {
  const m = /^oklch\((.*)\)$/i.exec(value);
  if (m?.[1] === undefined) return undefined;
  const { parts, alpha } = splitArgs(m[1]);
  if (parts.length !== 3) return undefined;
  const [lRaw = '', cRaw = '', hRaw = ''] = parts;
  const L = lRaw.endsWith('%') ? parseFloat(lRaw) / 100 : parseFloat(lRaw);
  const C = cRaw.endsWith('%') ? (parseFloat(cRaw) / 100) * 0.4 : parseFloat(cRaw);
  const h = (parseFloat(hRaw) * Math.PI) / 180;
  if ([L, C, h].some(Number.isNaN)) return undefined;
  const a = C * Math.cos(h);
  const b = C * Math.sin(h);
  const l = Math.pow(L + 0.3963377774 * a + 0.2158037573 * b, 3);
  const mm = Math.pow(L - 0.1055613458 * a - 0.0638541728 * b, 3);
  const s = Math.pow(L - 0.0894841775 * a - 1.291485548 * b, 3);
  return {
    r: encode(4.0767416621 * l - 3.3077115913 * mm + 0.2309699292 * s),
    g: encode(-1.2684380046 * l + 2.6097574011 * mm - 0.3413193965 * s),
    b: encode(-0.0041960863 * l - 0.7034186147 * mm + 1.707614701 * s),
    a: parseAlpha(alpha),
  };
}

/** Parses `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `rgba()` and `oklch()`. Throws otherwise. */
export function parseColor(value: string): Color {
  const v = value.trim();
  const color = parseHex(v) ?? parseRgb(v) ?? parseOklch(v);
  if (color === undefined) throw new Error(`Unsupported colour value: ${value}`);
  return color;
}

export function isTranslucent(color: Color): boolean {
  return color.a < 1;
}

export function toHex(color: Color): string {
  const h = (n: number): string =>
    Math.round(clamp01(n) * 255)
      .toString(16)
      .padStart(2, '0');
  return `#${h(color.r)}${h(color.g)}${h(color.b)}`;
}

const linearize = (c: number): number => {
  const v = clamp01(c);
  return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
};

/** WCAG 2.x relative luminance. */
export function relativeLuminance(color: Color): number {
  return 0.2126 * linearize(color.r) + 0.7152 * linearize(color.g) + 0.0722 * linearize(color.b);
}

/** WCAG contrast ratio, 1..21. Both colours must be opaque. */
export function contrastRatio(fg: Color, bg: Color): number {
  if (isTranslucent(fg) || isTranslucent(bg)) {
    throw new Error('Contrast needs opaque colours; a translucent colour cannot be a pair member');
  }
  const a = relativeLuminance(fg);
  const b = relativeLuminance(bg);
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}
