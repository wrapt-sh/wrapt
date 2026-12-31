import { compile } from '@tailwindcss/node';
import { Scanner } from '@tailwindcss/oxide';
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { join } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

const PKG = join(import.meta.dirname, '..');
const STYLE_FILES = [
  'styles.base.css',
  'styles.css',
  'tokens.css',
  'theme.gen.css',
  'base.css',
  'variants.css',
  'fonts.css',
];

// The copy lives under packages/ui/node_modules so `@import "tailwindcss"` resolves.
const TMP_ROOT = join(PKG, 'node_modules', '.tmp');
let dir = '';

const PROBE = `
export const x = (
  <div className="bg-surface text-fg-3 rounded-lg shadow-md shadow-sm shadow-btn h-control text-sm tracking-eyebrow font-medium border-line-control" />
);
`;
const RED = `export const y = <div className="bg-red-500" />;`;
const DARK = `export const z = <div className="dark:bg-sunken" />;`;
const STORY = `export const s = <div className="grid-cols-7" />;`;

/** Compiles a stylesheet the way the Tailwind CLI does: scan its sources, then build. */
async function build(entry: string): Promise<string> {
  const file = join(dir, 'src', entry);
  const css = (await import('node:fs')).readFileSync(file, 'utf8');
  const base = join(dir, 'src');
  const compiler = await compile(css, { base, onDependency: () => undefined });
  const sources = (
    compiler.root === 'none'
      ? []
      : compiler.root === null
        ? [{ base, pattern: '**/*', negated: false }]
        : [{ ...compiler.root, negated: false }]
  ).concat(compiler.sources);
  const scanner = new Scanner({ sources });
  return compiler.build(scanner.scan());
}

/** The declarations of the rule whose selector is exactly `selector`. */
function rule(css: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const m = new RegExp(`(?:^|\\n|\\})\\s*${escaped}\\s*\\{([^}]*)\\}`).exec(css);
  return m?.[1] ?? '';
}

let appCss = '';
let baseCss = '';

beforeAll(async () => {
  mkdirSync(TMP_ROOT, { recursive: true });
  dir = mkdtempSync(join(TMP_ROOT, 'theme-build-'));
  mkdirSync(join(dir, 'src', 'components'), { recursive: true });
  for (const f of STYLE_FILES) cpSync(join(PKG, 'src', f), join(dir, 'src', f));
  writeFileSync(join(dir, 'src', 'components', 'probe.tsx'), PROBE);
  writeFileSync(join(dir, 'src', 'components', 'red.tsx'), RED);
  writeFileSync(join(dir, 'src', 'components', 'dark.tsx'), DARK);
  writeFileSync(join(dir, 'src', 'components', 'probe.stories.tsx'), STORY);
  appCss = await build('styles.css');
  baseCss = await build('styles.base.css');
});

afterAll(() => {
  rmSync(dir, { recursive: true, force: true });
});

