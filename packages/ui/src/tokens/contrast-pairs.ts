import { contrastRatio, parseColor } from './color';
import { parseTokenBlocks, resolveTheme, type ThemeName } from './parse';

export type PairKind = 'text' | 'ui';

/** WCAG 2.2 AA: 1.4.3 text 4.5:1, 1.4.11 non-text 3:1. */
export const MIN_RATIO: Record<PairKind, number> = { text: 4.5, ui: 3 };

export const THEMES: readonly ThemeName[] = ['light', 'dark'];

export interface ContrastPair {
  /** Token name, with the leading `--`. */
  fg: string;
  bg: string;
  kind: PairKind;
  why: string;
}

export interface Exemption {
  fg: string;
  bg: string;
  /** Limits the exemption to one kind; omitted means both. */
  kind?: PairKind;
  reason: string;
}

function pairs(fgs: string[], bgs: string[], kind: PairKind, why: string): ContrastPair[] {
  return fgs.flatMap((fg) => bgs.map((bg) => ({ fg, bg, kind, why })));
}

function exempt(fgs: string[], bgs: string[], reason: string, kind?: PairKind): Exemption[] {
  return fgs.flatMap((fg) => bgs.map((bg) => ({ fg, bg, reason, ...(kind ? { kind } : {}) })));
}

const PAGE = ['--bg', '--surface', '--sunken'];
/** The module rail (UR1): the rail background and the active rail item. */
const RAIL = ['--chrome', '--rail-on'];
const ANSI_TEXT = [
  'red',
  'green',
  'yellow',
  'blue',
  'magenta',
  'cyan',
  'white',
  'bright-black',
  'bright-red',
  'bright-green',
  'bright-yellow',
  'bright-blue',
  'bright-magenta',
  'bright-cyan',
  'bright-white',
].map((n) => `--ansi-${n}`);

export const PAIRS: ContrastPair[] = [
  ...pairs(['--fg'], [...PAGE, '--hover', '--selected'], 'text', 'Body text on every surface'),
  ...pairs(['--fg-2'], [...PAGE, '--hover'], 'text', 'Secondary text'),
  ...pairs(
    ['--fg-3'],
    [...PAGE, '--chrome'],
    'text',
    "Tertiary text; ADR-0022's 4.5:1 claim for --fg-3",
  ),
  ...pairs(['--fg', '--fg-2'], RAIL, 'text', 'Rail icons and labels, rest and active (UR1)'),
  ...pairs(['--accent-ink'], [...PAGE, '--accent-soft'], 'text', 'Links and accent text'),
  ...pairs(['--fg', '--fg-3'], ['--ob3-tile'], 'text', "Text on setup's cards (ADR-0130)"),
  ...pairs(['--ob3-on'], ['--ob3-blue', '--ob3-blue-h'], 'text', "Setup's main button"),
  ...pairs(['--fg', '--fg-2', '--look-fg-3'], ['--look-tile'], 'text', "Text on Home's cards"),
  ...pairs(['--look-fg-3'], ['--bg'], 'text', "Home's grey on the page (ADR-0130 section 14)"),
  ...pairs(['--look-on'], ['--look-ink', '--look-ink-h'], 'text', "Home's Send button"),
  ...pairs(
    ['--on-primary'],
    ['--primary', '--primary-hover'],
    'text',
    'Primary button label, rest and hover',
  ),
  ...pairs(['--good-ink', '--warn-ink', '--bad-ink'], PAGE, 'text', 'Semantic text variants'),
  ...pairs(
    ['--term-fg', '--term-dim', ...ANSI_TEXT],
    ['--term-bg'],
    'text',
    'Terminal text and ANSI colours (ADR-0024)',
  ),
  ...pairs(
    ['--term-fg', '--term-dim', '--ansi-red'],
    ['--term-bar'],
    'text',
    "The Console's tab titles, Read-only and the failed setup's icon (OS5c-3)",
  ),
  ...pairs(['--stage-fg', '--stage-dim'], ['--stage-bg'], 'text', 'Video stage text'),
  ...pairs(
    ['--accent'],
    [...PAGE, '--hover'],
    'ui',
    'Focus ring and selected tab (the header draws it on --sunken; menu items and nav links on --hover)',
  ),
  ...pairs(['--bad'], PAGE, 'ui', 'Invalid control boundary (Input and Select under aria-invalid)'),
  ...pairs(['--primary'], ['--bg', '--surface'], 'ui', 'Primary button shape'),
  ...pairs(
    ['--line-control'],
    PAGE,
    'ui',
    'Input, Select and unchecked Switch track (WCAG 1.4.11)',
  ),
  ...pairs(['--surface'], ['--line-control'], 'ui', 'Switch thumb on the unchecked track'),
  ...pairs(['--bg'], ['--fg'], 'ui', 'Switch thumb on the checked track'),
  ...pairs(
    ['--fg-3'],
    ['--bg', '--surface', '--hover'],
    'ui',
    'Menu item icons and placeholder icons',
  ),
  ...pairs(['--on-glyph'], ['--st-done'], 'ui', 'The check in the done glyph'),
  ...pairs(
    ['--agent-claude'],
    PAGE,
    'ui',
    "Claude Code's logo, drawn bare on the page: a mark whose accessible name comes from its label, so 3:1 applies",
  ),
  ...pairs(
    ['--agent-codex-3'],
    ['--agent-codex-plate'],
    'ui',
    "Codex's logo, the plate row: the gradient's deep stop, which draws the glyph's lower half, on its plate",
  ),
];

