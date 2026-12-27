// Generates src/theme.gen.css (a Tailwind `@theme inline` mapping) from src/tokens.css.
// Usage: node scripts/gen-theme.ts [--check] [--root <package dir>]
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseTokenBlocks } from '../src/tokens/parse.ts';

/** Tailwind theme namespaces that tokens.css must not define itself (the generator owns them). */
const NAMESPACES = [
  'color',
  'radius',
  'text',
  'font',
  'font-weight',
  'tracking',
  'leading',
  'spacing',
  'ease',
  'shadow',
  'inset-shadow',
  'drop-shadow',
  'text-shadow',
  'blur',
  'perspective',
  'aspect',
  'breakpoint',
  'container',
  'animate',
  'default',
];
/** Named by ADR-0022 and ported verbatim from the mockup; mapped by the same name. */
const ALLOWED_NAMESPACE_NAMES = new Set(['--shadow-sm']);

/** Tailwind namespaces the generated block resets, so Tailwind's defaults cannot be generated. */
const RESETS = ['color', 'radius', 'shadow', 'font', 'text', 'tracking'];

type Group = 'color' | 'radius' | 'shadow' | 'font' | 'text' | 'spacing' | 'motion' | 'tracking';
interface Mapping {
  group: Group;
  /** Theme variables to emit for the token, as [name, value] with the token name already `var()`-ed. */
  emit: (token: string) => [string, string][];
}

const v = (token: string): string => `var(${token})`;
const single = (group: Group, name: string): Mapping => ({
  group,
  emit: (t) => [[name, v(t)]],
});

const EXACT: Record<string, Mapping> = {
  '--r-xs': single('radius', '--radius-xs'),
  '--r-sm': single('radius', '--radius-sm'),
  '--r': single('radius', '--radius-md'),
  '--r-lg': single('radius', '--radius-lg'),
  // Tailwind emits a used theme variable into :root. `--shadow-sm: var(--shadow-sm)` would be a
  // self-reference, so the theme variable points at an alias that theme.gen.css declares.
  '--shadow-sm': {
    group: 'shadow',
    emit: () => [['--shadow-sm', 'var(--ref-shadow-sm)']],
  },
  '--shadow': single('shadow', '--shadow-md'),
  '--btn-shadow': single('shadow', '--shadow-btn'),
  '--font': single('font', '--font-sans'),
  '--mono': single('font', '--font-mono'),
  '--control-h': single('spacing', '--spacing-control'),
  '--control-h-sm': single('spacing', '--spacing-control-sm'),
  '--row-h': single('spacing', '--spacing-row'),
  '--bar-h': single('spacing', '--spacing-bar'),
  '--ease': {
    group: 'motion',
    emit: (t) => [
      ['--ease-standard', v(t)],
      ['--default-transition-timing-function', v(t)],
    ],
  },
  '--dur-fast': single('motion', '--default-transition-duration'),
};

/** Tokens that are deliberately not mapped; used as `z-(--z-dialog)`, `duration-(--dur)` or in CSS. */
const UNMAPPED = [
  /^--z-[a-z-]+$/,
  /^--dur$/,
  /^--av-[a-z]+$/,
  // The look of setup: only its own style sheet uses these (apps/web shell/setup/look/setup.css).
  /^--ob3-[a-z0-9-]+$/,
  // The look Home shares with setup: only Home's style sheet uses these (apps/web shell/home/home.css).
  /^--look-[a-z0-9-]+$/,
  /^--lh$/,
  /^--ring-focus$/,
  /^--logo-(edge|ground|fold|face)$/,
];

const COLOR_NAMES = new Set([
  '--bg',
  '--surface',
  '--sunken',
  '--col',
  '--hover',
  '--selected',
  '--scrim',
  '--fg',
  '--fg-2',
  '--fg-3',
  '--line',
  '--line-2',
  '--line-control',
  '--accent',
  '--accent-soft',
  '--accent-ink',
  '--primary',
  '--primary-hover',
  '--on-primary',
  '--chrome',
  '--rail-on',
  '--on-glyph',
  '--ink-strong',
  '--good',
  '--good-ink',
  '--warn',
  '--warn-ink',
  '--bad',
  '--bad-ink',
  '--pri-urgent',
  '--grid',
  '--axis',
]);
const COLOR_PATTERNS = [
  /^--st-[a-z]+$/,
  /^--s[1-6]$/,
  /^--mv-[a-z]+$/,
  /^--term-(bg|fg|dim|bar|line|pill|pill-hover|pill-on)$/,
  /^--stage-(bg|fg|dim)$/,
  /^--ansi-[a-z-]+$/,
  /^--brand-[1-3]$/,
  /^--agent-[a-z]+(-[a-z0-9]+)?$/,
  /^--provider-[a-z]+$/,
  /^--pr-[a-z]+$/,
];

