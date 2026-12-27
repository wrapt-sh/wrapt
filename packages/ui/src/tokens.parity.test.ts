import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

/** The body of the block whose `{` is at `open`, including any nested rules. */
function blockBody(css: string, open: number) {
  let depth = 0;
  for (let i = open; i < css.length; i++) {
    if (css[i] === '{') depth++;
    else if (css[i] === '}' && --depth === 0) return css.slice(open + 1, i);
  }
  throw new Error('unbalanced braces');
}

/**
 * Only top-level root/forced-dark blocks; merge later declarations just like the cascade. Nested
 * rules inside a root block (ID2's `[data-avatar]`) are dropped, so only the root's own custom
 * properties are compared.
 */
function themes(css: string) {
  const light: Record<string, string> = {};
  const dark: Record<string, string> = {};
  const clean = css.replace(/\/\*[\s\S]*?\*\//g, '');
  for (const match of clean.matchAll(/^:root(\[data-theme=["']dark["']\])?\s*\{/gm)) {
    const target = match[1] ? dark : light;
    let body = blockBody(clean, match.index + match[0].length - 1);
    for (let previous = ''; previous !== body;) {
      previous = body;
      body = body.replace(/[^;{}]*\{[^{}]*\}/g, '');
    }
    for (const declaration of body.split(';')) {
      const [name, ...rest] = declaration.split(':');
      if (name?.trim().startsWith('--'))
        target[name.trim()] = rest.join(':').trim().replace(/\s+/g, ' ');
    }
  }
  return { light, dark: { ...light, ...dark } };
}

const here = dirname(fileURLToPath(import.meta.url));
const design = themes(readFileSync(resolve(here, 'fixtures/design-tokens.css'), 'utf8'));
const ui = themes(readFileSync(resolve(here, 'tokens.css'), 'utf8'));
const fonts = {
  // The system stack first (as the design), plus the bundled Inter Variable behind the system names.
  '--font':
    "-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Inter Variable', 'Inter', 'Segoe UI', ui-sans-serif, sans-serif",
  '--mono':
    "'JetBrains Mono Variable', 'JetBrains Mono', ui-monospace, 'SF Mono', Menlo, Consolas, monospace",
};
const recorded: Record<'light' | 'dark', Record<string, string>> = {
  // `--fg-3`: the design's #737370 is 4.36:1 on --sunken, below the 4.5:1 AA text bar; the app uses
  // the nearest passing value (UR1 plan section 3). Dark passes as in the design, so it is not pinned.
  // `--shadow-sm`: `none` is invalid inside a comma list, so the app uses a transparent shadow.
  // `--av-l`: ID2's avatar lightness for 4.5:1 initials on every hue (ADR-0022, ID2 note).
  light: {
    ...fonts,
    '--fg-3': '#6d6d6a',
    '--good-ink': '#1b804d',
    '--shadow-sm': '0 0 #0000',
    '--av-l': '0.517',
  },
  dark: { ...fonts, '--shadow-sm': '0 0 #0000', '--av-l': '0.522' },
};

describe('design token parity (D35, ADR-0022)', () => {
  it.each(['light', 'dark'] as const)(
    '%s matches every shared token, with only pinned ADR differences',
    (theme) => {
      const shared = Object.keys(design[theme]).filter((name) => name in ui[theme]);
      expect(shared.length).toBeGreaterThan(50);
      for (const name of shared) {
        expect(ui[theme][name], `${theme} ${name}`).toBe(
          recorded[theme][name] ?? design[theme][name],
        );
      }
      // An exception cannot silently disappear from the comparison or become an open-ended exemption.
      for (const [name, expected] of Object.entries(recorded[theme])) {
        expect(shared).toContain(name);
        expect(ui[theme][name]).toBe(expected);
        expect(design[theme][name]).not.toBe(expected);
      }
    },
  );
});
