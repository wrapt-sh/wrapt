import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { contrastRatio, parseColor, type Color } from './tokens/color';
import { parseTokenBlocks, resolveTheme } from './tokens/parse';

/*
 * The look Home shares with setup (ADR-0130 section 14). The design writes each value once with
 * `light-dark()` (`fixtures/design-look.css`); `tokens.css` has them as `--look-*` in its light and
 * dark blocks. Home's grey is the design's `.lp { --fg-3 }`, with the light value pinned to the
 * app's `--fg-3` (UR1: darker, 4.5:1).
 */

const here = dirname(fileURLToPath(import.meta.url));
const read = (path: string) => readFileSync(resolve(here, path), 'utf8');
const look = read('fixtures/design-look.css');
const blocks = parseTokenBlocks(read('tokens.css'));
const theme = { light: resolveTheme(blocks, 'light'), dark: resolveTheme(blocks, 'dark') };

/** `light-dark(a, b)` pairs in the order they appear. */
function pairsIn(text: string): [string, string][] {
  return [
    ...text.matchAll(
      /light-dark\(\s*((?:[^(),]|\([^()]*\))+?)\s*,\s*((?:[^(),]|\([^()]*\))+?)\s*\)/g,
    ),
  ].map((m) => [m[1] ?? '', m[2] ?? '']);
}

/** The design's value of each `--look-*` token, light and dark. */
function designLook(): Record<string, [string, string]> {
  const out: Record<string, [string, string]> = {};
  const body = look.replace(/\/\*[\s\S]*?\*\//g, '');
  for (const m of body.matchAll(/(--look-[\w-]+)\s*:\s*([^;]+);/g)) {
    const name = m[1] ?? '';
    const pairs = pairsIn(m[2] ?? '');
    if (name === '--look-glow') {
      pairs.forEach((pair, i) => (out[`--look-glow-${String(i + 1)}`] = pair));
    } else {
      const [pair] = pairs;
      if (pair) out[name] = pair;
    }
  }
  const grey = /\.lp,\s*\.lp-ov\s*\{\s*--fg-3:\s*(light-dark\([^;]+\));\s*\}/.exec(look)?.[1] ?? '';
  const [pair] = pairsIn(grey);
  if (pair) out['--look-fg-3'] = pair;
  return out;
}

const same = (a: string, b: string) => {
  const x = parseColor(a);
  const y = parseColor(b);
  return (['r', 'g', 'b', 'a'] as const).every((k) => Math.abs(x[k] - y[k]) < 1e-6);
};

/** `over` laid on the opaque `base`. */
function composite(over: Color, base: Color): Color {
  const mix = (k: 'r' | 'g' | 'b') => over[k] * over.a + base[k] * (1 - over.a);
  return { r: mix('r'), g: mix('g'), b: mix('b'), a: 1 };
}

describe('the look tokens (ADR-0130 section 14)', () => {
  const design = designLook();
  const pinned: Record<string, string> = { '--look-fg-3': '#6d6d6a' };

  it('has every value of the design, and only those', () => {
    const ours = Object.keys(theme.light).filter((name) => name.startsWith('--look-'));
    expect(ours.sort()).toEqual(Object.keys(design).sort());
    expect(ours.length).toBe(16);
  });

  it.each(['light', 'dark'] as const)('matches the design in %s', (name) => {
    for (const [token, [light, dark]] of Object.entries(design)) {
      const expected = name === 'light' ? (pinned[token] ?? light) : dark;
      const actual = theme[name][token] ?? '';
      expect(same(actual, expected), `${name} ${token}: ${actual} against ${expected}`).toBe(true);
    }
  });

  it("pins only Home's light grey, to the app's --fg-3", () => {
    expect(design['--look-fg-3']?.[0]).toBe('#737370');
    expect(theme.light['--look-fg-3']).toBe(theme.light['--fg-3']);
  });
});

describe("text on Home's hover colours (review M4, SHL-FR-103)", () => {
  // A row or chip on hover lays --look-soft over the card (--look-tile) or the page (--bg). The grey
  // that stays on it is --fg-2 (home.css lifts --look-fg-3 to it on hover); --fg is the main text.
  it.each(['light', 'dark'] as const)('keeps 4.5:1 in %s', (name) => {
    const t = theme[name];
    for (const base of ['--look-tile', '--bg']) {
      const ground = composite(parseColor(t['--look-soft'] ?? ''), parseColor(t[base] ?? ''));
      for (const fg of ['--fg', '--fg-2']) {
        const ratio = contrastRatio(parseColor(t[fg] ?? ''), ground);
        expect(ratio, `${name}: ${fg} on --look-soft over ${base}`).toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it('would fail with the resting grey in dark, which is why it is lifted', () => {
    const t = theme.dark;
    const ground = composite(
      parseColor(t['--look-soft'] ?? ''),
      parseColor(t['--look-tile'] ?? ''),
    );
    expect(contrastRatio(parseColor(t['--look-fg-3'] ?? ''), ground)).toBeLessThan(4.5);
  });
});
