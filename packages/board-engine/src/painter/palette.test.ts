import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import {
  DARK_THEME,
  LIGHT_THEME,
  STICKY_COLORS,
  STICKY_WHITE_TEXT,
  isDarkColor,
  resolveColor,
  textColorOn,
} from './palette.ts';

/** The first `:root` block and the forced-dark block of packages/ui tokens.css, as name to value. */
function uiTokens(): { light: Record<string, string>; dark: Record<string, string> } | null {
  let css = '';
  try {
    css = readFileSync(new URL('../../../ui/src/tokens.css', import.meta.url), 'utf8');
  } catch {
    return null; // checked out without packages/ui
  }
  css = css.replace(/\/\*[\s\S]*?\*\//g, '');
  const read = (head: RegExp) => {
    const body = head.exec(css)?.[1] ?? '';
    return Object.fromEntries(
      [...body.matchAll(/(--[\w-]+):\s*([^;]+);/g)].map((m) => [m[1], (m[2] ?? '').trim()]),
    ) as Record<string, string>;
  };
  const light = read(/^:root\s*\{([^}]*)\}/m);
  const dark = { ...light, ...read(/^:root\[data-theme=['"]dark['"]\]\s*\{([^}]*)\}/m) };
  return { light, dark };
}

describe('palette follows the UR1 tokens', () => {
  const ui = uiTokens();
  const MAP: Record<string, string> = {
    ink: '--fg',
    muted: '--fg-2',
    subtle: '--fg-3',
    line: '--line',
    line2: '--line-2',
    surface: '--surface',
    sunken: '--sunken',
    bg: '--bg',
    accent: '--accent',
    accentSoft: '--accent-soft',
    frame: '--sunken',
    frameLine: '--line-2',
  };
  for (const [name, theme] of [
    ['light', LIGHT_THEME],
    ['dark', DARK_THEME],
  ] as const) {
    it(`${name}: the Canvas colours equal the CSS tokens`, () => {
      if (!ui) return;
      const tokens = ui[name];
      for (const [key, cssName] of Object.entries(MAP))
        expect(theme.tokens[key], `${key} vs ${cssName}`).toBe(tokens[cssName]);
      expect(theme.background).toBe(tokens['--bg']);
      expect(theme.fallback).toBe(tokens['--fg-2']);
    });
  }
});

describe('palette', () => {
  it('has the reference colours of the design', () => {
    expect(STICKY_COLORS).toEqual({
      gray: '#e3e4e8',
      light_yellow: '#fdf3a7',
      yellow: '#f6cf40',
      orange: '#f9a35c',
      light_green: '#d2f1a3',
      green: '#93d35a',
      dark_green: '#2fae90',
      cyan: '#5fd3da',
      light_pink: '#f7cde0',
      pink: '#f27fb0',
      violet: '#c996e4',
      red: '#ee7585',
      light_blue: '#b4d4f6',
      blue: '#6fb4f2',
      dark_blue: '#5679d8',
      black: '#3a3c43',
    });
    expect([...STICKY_WHITE_TEXT].sort()).toEqual([
      'black',
      'dark_blue',
      'dark_green',
      'pink',
      'red',
      'violet',
    ]);
  });

  it('resolves tokens, passes colours through and falls back', () => {
    expect(resolveColor(LIGHT_THEME, 'yellow')).toBe('#f6cf40');
    expect(resolveColor(LIGHT_THEME, 'ink')).toBe('#1a1a19');
    expect(resolveColor(DARK_THEME, 'ink')).toBe('#ececea');
    expect(resolveColor(LIGHT_THEME, '#abc')).toBe('#abc');
    expect(resolveColor(LIGHT_THEME, 'rgb(1, 2, 3)')).toBe('rgb(1, 2, 3)');
    expect(resolveColor(LIGHT_THEME, 'none')).toBe('transparent');
    expect(resolveColor(LIGHT_THEME, 'nonsense')).toBe(LIGHT_THEME.fallback);
    expect(resolveColor(LIGHT_THEME, 'nonsense', '#123456')).toBe('#123456');
    expect(resolveColor(LIGHT_THEME, 42, '#123456')).toBe('#123456');
    expect(resolveColor(LIGHT_THEME, 'constructor', '#123456')).toBe('#123456');
  });

  it('picks white text on dark fills', () => {
    expect(textColorOn(LIGHT_THEME, 'black')).toBe('#ffffff');
    expect(textColorOn(LIGHT_THEME, 'dark_green')).toBe('#ffffff');
    expect(textColorOn(LIGHT_THEME, 'light_yellow')).toBe('#1b1c1f');
    expect(textColorOn(DARK_THEME, 'light_yellow')).toBe('#1b1c1f');
    expect(textColorOn(LIGHT_THEME, '#101010')).toBe('#ffffff');
    expect(textColorOn(LIGHT_THEME, 'surface')).toBe('#1a1a19');
    expect(isDarkColor('#fff')).toBe(false);
    expect(isDarkColor('#000')).toBe(true);
    expect(isDarkColor('red')).toBe(false);
  });
});
