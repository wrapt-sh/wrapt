// Colour-literal check (ADR-0022, ADR-0025): no colour value may live outside tokens.css.
// Usage: node scripts/check-colors.ts [--root <repo root>]   (scans apps/ and packages/)
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

export type RuleName =
  | 'hex'
  | 'color-function'
  | 'css-named-colour'
  | 'arbitrary-colour'
  | 'colour-key'
  | 'ignore-reason';

export interface Finding {
  line: number;
  col: number;
  rule: RuleName;
  text: string;
}

export interface CheckResult {
  findings: Finding[];
  /** Lines skipped because they carry an ignore comment with a reason. */
  ignoredLines: number;
}

// ---------------------------------------------------------------------------------------------
// What is scanned
// ---------------------------------------------------------------------------------------------

const EXTENSIONS = ['.ts', '.tsx', '.js', '.jsx', '.mjs', '.cjs', '.css', '.html', '.mdx'];
const SKIPPED_DIRS = new Set([
  'node_modules',
  'dist',
  'storybook-static',
  'coverage',
  'reports',
  'fixtures',
  // Playwright's git-ignored output (apps/web): its HTML report carries its own colours.
  'playwright-report',
  'playwright-report-setup',
  'test-results',
  // Other git-ignored builds of apps/web: the visual suite's (`visual:build`), the build without
  // plugins (`build:core`), and those of the plugins (`visual:build:plugins`).
  'dist-visual',
  'dist-core',
  'dist-visual-core',
  'dist-visual-plugins',
  'dist-plugins',
]);
/**
 * Git-ignored build output in places whose last name is also a source folder's: the desktop app's
 * bundled setup screens (apps/web `build:app`) and the desktop crate's own target.
 */
const SKIPPED_PATHS = ['apps/desktop/shell-ui/setup', 'apps/desktop/src-tauri/target'];
/**
 * The files that may hold colour values: the tokens, and the desktop shell's copy of the tokens its
 * plain pages use (no bundler there; a desktop test keeps each value equal to tokens.css).
 */
const TOKENS_FILES = new Set(['packages/ui/src/tokens.css', 'apps/desktop/shell-ui/tokens.css']);

/** Whether a repository-relative path (any separator) is checked. */
export function shouldScan(path: string): boolean {
  const parts = path.split(/[\\/]/);
  const name = parts[parts.length - 1] ?? '';
  if (!EXTENSIONS.some((e) => name.endsWith(e))) return false;
  if (parts.slice(0, -1).some((p) => SKIPPED_DIRS.has(p))) return false;
  if (/\.test\.[^.]+$/.test(name)) return false;
  if (TOKENS_FILES.has(parts.join('/'))) return false;
  if (SKIPPED_PATHS.some((p) => parts.join('/').startsWith(`${p}/`))) return false;
  return true;
}

// ---------------------------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------------------------

/** The 148 CSS named colours. `transparent`, `currentColor` and the CSS-wide keywords are always allowed. */
const NAMED_COLOURS = new Set(
  (
    'aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue blueviolet brown ' +
    'burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan darkblue darkcyan ' +
    'darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid ' +
    'darkred darksalmon darkseagreen darkslateblue darkslategray darkslategrey darkturquoise darkviolet ' +
    'deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro ' +
    'ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki ' +
    'lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow ' +
    'lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray ' +
    'lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon mediumaquamarine ' +
    'mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue mediumspringgreen mediumturquoise ' +
    'mediumvioletred midnightblue mintcream mistyrose moccasin navajowhite navy oldlace olive olivedrab ' +
    'orange orangered orchid palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru ' +
    'pink plum powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown ' +
    'seagreen seashell sienna silver skyblue slateblue slategray slategrey snow springgreen steelblue tan ' +
    'teal thistle tomato turquoise violet wheat white whitesmoke yellow yellowgreen'
  ).split(' '),
);

const COLOUR_FUNCTIONS = [
  'rgb',
  'rgba',
  'hsl',
  'hsla',
  'hwb',
  'lab',
  'lch',
  'oklab',
  'oklch',
  'color',
];

/** Words allowed inside `color-mix(...)` besides var(), numbers and percentages. */
const COLOR_MIX_WORDS = new Set([
  'in',
  'srgb',
  'srgb-linear',
  'display-p3',
  'a98-rgb',
  'prophoto-rgb',
  'rec2020',
  'lab',
  'oklab',
  'xyz',
  'xyz-d50',
  'xyz-d65',
  'hsl',
  'hwb',
  'lch',
  'oklch',
  'shorter',
  'longer',
  'increasing',
  'decreasing',
  'var',
  'hue',
  'transparent',
  'currentcolor',
  'inherit',
  'initial',
  'unset',
  'revert',
  'none',
]);

