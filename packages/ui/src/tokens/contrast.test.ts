import { describe, expect, it } from 'vitest';
import tokensCss from '../tokens.css?raw';
import {
  EXEMPTIONS,
  MIN_RATIO,
  PAIRS,
  THEMES,
  evaluateContrast,
  formatFailures,
} from './contrast-pairs';
import { parseTokenBlocks, resolveTheme } from './parse';
import { contrastRatio, parseColor } from './color';

const blocks = parseTokenBlocks(tokensCss);
const known = new Set([...Object.keys(blocks.root)]);

describe('view bar tab count contrast (D41)', () => {
  for (const theme of THEMES) {
    for (const fg of ['--fg-2', '--accent-ink']) {
      for (const bg of ['--surface', '--hover']) {
        it(`${theme}: ${fg} on ${bg} passes 4.5:1`, () => {
          const tokens = resolveTheme(blocks, theme);
          const ratio = contrastRatio(parseColor(tokens[fg] ?? ''), parseColor(tokens[bg] ?? ''));
          expect(ratio, `${fg} on ${bg}: ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(4.5);
        });
      }
    }
  }
});

describe('contrast gate (WCAG 2.2 AA)', () => {
  const results = evaluateContrast(tokensCss);

  it('uses 4.5:1 for text and 3:1 for UI', () => {
    expect(MIN_RATIO).toEqual({ text: 4.5, ui: 3 });
  });

  it('evaluates every declared pair in both themes', () => {
    expect(results).toHaveLength(PAIRS.length * THEMES.length);
  });

  it('passes every declared pair', () => {
    const failing = results.filter((r) => !r.pass);
    expect(failing, formatFailures(failing)).toEqual([]);
  });
});

describe('round-2 pairs', () => {
  const has = (fg: string, bg: string, kind: string) =>
    PAIRS.some((p) => p.fg === fg && p.bg === bg && p.kind === kind);

  it('checks the focus outline on --sunken and the invalid boundary --bad on every page background', () => {
    expect(has('--accent', '--sunken', 'ui')).toBe(true);
    expect(has('--accent', '--hover', 'ui')).toBe(true);
    for (const bg of ['--bg', '--surface', '--sunken']) expect(has('--bad', bg, 'ui')).toBe(true);
  });

  it('exempts only the --good and --warn dots, not --bad', () => {
    const exempted = new Set(EXEMPTIONS.map((e) => e.fg));
    expect(exempted.has('--good')).toBe(true);
    expect(exempted.has('--warn')).toBe(true);
    expect(exempted.has('--bad')).toBe(false);
  });
});

describe('switch pairs', () => {
  const has = (fg: string, bg: string, kind: string) =>
    PAIRS.some((p) => p.fg === fg && p.bg === bg && p.kind === kind);

  it('checks the unchecked track and its thumb as 3:1 UI pairs', () => {
    for (const bg of ['--bg', '--surface']) expect(has('--line-control', bg, 'ui')).toBe(true);
    expect(has('--surface', '--line-control', 'ui')).toBe(true);
    expect(has('--bg', '--fg', 'ui')).toBe(true);
  });
});

describe('agent mark pairs (TC1)', () => {
  const has = (fg: string, bg: string, kind: string) =>
    PAIRS.some((p) => p.fg === fg && p.bg === bg && p.kind === kind);

  it("checks Claude's bare logo at 3:1 on every page background", () => {
    for (const bg of ['--bg', '--surface', '--sunken'])
      expect(has('--agent-claude', bg, 'ui')).toBe(true);
  });

  it("checks Codex's plate row: the gradient's deep stop on the plate at 3:1, the light stops exempt with a reason", () => {
    expect(has('--agent-codex-3', '--agent-codex-plate', 'ui')).toBe(true);
    for (const fg of ['--agent-codex-1', '--agent-codex-2']) {
      expect(EXEMPTIONS.some((e) => e.fg === fg && e.bg === '--agent-codex-plate')).toBe(true);
    }
  });

  it('drops the letter pairs: no token is checked against a letter colour any more', () => {
    expect(PAIRS.some((p) => p.fg === '--on-glyph' && p.bg.startsWith('--agent-'))).toBe(false);
  });
});

describe('declared pairs and exemptions', () => {
  it('names only existing tokens, with a reason for every pair', () => {
    for (const p of PAIRS) {
      expect(known.has(p.fg), `${p.fg} unknown`).toBe(true);
      expect(known.has(p.bg), `${p.bg} unknown`).toBe(true);
      expect(p.why.trim().length, `${p.fg} on ${p.bg}`).toBeGreaterThan(0);
    }
  });

  it('gives every exemption existing tokens and a reason', () => {
    expect(EXEMPTIONS.length).toBeGreaterThan(0);
    for (const e of EXEMPTIONS) {
      expect(known.has(e.fg), `${e.fg} unknown`).toBe(true);
      expect(known.has(e.bg), `${e.bg} unknown`).toBe(true);
      expect(e.reason.trim().length, `${e.fg} on ${e.bg}`).toBeGreaterThan(0);
    }
  });

  it('never exempts a pair that is also declared', () => {
    const clashes = EXEMPTIONS.flatMap((e) =>
      PAIRS.filter(
        (p) => p.fg === e.fg && p.bg === e.bg && (e.kind === undefined || e.kind === p.kind),
      ).map((p) => `${p.fg} on ${p.bg} (${p.kind})`),
    );
    expect(clashes).toEqual([]);
  });

  it('has no duplicate pairs', () => {
    const keys = PAIRS.map((p) => `${p.fg}|${p.bg}|${p.kind}`);
    expect(new Set(keys).size).toBe(keys.length);
  });

  it('declares only opaque colours in pairs', () => {
    // evaluateContrast throws on a translucent colour; reaching here means none are used.
    expect(evaluateContrast(tokensCss).every((r) => Number.isFinite(r.ratio))).toBe(true);
  });
});
