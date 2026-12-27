/** Parsed declarations of `tokens.css`, by block. Only `--*` custom properties are in the maps. */
export interface TokenBlocks {
  /** `:root` (light theme and every theme-independent token). */
  root: Record<string, string>;
  /** `@media (prefers-color-scheme: dark) { :root:not([data-theme="light"]) { … } }` */
  darkMedia: Record<string, string>;
  /** `:root[data-theme="dark"] { … }` */
  darkForced: Record<string, string>;
  /** `@media (prefers-reduced-motion: reduce) { :root { … } }` */
  reducedMotion: Record<string, string>;
  darkMediaColorScheme: string | undefined;
  darkForcedColorScheme: string | undefined;
}

export type ThemeName = 'light' | 'dark';

function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

/** Index of the `}` that closes the `{` at `open`. */
function matchBrace(css: string, open: number): number {
  let depth = 0;
  for (let i = open; i < css.length; i += 1) {
    if (css[i] === '{') depth += 1;
    else if (css[i] === '}') {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  throw new Error('Unbalanced braces in CSS');
}

interface Rule {
  selector: string;
  body: string;
}

function topLevelRules(css: string): Rule[] {
  const rules: Rule[] = [];
  let i = 0;
  while (i < css.length) {
    const open = css.indexOf('{', i);
    if (open === -1) break;
    const close = matchBrace(css, open);
    rules.push({
      selector: css.slice(i, open).trim().replace(/\s+/g, ' ').replace(/'/g, '"'),
      body: css.slice(open + 1, close),
    });
    i = close + 1;
  }
  return rules;
}

/** Splits `a: b; c: d(e; f)` into declarations, respecting parentheses and quotes. */
function declarations(body: string): [string, string][] {
  const out: [string, string][] = [];
  let depth = 0;
  let quote = '';
  let start = 0;
  const push = (end: number): void => {
    const text = body.slice(start, end).trim();
    const colon = text.indexOf(':');
    if (text !== '' && colon > 0) {
      out.push([
        text.slice(0, colon).trim(),
        text
          .slice(colon + 1)
          .trim()
          .replace(/\s+/g, ' '),
      ]);
    }
  };
  for (let i = 0; i < body.length; i += 1) {
    const ch = body[i];
    if (quote !== '') {
      if (ch === quote) quote = '';
    } else if (ch === '"' || ch === "'") quote = ch;
    else if (ch === '(') depth += 1;
    else if (ch === ')') depth -= 1;
    else if (ch === ';' && depth === 0) {
      push(i);
      start = i + 1;
    }
  }
  push(body.length);
  return out;
}

function customProps(body: string): {
  tokens: Record<string, string>;
  colorScheme: string | undefined;
} {
  const tokens: Record<string, string> = {};
  let colorScheme: string | undefined;
  for (const [name, value] of declarations(body)) {
    if (name.startsWith('--')) tokens[name] = value;
    else if (name === 'color-scheme') colorScheme = value;
  }
  return { tokens, colorScheme };
}

const DARK_MEDIA = /^@media \(prefers-color-scheme: ?dark\)$/;
const REDUCED_MEDIA = /^@media \(prefers-reduced-motion: ?reduce\)$/;
const ROOT = ':root';
const ROOT_NOT_LIGHT = ':root:not([data-theme="light"])';
const ROOT_DARK = ':root[data-theme="dark"]';

/** Parses the four block kinds of `tokens.css`. Later declarations of a property win. */
export function parseTokenBlocks(css: string): TokenBlocks {
  const result: TokenBlocks = {
    root: {},
    darkMedia: {},
    darkForced: {},
    reducedMotion: {},
    darkMediaColorScheme: undefined,
    darkForcedColorScheme: undefined,
  };
  for (const rule of topLevelRules(stripComments(css))) {
    if (rule.selector === ROOT) {
      Object.assign(result.root, customProps(rule.body).tokens);
    } else if (rule.selector === ROOT_DARK) {
      const { tokens, colorScheme } = customProps(rule.body);
      Object.assign(result.darkForced, tokens);
      result.darkForcedColorScheme = colorScheme ?? result.darkForcedColorScheme;
    } else if (DARK_MEDIA.test(rule.selector)) {
      for (const inner of topLevelRules(rule.body)) {
        if (inner.selector !== ROOT_NOT_LIGHT)
          throw new Error(`Unexpected selector in dark media: ${inner.selector}`);
        const { tokens, colorScheme } = customProps(inner.body);
        Object.assign(result.darkMedia, tokens);
        result.darkMediaColorScheme = colorScheme ?? result.darkMediaColorScheme;
      }
    } else if (REDUCED_MEDIA.test(rule.selector)) {
      for (const inner of topLevelRules(rule.body)) {
        if (inner.selector !== ROOT)
          throw new Error(`Unexpected selector in reduced-motion media: ${inner.selector}`);
        Object.assign(result.reducedMotion, customProps(inner.body).tokens);
      }
    } else {
      throw new Error(`Unexpected rule in tokens.css: ${rule.selector}`);
    }
  }
  return result;
}

/** Replaces every `var(--x)` (and `var(--x, fallback)`) using `map`. Throws on unknown names and cycles. */
export function resolveVars(
  value: string,
  map: Record<string, string>,
  trail: string[] = [],
): string {
  let out = value;
  const re = /var\(\s*(--[\w-]+)\s*(?:,\s*([^()]*))?\)/;
  for (let m = re.exec(out); m !== null; m = re.exec(out)) {
    const name = m[1] as string;
    const fallback = m[2];
    if (trail.includes(name)) throw new Error(`var() cycle: ${[...trail, name].join(' -> ')}`);
    const target = map[name];
    let replacement: string;
    if (target !== undefined) replacement = resolveVars(target, map, [...trail, name]);
    else if (fallback !== undefined) replacement = fallback.trim();
    else throw new Error(`Unknown token ${name} in var()`);
    out = out.slice(0, m.index) + replacement + out.slice(m.index + m[0].length);
  }
  return out;
}

/** The theme's token map: light is `:root`; dark is `:root` overlaid with the dark block. Values are resolved. */
export function resolveTheme(blocks: TokenBlocks, theme: ThemeName): Record<string, string> {
  const merged = theme === 'light' ? { ...blocks.root } : { ...blocks.root, ...blocks.darkForced };
  const resolved: Record<string, string> = {};
  for (const [name, value] of Object.entries(merged))
    resolved[name] = resolveVars(value, merged, [name]);
  return resolved;
}