/** CSS properties whose values are not colours even if a word looks like a colour name. */
const CSS_SKIPPED_PROPS = new Set([
  'font-family',
  'font',
  'content',
  'animation',
  'animation-name',
  'will-change',
  'transition-property',
  'grid-area',
  'grid-template-areas',
  'container-name',
  'view-transition-name',
  'quotes',
  'src',
  'counter-reset',
  'counter-increment',
  'unicode-range',
  'composes',
]);

/** Utilities (Tailwind prefixes) whose arbitrary values are colours. */
const COLOURISH_UTILITIES = new Set([
  'bg',
  'text',
  'border',
  'border-x',
  'border-y',
  'border-t',
  'border-b',
  'border-l',
  'border-r',
  'border-s',
  'border-e',
  'fill',
  'stroke',
  'ring',
  'ring-offset',
  'inset-ring',
  'outline',
  'shadow',
  'inset-shadow',
  'drop-shadow',
  'accent',
  'caret',
  'decoration',
  'divide',
  'from',
  'via',
  'to',
  'placeholder',
  'stop',
  'flood',
  'lighting',
]);

/** Keys (camelCase and kebab-case) whose value is, or contains, a colour. */
const COLOUR_KEY =
  '(?:color|background|backgroundColor|border\\w*|' +
  'outline|outlineColor|boxShadow|textShadow|fill|stroke|stopColor|floodColor|lightingColor|caretColor|' +
  'accentColor|textDecorationColor|columnRuleColor|' +
  'background|background-color|border(?:-(?:top|right|bottom|left|inline|block))?(?:-color)?|' +
  'outline-color|box-shadow|text-shadow|stop-color|flood-color|lighting-color|caret-color|accent-color|' +
  'text-decoration-color)';

// ---------------------------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------------------------

type Kind = 'ts' | 'css' | 'html';

function kindOf(file: string): Kind {
  if (file.endsWith('.css')) return 'css';
  if (file.endsWith('.html') || file.endsWith('.mdx')) return 'html';
  return 'ts';
}

const blank = (s: string): string => s.replace(/[^\n]/g, ' ');

/** Blanks (keeps length and newlines) every match of `re` in `text`. */
function blankMatches(text: string, re: RegExp): string {
  return text.replace(re, (m) => blank(m));
}

/** Replaces the inside of `name(...)` calls with spaces, with nesting. */
function maskCalls(text: string, names: string[]): string {
  let out = text;
  const re = new RegExp(`(?<![\\w-])(?:${names.join('|')})\\(`, 'gi');
  for (let m = re.exec(out); m !== null; m = re.exec(out)) {
    const open = m.index + m[0].length;
    let depth = 1;
    let i = open;
    while (i < out.length && depth > 0) {
      if (out[i] === '(') depth += 1;
      else if (out[i] === ')') depth -= 1;
      i += 1;
    }
    const end = depth === 0 ? i - 1 : out.length;
    out = out.slice(0, open) + blank(out.slice(open, end)) + out.slice(end);
    re.lastIndex = open;
  }
  return out;
}

interface Lexed {
  /** Same length as the input; comments are blanked. */
  text: string;
  /** String and template-literal ranges (TS only). */
  strings: [number, number][];
}

function lexTs(src: string): Lexed {
  const chars = src.split('');
  const strings: [number, number][] = [];
  const n = src.length;
  let i = 0;
  const blankRange = (from: number, to: number): void => {
    for (let k = from; k < to && k < n; k += 1) if (chars[k] !== '\n') chars[k] = ' ';
  };
  function template(): void {
    let start = i;
    i += 1;
    while (i < n && src[i] !== '`') {
      if (src[i] === '\\') {
        i += 2;
        continue;
      }
      if (src[i] === '$' && src[i + 1] === '{') {
        strings.push([start, i]);
        i += 2;
        code(true);
        start = i;
        continue;
      }
      i += 1;
    }
    strings.push([start, i]);
    i += 1;
  }
  function code(untilBrace: boolean): void {
    let depth = 0;
    while (i < n) {
      const c = src[i];
      const d = src[i + 1];
      if (c === '/' && d === '/') {
        const end = src.indexOf('\n', i);
        const stop = end === -1 ? n : end;
        blankRange(i, stop);
        i = stop;
      } else if (c === '/' && d === '*') {
        const end = src.indexOf('*/', i + 2);
        const stop = end === -1 ? n : end + 2;
        blankRange(i, stop);
        i = stop;
      } else if (c === "'" || c === '"') {
        const start = i;
        i += 1;
        while (i < n && src[i] !== c && src[i] !== '\n') {
          if (src[i] === '\\') i += 1;
          i += 1;
        }
        strings.push([start, i]);
        i += 1;
      } else if (c === '`') {
        template();
      } else if (c === '{') {
        depth += 1;
        i += 1;
      } else if (c === '}') {
        if (untilBrace && depth === 0) {
          i += 1;
          return;
        }
        depth -= 1;
        i += 1;
      } else {
        i += 1;
      }
    }
  }
  code(false);
  return { text: chars.join(''), strings };
}

