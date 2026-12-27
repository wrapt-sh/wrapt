import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

/*
 * Home's look (`home.css`, Home Focus plan D2, H8): the mockup's `home.css` ported as plain CSS,
 * which wins over the utility classes, so it must stay inside Home, the ⌘J overlay and the menus
 * of the box, and use only the `--look-*` tokens `tokens.css` has (the mockup's `look.css`).
 */

const css = readFileSync(resolve(import.meta.dirname, 'home.css'), 'utf8');
const tokens = readFileSync(
  resolve(import.meta.dirname, '../../../../../packages/ui/src/tokens.css'),
  'utf8',
);
const rules = css.replace(/\/\*[\s\S]*?\*\//g, '');
/** Every selector of every rule, at-rules left out. */
const selectors = [...rules.matchAll(/([^{}]+)\{/g)]
  .map((m) => (m[1] ?? '').trim())
  .filter((s) => !s.startsWith('@'))
  .flatMap((s) => s.split(/,(?![^(]*\))/).map((part) => part.trim()));

describe("Home's look (home.css)", () => {
  it('keeps every rule under Home, the overlay, the box’s menus or the archived wrapper', () => {
    const scoped =
      /^(\.lp\b|\.lp-ov\b|\.lp-pop\b|\.prj-ro\b|main(:has\(| > )|:is\(\.lp, \.lp-ov\))/;
    expect(selectors.filter((s) => !scoped.test(s))).toEqual([]);
    expect(selectors.filter((s) => s.startsWith('main') && !s.includes('lp-outer'))).toEqual([]);
  });

  it('uses only the --look-* tokens tokens.css has, and every one of them', () => {
    const names = (text: string, pattern: RegExp) =>
      [...new Set([...text.matchAll(pattern)].map((m) => m[1]))].sort();
    expect(names(css, /var\((--look-[\w-]+)/g)).toEqual(names(tokens, /^\s*(--look-[\w-]+):/gm));
  });

  it('never uses light-dark() nor a colour literal', () => {
    expect(rules).not.toContain('light-dark(');
    expect(rules).not.toMatch(/#[0-9a-f]{3,8}\b|rgba?\(|hsla?\(|oklch\(/i);
  });

  it('lets the page grow through the archived wrapper, so the words stay at the bottom', () => {
    expect(selectors).toEqual(
      expect.arrayContaining([
        'main:has(> .prj-ro > .lp-outer)',
        '.prj-ro:has(> .lp-outer)',
        '.prj-ro > .lp-outer',
      ]),
    );
  });

  it('turns grey text to --fg-2 on the hover colour (4.5:1 in dark)', () => {
    for (const hover of [
      '.lp .lp-chip:hover .lp-chip-w',
      '.lp .lp-it:hover .lp-it-s',
      '.lp .lp-link:hover .lp-n',
    ]) {
      const at = rules.indexOf(hover);
      expect(at, hover).toBeGreaterThan(-1);
      expect(rules.slice(at, rules.indexOf('}', at))).toContain('color: var(--fg-2)');
    }
  });

  it('gives the menus of the box the look though they are portalled out of Home', () => {
    expect(selectors).toEqual(expect.arrayContaining(['.lp-pop', '.lp-pop .thp-opt']));
  });
});
