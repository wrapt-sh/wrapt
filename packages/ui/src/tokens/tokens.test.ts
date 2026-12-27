import { describe, expect, it } from 'vitest';
import tokensCss from '../tokens.css?raw';
import { parseTokenBlocks } from './parse';

const blocks = parseTokenBlocks(tokensCss);
const root = blocks.root;

/** ADR-0022 Tokens table (mockup names) plus the additions in the plan, section 4.2. */
const REQUIRED = [
  // Surfaces, text, lines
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
  // Brand
  '--accent',
  '--accent-soft',
  '--accent-ink',
  '--primary',
  '--primary-hover',
  '--on-primary',
  // Rail (UR1)
  '--chrome',
  '--rail-on',
  '--ink-strong',
  // Semantic
  '--good',
  '--good-ink',
  '--warn',
  '--warn-ink',
  '--bad',
  '--bad-ink',
  // Status
  '--st-backlog',
  '--st-todo',
  '--st-doing',
  '--st-review',
  '--st-done',
  '--pri-urgent',
  // Data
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
  // Media
  '--term-bg',
  '--term-fg',
  '--term-dim',
  '--stage-bg',
  '--stage-fg',
  '--stage-dim',
  // Avatars
  '--av-l',
  '--av-c',
  '--av-fg',
  // Shape, elevation
  '--r-xs',
  '--r-sm',
  '--r',
  '--r-lg',
  '--shadow',
  '--shadow-sm',
  '--btn-shadow',
  // Type
  '--font',
  '--mono',
  '--lh',
  '--fs-2xs',
  '--fs-xs',
  '--fs-sm',
  '--fs-md',
  '--fs-base',
  '--fs-lg',
  '--fs-xl',
  '--fs-2xl',
  '--ls-body',
  '--ls-heading',
  '--ls-eyebrow',
  // Density
  '--control-h',
  '--control-h-sm',
  '--row-h',
  '--bar-h',
  // Layers
  '--z-scrim',
  '--z-drawer',
  '--z-overlay',
  '--z-dialog',
  '--z-popover',
  '--z-toast',
  // Motion
  '--dur-fast',
  '--dur',
  '--ease',
  // Additions
  '--line-control',
  '--ring-focus',
  '--on-glyph',
  '--brand-1',
  '--brand-2',
  '--brand-3',
  '--logo-edge',
  '--logo-ground',
  '--logo-fold',
  '--logo-face',
  '--agent-claude',
  // Codex's logo (TC1): the three gradient stops and the white plate
  '--agent-codex-1',
  '--agent-codex-2',
  '--agent-codex-3',
  '--agent-codex-plate',
];