function lex(file: string, src: string): Lexed {
  const kind = kindOf(file);
  if (kind === 'ts') return lexTs(src);
  let text = blankMatches(src, /\/\*[\s\S]*?(?:\*\/|$)/g);
  if (kind === 'html') text = blankMatches(text, /<!--[\s\S]*?(?:-->|$)/g);
  return { text, strings: [] };
}

class Lines {
  private readonly starts: number[] = [0];
  constructor(text: string) {
    for (let i = 0; i < text.length; i += 1) if (text[i] === '\n') this.starts.push(i + 1);
  }
  at(offset: number): { line: number; col: number } {
    let lo = 0;
    let hi = this.starts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if ((this.starts[mid] as number) <= offset) lo = mid;
      else hi = mid - 1;
    }
    return { line: lo + 1, col: offset - (this.starts[lo] as number) + 1 };
  }
}

// ---------------------------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------------------------

interface Hit {
  offset: number;
  rule: RuleName;
  text: string;
}

const inStrings = (strings: [number, number][], offset: number): boolean =>
  strings.some(([a, b]) => offset >= a && offset < b);

const WORD = /(?<![\w#.$@-])[A-Za-z][A-Za-z0-9-]*(?![\w-]|\()/g;

/** Named colours among the words of `value`, after masking var(), url() and strings. */
function namedColoursIn(value: string, base: number): Hit[] {
  const masked = blankMatches(maskCalls(value, ['var', 'url', 'env']), /"[^"\n]*"|'[^'\n]*'/g);
  const hits: Hit[] = [];
  for (const m of masked.matchAll(WORD)) {
    if (NAMED_COLOURS.has(m[0].toLowerCase())) {
      hits.push({ offset: base + m.index, rule: 'css-named-colour', text: m[0] });
    }
  }
  return hits;
}

/**
 * Whether `offset` in CSS `text` sits in a declaration value (`prop: value`), not in a selector or
 * an at-rule prelude: no `{` follows before the next `;` or `}`, and the statement has a `:`
 * before the offset. `#cafe {}` and `a:hover #beef {}` are selectors.
 */
function inCssDeclarationValue(text: string, offset: number): boolean {
  let start = offset;
  while (start > 0 && !'{};'.includes(text[start - 1] as string)) start -= 1;
  let end = offset;
  while (end < text.length && !'{};'.includes(text[end] as string)) end += 1;
  if (text[end] === '{') return false;
  return text.slice(start, offset).includes(':');
}

/** Rule 1. */
function hexHits(
  text: string,
  strings: [number, number][],
  onlyStrings: boolean,
  cssValuesOnly = false,
): Hit[] {
  const hits: Hit[] = [];
  for (const m of text.matchAll(/(?<![\w&#])#([0-9a-fA-F]{3,8})(?!\w)/g)) {
    const len = (m[1] as string).length;
    if (len !== 3 && len !== 4 && len !== 6 && len !== 8) continue;
    if (onlyStrings && !inStrings(strings, m.index)) continue;
    if (cssValuesOnly && !inCssDeclarationValue(text, m.index)) continue;
    const before = text.slice(Math.max(0, m.index - 24), m.index);
    if (/(?:url\(\s*['"]?|href\s*=\s*['"]?)$/i.test(before)) continue;
    hits.push({ offset: m.index, rule: 'hex', text: m[0] });
  }
  return hits;
}

/** Rule 2. */
function functionHits(text: string, strings: [number, number][], onlyStrings: boolean): Hit[] {
  const hits: Hit[] = [];
  const re = new RegExp(`(?<![\\w-])(${COLOUR_FUNCTIONS.join('|')})\\(`, 'gi');
  for (const m of text.matchAll(re)) {
    if (onlyStrings && !inStrings(strings, m.index)) continue;
    hits.push({ offset: m.index, rule: 'color-function', text: `${m[1] as string}(` });
  }
  for (const m of text.matchAll(/(?<![\w-])color-mix\(/gi)) {
    if (onlyStrings && !inStrings(strings, m.index)) continue;
    const open = m.index + m[0].length;
    let depth = 1;
    let i = open;
    while (i < text.length && depth > 0) {
      if (text[i] === '(') depth += 1;
      else if (text[i] === ')') depth -= 1;
      i += 1;
    }
    const inner = maskCalls(text.slice(open, i - 1), ['var']);
    const words = inner.match(/[A-Za-z][A-Za-z0-9-]*/g) ?? [];
    const bad = words.find((w) => !COLOR_MIX_WORDS.has(w.toLowerCase()));
    if (bad !== undefined) {
      hits.push({ offset: m.index, rule: 'color-function', text: `color-mix with ${bad}` });
    }
  }
  return hits;
}

/** Rule 3 over a block of CSS declarations (a stylesheet, a <style> body or a style attribute). */
function cssDeclarationHits(css: string, base: number): Hit[] {
  const masked = blankMatches(maskCalls(css, ['var', 'url']), /"[^"\n]*"|'[^'\n]*'/g);
  const hits: Hit[] = [];
  let start = 0;
  const flush = (end: number): void => {
    const stmt = masked.slice(start, end);
    const colon = stmt.indexOf(':');
    const trimmed = stmt.trimStart();
    if (colon > 0 && !trimmed.startsWith('@')) {
      const prop = stmt.slice(0, colon).trim().toLowerCase();
      if (!CSS_SKIPPED_PROPS.has(prop)) {
        hits.push(...namedColoursIn(stmt.slice(colon + 1), base + start + colon + 1));
      }
    }
  };
  for (let i = 0; i < masked.length; i += 1) {
    const c = masked[i];
    if (c === '{') start = i + 1;
    else if (c === ';' || c === '}') {
      if (c === ';') flush(i);
      else flush(i);
      start = i + 1;
    }
  }
  flush(masked.length);
  return hits;
}

function htmlCssBlocks(text: string): { css: string; base: number }[] {
  const out: { css: string; base: number }[] = [];
  for (const m of text.matchAll(/<style\b[^>]*>([\s\S]*?)<\/style>/gi)) {
    out.push({ css: m[1] as string, base: m.index + m[0].indexOf(m[1] as string) });
  }
  for (const m of text.matchAll(/\sstyle\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)) {
    const css = (m[1] ?? m[2]) as string;
    out.push({ css, base: m.index + m[0].indexOf(css) });
  }
  return out;
}

/** Rule 4: Tailwind arbitrary values and variables with a colour literal. */
function arbitraryHits(text: string, strings: [number, number][], onlyStrings: boolean): Hit[] {
  const hits: Hit[] = [];
  for (const m of text.matchAll(/([A-Za-z0-9_:!-]*)\[([^[\]\s]+)\]/g)) {
    if (onlyStrings && !inStrings(strings, m.index)) continue;
    const head = m[1] as string;
    const content = m[2] as string;
    if (content.startsWith('&') || content.startsWith('@')) continue;
    const utility = (head.split(':').pop() ?? '').replace(/^[!-]+/, '').replace(/-$/, '');
    const propertyForm = /^(--[\w-]+|[a-z][a-z-]*):(.+)$/i.exec(content);
    let value: string | undefined;
    if (propertyForm !== null && !content.includes('=')) {
      const name = propertyForm[1] as string;
      value =
        name.startsWith('--') || COLOURISH_UTILITIES.has(utility) || utility === ''
          ? propertyForm[2]
          : undefined;
    } else if (COLOURISH_UTILITIES.has(utility)) {
      value = content;
    }
    if (value === undefined) continue;
    const masked = blankMatches(maskCalls(value, ['var', 'url']), /"[^"]*"|'[^']*'/g);
    const word = (masked.match(/[A-Za-z]+/g) ?? []).find((w) => NAMED_COLOURS.has(w.toLowerCase()));
    if (word !== undefined) {
      hits.push({ offset: m.index, rule: 'arbitrary-colour', text: m[0] });
    }
  }
  return hits;
}

/** Rule 5: a named colour as the value of a colour key (JSX style, SVG and HTML attributes). */
function keyHits(text: string): Hit[] {
  const hits: Hit[] = [];
  const re = new RegExp(
    `(?<![\\w-])${COLOUR_KEY}(?![\\w-])\\s*[:=]\\s*\\{?\\s*(["'\`])([^"'\`\\n]*)\\1`,
    'g',
  );
  for (const m of text.matchAll(re)) {
    const value = m[2] as string;
    if (namedColoursIn(value, 0).length > 0) {
      hits.push({ offset: m.index, rule: 'colour-key', text: m[0] });
    }
  }
  return hits;
}

// ---------------------------------------------------------------------------------------------
// One file
// ---------------------------------------------------------------------------------------------

const IGNORE = /color-check-ignore(?:\s*:\s*(.*?))?\s*(?:\*\/|-->|$)/;

/** Checks the text of one file. `file` decides the kind by its extension. */
export function checkText(file: string, source: string): CheckResult {
  const kind = kindOf(file);
  const { text, strings } = lex(file, source);
  const onlyStrings = kind === 'ts';
  const hits: Hit[] = [];

  hits.push(...hexHits(text, strings, onlyStrings, kind === 'css'));
  hits.push(...functionHits(text, strings, onlyStrings));
  if (kind === 'css') {
    hits.push(...cssDeclarationHits(text, 0));
    for (const m of text.matchAll(/@apply[^;}]*/g)) {
      hits.push(
        ...arbitraryHits(m[0], [], false).map((h) => ({ ...h, offset: h.offset + m.index })),
      );
    }
  } else {
    hits.push(...arbitraryHits(text, strings, onlyStrings));
    hits.push(...keyHits(text));
    if (kind === 'html') {
      for (const { css, base } of htmlCssBlocks(text)) hits.push(...cssDeclarationHits(css, base));
    }
  }

  // De-duplicate by position and rule.
  const seen = new Set<string>();
  const unique = hits.filter((h) => {
    const key = `${String(h.offset)}:${h.rule}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });

  // The ignore marker is read from the raw source, because it lives in a comment.
  const rawLines = new Lines(source);
  const ignoreLines = new Set<number>();
  const reasonless: Finding[] = [];
  const sourceLines = source.split('\n');
  sourceLines.forEach((lineText, index) => {
    const m = IGNORE.exec(lineText);
    if (m === null) return;
    if (m[1] !== undefined && m[1].trim() !== '') ignoreLines.add(index + 1);
    else {
      reasonless.push({
        line: index + 1,
        col: m.index + 1,
        rule: 'ignore-reason',
        text: 'color-check-ignore needs a reason',
      });
    }
  });

  const findings: Finding[] = unique
    .map((h) => ({ ...rawLines.at(h.offset), rule: h.rule, text: h.text }))
    .filter((f) => !ignoreLines.has(f.line));
  findings.push(...reasonless);
  findings.sort((a, b) => a.line - b.line || a.col - b.col);
  return { findings, ignoredLines: ignoreLines.size };
}

// ---------------------------------------------------------------------------------------------
// The tree
// ---------------------------------------------------------------------------------------------

function* walk(dir: string): Generator<string> {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries) {
    if (entry.isDirectory()) {
      if (SKIPPED_DIRS.has(entry.name)) continue;
      yield* walk(join(dir, entry.name));
    } else if (entry.isFile()) {
      yield join(dir, entry.name);
    }
  }
}

function main(argv: string[]): number {
  const rootIndex = argv.indexOf('--root');
  const rootArg = rootIndex === -1 ? undefined : argv[rootIndex + 1];
  const root = resolve(rootArg ?? join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..'));
  if (!existsSync(root)) {
    console.error(`color-check: root ${root} does not exist`);
    return 1;
  }
  const lines: string[] = [];
  let ignored = 0;
  let files = 0;
  for (const top of ['apps', 'packages']) {
    for (const file of walk(join(root, top))) {
      const rel = relative(root, file).split(sep).join('/');
      if (!shouldScan(rel)) continue;
      files += 1;
      const result = checkText(rel, readFileSync(file, 'utf8'));
      ignored += result.ignoredLines;
      for (const f of result.findings)
        lines.push(`${rel}:${String(f.line)}:${String(f.col)} ${f.rule} ${f.text}`);
    }
  }
  if (files === 0) {
    console.error(
      `color-check: scanned no files under ${root} (apps/ and packages/); wrong --root? A check that scans nothing must not pass.`,
    );
    return 1;
  }
  if (ignored > 0)
    console.log(`color-check: ${String(ignored)} line(s) skipped by color-check-ignore`);
  if (lines.length > 0) {
    console.error(lines.join('\n'));
    console.error(
      `\ncolor-check: ${String(lines.length)} colour literal(s) outside tokens.css. Use a token (bg-surface, var(--fg)); to add a colour, edit packages/ui/src/tokens.css.`,
    );
    return 1;
  }
  console.log(`color-check: ${String(files)} files, no colour literals`);
  return 0;
}

if (import.meta.main) {
  process.exitCode = main(process.argv.slice(2));
}