describe('Tailwind build of styles.css', () => {
  it('maps token utilities to the tokens', () => {
    expect(rule(appCss, '.bg-surface')).toMatch(/background-color:\s*var\(--surface\)/);
    expect(rule(appCss, '.text-fg-3')).toMatch(/color:\s*var\(--fg-3\)/);
    expect(rule(appCss, '.rounded-lg')).toMatch(/border-radius:\s*var\(--r-lg\)/);
    expect(rule(appCss, '.h-control')).toMatch(/height:\s*var\(--control-h\)/);
    expect(rule(appCss, '.tracking-eyebrow')).toMatch(/letter-spacing:\s*var\(--ls-eyebrow\)/);
    expect(rule(appCss, '.border-line-control')).toMatch(/border-color:\s*var\(--line-control\)/);
  });

  it('resolves shadow-sm, shadow-md and shadow-btn to the tokens, without self-reference', () => {
    expect(rule(appCss, '.shadow-sm')).toMatch(/--tw-shadow:\s*var\(--ref-shadow-sm\)/);
    expect(rule(appCss, '.shadow-md')).toMatch(/--tw-shadow:\s*var\(--shadow\)/);
    expect(rule(appCss, '.shadow-btn')).toMatch(/--tw-shadow:\s*var\(--btn-shadow\)/);
    expect(appCss).not.toMatch(/--shadow-sm:\s*var\(--shadow-sm\)/);
  });

  it('uses our 12px text-sm, not Tailwind default size', () => {
    expect(rule(appCss, '.text-sm')).toMatch(/font-size:\s*var\(--fs-sm\)/);
    expect(appCss).not.toMatch(/0\.875rem/);
  });

  it('keeps untouched namespaces working (font-medium)', () => {
    expect(rule(appCss, '.font-medium')).toMatch(/font-weight:\s*var\(--font-weight-medium\)/);
    expect(appCss).toMatch(/--font-weight-medium:\s*500/);
  });

  it('does not generate the default palette (bg-red-500)', () => {
    expect(appCss).not.toContain('bg-red-500');
    expect(appCss).not.toMatch(/--color-red-500/);
  });

  it('emits both the forced-dark and the System-dark rule for dark:bg-sunken', () => {
    expect(appCss).toContain('dark\\:bg-sunken');
    expect(appCss).toMatch(/\[data-theme=["']?dark["']?\]/);
    expect(appCss).toMatch(/@media \(prefers-color-scheme:\s*dark\)/);
    expect(appCss).toMatch(/:not\(\[data-theme=["']?light["']?\]\)/);
  });

  it('keeps base.css in the base layer so utilities win over it', () => {
    const at = appCss.indexOf('font-optical-sizing');
    expect(at).toBeGreaterThan(-1);
    expect(appCss.slice(appCss.lastIndexOf('@layer', at)).startsWith('@layer base ')).toBe(true);
  });

  it('leaves out a utility used only in a stories file', () => {
    expect(appCss).not.toMatch(/grid-cols-7/);
  });
});

describe('Tailwind build of styles.base.css (Storybook)', () => {
  it('contains the same token utilities', () => {
    expect(rule(baseCss, '.bg-surface')).toMatch(/var\(--surface\)/);
  });

  it('includes a utility used only in a stories file', () => {
    expect(baseCss).toMatch(/\.grid-cols-7/);
  });
});

describe('utilities in the namespaces the theme resets', () => {
  // The theme resets colour, radius, shadow, font, text-size and tracking scales (theme.gen.css),
  // so a Tailwind default name from those scales (`tracking-tight`, `shadow-lg`, `text-3xl`,
  // `font-serif`, `rounded-3xl`, `bg-red-500`) silently produces no CSS.
  const NAMESPACED =
    /^(?:tracking|shadow|rounded|font|text|(?:bg|border|fill|stroke|ring|outline|divide|accent|caret|decoration|from|via|to)-(?:red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose|slate|gray|zinc|neutral|stone))-?[a-z0-9-]*$/;

  /** Class-like tokens of every string literal in `files`, with variants (`hover:`) stripped. */
  function tokensOf(texts: string[]): Set<string> {
    const found = new Set<string>();
    for (const text of texts) {
      for (const literal of text.matchAll(/(["'`])((?:\\.|(?!\1)[^\\])*)\1/g)) {
        for (const raw of (literal[2] ?? '').split(/\s+/)) {
          const token = (raw.split(':').pop() ?? '').replace(/^!/, '');
          if (/^[a-z][a-z0-9]*(?:-[a-z0-9.]+)+$/.test(token) && NAMESPACED.test(token)) {
            found.add(token);
          }
        }
      }
    }
    return found;
  }

  async function unresolved(tokens: Set<string>): Promise<string[]> {
    const css = await (
      await import('node:fs')
    ).promises.readFile(join(dir, 'src', 'styles.css'), 'utf8');
    const compiler = await compile(css, { base: join(dir, 'src'), onDependency: () => undefined });
    const out = compiler.build([...tokens]);
    return [...tokens].filter((t) => !out.includes(`.${t.replace(/[^\w-]/g, '\\$&')}`)).sort();
  }

  it('flags a default-scale utility that the theme removed (the check works)', async () => {
    expect(
      await unresolved(new Set(['tracking-tight', 'shadow-lg', 'text-3xl', 'font-serif'])),
    ).toEqual(['font-serif', 'shadow-lg', 'text-3xl', 'tracking-tight']);
    expect(await unresolved(new Set(['tracking-heading', 'text-sm', 'font-medium']))).toEqual([]);
  });

  it('finds no such utility in apps/web/src or packages/ui/src', async () => {
    const root = join(PKG, '..', '..');
    const texts: string[] = [];
    for (const rel of ['apps/web/src', 'packages/ui/src']) {
      for (const entry of readdirSync(join(root, rel), { recursive: true, withFileTypes: true })) {
        if (!entry.isFile() || !/\.(tsx?|css)$/.test(entry.name)) continue;
        if (/\.test\.|\.gen\.|routeTree/.test(entry.name)) continue;
        if (entry.name === 'tokens.css' || entry.name.endsWith('.css')) continue;
        texts.push(readFileSync(join(entry.parentPath, entry.name), 'utf8'));
      }
    }
    expect(texts.length).toBeGreaterThan(20);
    const tokens = tokensOf(texts);
    expect(tokens.size).toBeGreaterThan(10);
    expect(await unresolved(tokens)).toEqual([]);
  });
});