function classify(token: string): Mapping | 'unmapped' | undefined {
  const exact = EXACT[token];
  if (exact !== undefined) return exact;
  if (UNMAPPED.some((re) => re.test(token))) return 'unmapped';
  if (COLOR_NAMES.has(token) || COLOR_PATTERNS.some((re) => re.test(token))) {
    return single('color', `--color-${token.slice(2)}`);
  }
  const fs = /^--fs-([a-z0-9]+)$/.exec(token);
  if (fs?.[1] !== undefined) return single('text', `--text-${fs[1]}`);
  const ls = /^--ls-([a-z]+)$/.exec(token);
  if (ls?.[1] !== undefined) return single('tracking', `--tracking-${ls[1]}`);
  return undefined;
}

const GROUP_ORDER: Group[] = [
  'color',
  'radius',
  'shadow',
  'font',
  'text',
  'spacing',
  'motion',
  'tracking',
];
const GROUP_TITLES: Record<Group, string> = {
  color: 'colours',
  radius: 'radius',
  shadow: 'shadow',
  font: 'font families',
  text: 'type scale',
  spacing: 'density',
  motion: 'motion',
  tracking: 'letter spacing',
};

/** Builds the text of theme.gen.css. Throws naming a token no rule classifies or a namespace clash. */
export function generateTheme(tokensCss: string): string {
  const blocks = parseTokenBlocks(tokensCss);
  const everything = new Set([
    ...Object.keys(blocks.root),
    ...Object.keys(blocks.darkMedia),
    ...Object.keys(blocks.darkForced),
    ...Object.keys(blocks.reducedMotion),
  ]);
  for (const token of everything) {
    if (ALLOWED_NAMESPACE_NAMES.has(token)) continue;
    const ns = NAMESPACES.find((n) => token.startsWith(`--${n}-`));
    if (ns !== undefined) {
      throw new Error(
        `${token} is in Tailwind's --${ns}-* theme namespace; tokens.css must not define it (the generator maps tokens into it)`,
      );
    }
  }

  const byGroup = new Map<Group, [string, string][]>();
  for (const token of Object.keys(blocks.root)) {
    const mapping = classify(token);
    if (mapping === undefined) {
      throw new Error(
        `${token} matches no classification rule in scripts/gen-theme.ts; add a rule (or list it as unmapped)`,
      );
    }
    if (mapping === 'unmapped') continue;
    const list = byGroup.get(mapping.group) ?? [];
    list.push(...mapping.emit(token));
    byGroup.set(mapping.group, list);
  }

  const lines: string[] = [
    '/* GENERATED by scripts/gen-theme.ts from tokens.css. Do not edit; run `pnpm --filter @wrapt/ui theme:gen`. */',
    '@theme inline {',
    '  /* reset the Tailwind defaults for the mapped namespaces */',
    ...RESETS.map((ns) => `  --${ns}-*: initial;`),
  ];
  for (const group of GROUP_ORDER) {
    const entries = byGroup.get(group);
    if (entries === undefined) continue;
    lines.push('', `  /* ${GROUP_TITLES[group]} */`);
    for (const [name, value] of entries) lines.push(`  ${name}: ${value};`);
  }
  lines.push(
    '}',
    '',
    '/* alias for --shadow-sm, so the theme variable of the same name does not reference itself */',
    ':root {',
    '  --ref-shadow-sm: var(--shadow-sm);',
    '}',
    '',
  );
  return lines.join('\n');
}

/** A short line diff: the first differing lines of each side. */
function shortDiff(expected: string, actual: string): string {
  const e = expected.split('\n');
  const a = actual.split('\n');
  const out: string[] = [];
  for (let i = 0; i < Math.max(e.length, a.length) && out.length < 20; i += 1) {
    const have = a[i];
    const want = e[i];
    if (have !== want) {
      if (have !== undefined) out.push(`- ${have}`);
      if (want !== undefined) out.push(`+ ${want}`);
    }
  }
  return out.join('\n');
}

function main(argv: string[]): number {
  const check = argv.includes('--check');
  const rootIndex = argv.indexOf('--root');
  const rootArg = rootIndex === -1 ? undefined : argv[rootIndex + 1];
  const root = resolve(rootArg ?? join(dirname(fileURLToPath(import.meta.url)), '..'));
  const tokensFile = join(root, 'src', 'tokens.css');
  const outFile = join(root, 'src', 'theme.gen.css');

  let expected: string;
  try {
    expected = generateTheme(readFileSync(tokensFile, 'utf8'));
  } catch (error) {
    console.error(`gen-theme: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }

  if (!check) {
    writeFileSync(outFile, expected);
    console.log(`gen-theme: wrote ${outFile}`);
    return 0;
  }
  if (!existsSync(outFile)) {
    console.error(`gen-theme: ${outFile} is missing; run \`pnpm --filter @wrapt/ui theme:gen\``);
    return 1;
  }
  const actual = readFileSync(outFile, 'utf8');
  if (actual !== expected) {
    console.error(
      `gen-theme: src/theme.gen.css is out of date with tokens.css (- committed, + expected):\n${shortDiff(expected, actual)}\nRun \`pnpm --filter @wrapt/ui theme:gen\`.`,
    );
    return 1;
  }
  console.log('gen-theme: theme.gen.css is up to date');
  return 0;
}

// Run only as a script, not when a test imports generateTheme.
if (import.meta.main) {
  process.exitCode = main(process.argv.slice(2));
}