export const EXEMPTIONS: Exemption[] = [
  ...exempt(
    ['--st-backlog', '--st-todo', '--st-doing', '--st-review', '--st-done', '--pri-urgent'],
    ['--bg', '--surface'],
    'ADR-0022 Status row: glyph shape and the text label carry the meaning, colour is never alone',
  ),
  ...exempt(
    ['--on-glyph'],
    ['--pri-urgent'],
    'The "!" in the urgent badge (2.78:1): the badge shape and the glyph label carry the meaning',
  ),
  ...exempt(
    [
      '--s1',
      '--s2',
      '--s3',
      '--s4',
      '--s5',
      '--s6',
      '--mv-new',
      '--mv-exp',
      '--mv-react',
      '--mv-contr',
      '--mv-churn',
      '--grid',
      '--axis',
    ],
    ['--bg', '--surface'],
    'Data colours: ADR-0023 relief rule (labels or a table view carry the values)',
  ),
  ...exempt(
    ['--line', '--line-2'],
    PAGE,
    'Decorative separators and the borders of controls identified by their text (Buttons, Tabs); control boundaries use --line-control',
  ),
  ...exempt(
    ['--fg-3'],
    ['--hover'],
    'Text on hover (4.20 light, 4.37 dark): no Phase 0 component draws --fg-3 text on --hover; follow-up for ListRow (UI2/WK1)',
    'text',
  ),
  ...exempt(
    ['--on-glyph'],
    ['--s1', '--s2', '--s3', '--s4', '--s5', '--s6'],
    'Labels on data colours (heatmap and cohort cells, campaign bars, board cursors) use the fixed white --on-glyph, not --on-primary, so they do not change with the theme; ADR-0023 relief rule: the value is also in the cell title or a table view',
    'text',
  ),
  ...exempt(['--scrim'], ['--bg', '--surface'], 'Backdrop; never carries content'),
  ...exempt(
    ['--ansi-black'],
    ['--term-bg'],
    'ANSI black is a background colour, not text, on the terminal',
  ),
  ...exempt(
    ['--good', '--warn'],
    PAGE,
    'Status dots: always paired with text, colour is never alone',
  ),
  ...exempt(
    ['--agent-codex-1', '--agent-codex-2'],
    ['--agent-codex-plate'],
    "Codex's logo gradient as the vendor draws it (threads-composer D4): the light stops fade the glyph's top in, the deep stop (--agent-codex-3, a declared pair) carries 3:1, and the label names the agent",
  ),
  ...exempt(
    ['--agent-codex-plate'],
    PAGE,
    "Codex's plate on a light page: a 1 px --line ring draws its edge, in the chip too (mockup .agent-mark.codex), and the glyph on the plate carries the mark",
  ),
];

export interface ContrastResult {
  theme: ThemeName;
  fg: string;
  bg: string;
  kind: PairKind;
  min: number;
  ratio: number;
  pass: boolean;
}

/** Evaluates every declared pair in both themes against the text of tokens.css. */
export function evaluateContrast(tokensCss: string): ContrastResult[] {
  const blocks = parseTokenBlocks(tokensCss);
  const results: ContrastResult[] = [];
  for (const theme of THEMES) {
    const tokens = resolveTheme(blocks, theme);
    for (const p of PAIRS) {
      const fgValue = tokens[p.fg];
      const bgValue = tokens[p.bg];
      if (fgValue === undefined || bgValue === undefined) {
        throw new Error(`Contrast pair uses an unknown token: ${p.fg} on ${p.bg}`);
      }
      const ratio = contrastRatio(parseColor(fgValue), parseColor(bgValue));
      const min = MIN_RATIO[p.kind];
      results.push({ theme, fg: p.fg, bg: p.bg, kind: p.kind, min, ratio, pass: ratio >= min });
    }
  }
  return results;
}

export function formatFailures(failing: ContrastResult[]): string {
  return failing
    .map(
      (r) => `${r.theme}: ${r.fg} on ${r.bg} (${r.kind}) ${r.ratio.toFixed(2)} < ${String(r.min)}`,
    )
    .join('\n');
}