const ANSI = [
  'black',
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

describe('tokens.css structure', () => {
  it('declares every required token in :root', () => {
    const missing = REQUIRED.filter((t) => !(t in root));
    expect(missing).toEqual([]);
  });

  it('declares all 16 --ansi-* tokens', () => {
    expect(ANSI).toHaveLength(16);
    expect(ANSI.filter((t) => !(t in root))).toEqual([]);
    expect(Object.keys(root).filter((t) => t.startsWith('--ansi-'))).toHaveLength(16);
  });

  it('has the --fg-3 values in light and in both dark blocks (UR1)', () => {
    expect(root['--fg-3']).toBe('#6d6d6a');
    expect(blocks.darkMedia['--fg-3']).toBe('#8c8c88');
    expect(blocks.darkForced['--fg-3']).toBe('#8c8c88');
  });

  it('has the rail tokens --chrome and --rail-on in light and in both dark blocks (UR1)', () => {
    expect([root['--chrome'], root['--rail-on']]).toEqual(['#f3f3f2', '#e3e3e1']);
    for (const block of [blocks.darkMedia, blocks.darkForced]) {
      expect([block['--chrome'], block['--rail-on']]).toEqual(['#121212', '#2c2c2c']);
    }
  });

  it('has --ink-strong: the text colour as is in light, white in both dark blocks (UR1)', () => {
    expect(root['--ink-strong']).toBe('#1a1a19');
    expect(blocks.darkMedia['--ink-strong']).toBe('#ffffff');
    expect(blocks.darkForced['--ink-strong']).toBe('#ffffff');
  });

  it("has Codex's logo colours in light and in both dark blocks, and no letter background (TC1)", () => {
    const codex = ['--agent-codex-1', '--agent-codex-2', '--agent-codex-3', '--agent-codex-plate'];
    expect(codex.map((t) => root[t])).toEqual(['#b1a7ff', '#7a9dff', '#3941ff', '#ffffff']);
    for (const block of [blocks.darkMedia, blocks.darkForced]) {
      expect(codex.map((t) => block[t])).toEqual(['#b1a7ff', '#7a9dff', '#3941ff', '#ffffff']);
    }
    // The CC and CX letters are gone, and with them the CX background.
    expect(root['--agent-codex']).toBeUndefined();
  });

  it("has the console tab bar's colours in light and in both dark blocks (OS5c-3)", () => {
    const bar = ['--term-bar', '--term-line', '--term-pill', '--term-pill-hover', '--term-pill-on'];
    expect(bar.map((t) => root[t])).toEqual([
      '#1b1c20',
      '#26282d',
      'rgba(255, 255, 255, 0.04)',
      'rgba(255, 255, 255, 0.08)',
      'rgba(255, 255, 255, 0.15)',
    ]);
    for (const block of [blocks.darkMedia, blocks.darkForced]) {
      expect([block['--term-bar'], block['--term-line']]).toEqual(['#121315', '#1e2023']);
    }
  });

  it('declares the density, layer and motion values of the ADR', () => {
    expect(root['--control-h']).toBe('28px');
    expect(root['--control-h-sm']).toBe('24px');
    expect(root['--row-h']).toBe('40px');
    expect(root['--bar-h']).toBe('44px');
    expect(root['--z-toast']).toBe('60');
    expect(root['--dur-fast']).toBe('150ms');
    expect(root['--dur']).toBe('200ms');
    expect(root['--r-lg']).toBe('12px');
  });

  it('only sets tokens in a dark block that exist in :root', () => {
    for (const block of [blocks.darkMedia, blocks.darkForced]) {
      expect(Object.keys(block).filter((t) => !(t in root))).toEqual([]);
    }
  });

  it('declares exactly the same properties and values in the two dark blocks', () => {
    expect(blocks.darkMedia).toEqual(blocks.darkForced);
    expect(Object.keys(blocks.darkMedia).length).toBeGreaterThan(10);
    expect(blocks.darkMediaColorScheme).toBe('dark');
    expect(blocks.darkForcedColorScheme).toBe('dark');
  });

  it('zeroes every --dur* token under prefers-reduced-motion', () => {
    const durations = Object.keys(root).filter((t) => t.startsWith('--dur'));
    expect(durations.length).toBeGreaterThanOrEqual(2);
    for (const t of durations) expect(blocks.reducedMotion[t]).toBe('0ms');
  });

  it('defines no Tailwind theme-namespace name except --shadow-sm', () => {
    // --shadow-sm is named by ADR-0022 and ported verbatim from the mockup. The generator maps it
    // by the same name (theme.gen.css: --shadow-sm: var(--shadow-sm) is never emitted; the build
    // test proves shadow-sm resolves to var(--shadow-sm)). --shadow (no suffix) is outside the namespace.
    const allowed = new Set(['--shadow-sm']);
    const namespaces = [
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
    const all = new Set([
      ...Object.keys(root),
      ...Object.keys(blocks.darkMedia),
      ...Object.keys(blocks.darkForced),
      ...Object.keys(blocks.reducedMotion),
    ]);
    const offenders = [...all].filter(
      (t) => !allowed.has(t) && namespaces.some((ns) => t.startsWith(`--${ns}-`)),
    );
    expect(offenders).toEqual([]);
    expect(root['--shadow-sm']).toBeDefined();
  });

  it('never sets a shadow token to `none`, in either theme (a `none` breaks box-shadow lists that combine shadow-sm with rings)', () => {
    const themes = {
      light: root,
      'dark (media)': { ...root, ...blocks.darkMedia },
      'dark (forced)': { ...root, ...blocks.darkForced },
    };
    for (const [theme, tokens] of Object.entries(themes)) {
      for (const name of ['--shadow', '--shadow-sm', '--btn-shadow']) {
        expect(tokens[name], `${name} in ${theme}`).toBeDefined();
        expect(tokens[name]?.trim(), `${name} in ${theme}`).not.toBe('none');
      }
    }
  });
});
