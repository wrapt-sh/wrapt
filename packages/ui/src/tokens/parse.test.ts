import { describe, expect, it } from 'vitest';
import { parseTokenBlocks, resolveTheme, resolveVars } from './parse';

const FIXTURE = `
/* a comment with { braces } and --not-a-token: 1; */
:root {
  --a: #111;
  --b: var(--a);
  --c: 1px solid var(--b);
  --shadow: 0 0 1px rgba(0, 0, 0, 0.1), 0 2px 4px rgba(0, 0, 0, 0.2);
}
@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --a: #eee;
    color-scheme: dark;
  }
}
:root[data-theme="dark"] {
  --a: #eee;
  color-scheme: dark;
}
@media (prefers-reduced-motion: reduce) {
  :root {
    --dur: 0ms;
  }
}
`;

describe('parseTokenBlocks', () => {
  const blocks = parseTokenBlocks(FIXTURE);
  it('reads the four blocks', () => {
    expect(blocks.root['--a']).toBe('#111');
    expect(blocks.darkMedia['--a']).toBe('#eee');
    expect(blocks.darkForced['--a']).toBe('#eee');
    expect(blocks.reducedMotion['--dur']).toBe('0ms');
  });
  it('keeps commas inside values and ignores comments', () => {
    expect(blocks.root['--shadow']).toBe(
      '0 0 1px rgba(0, 0, 0, 0.1), 0 2px 4px rgba(0, 0, 0, 0.2)',
    );
    expect(blocks.root['--not-a-token']).toBeUndefined();
  });
  it('keeps non-custom declarations such as color-scheme out of the token maps', () => {
    expect(blocks.darkMedia['color-scheme']).toBeUndefined();
    expect(blocks.darkMediaColorScheme).toBe('dark');
    expect(blocks.darkForcedColorScheme).toBe('dark');
  });
});

describe('resolveTheme and resolveVars', () => {
  const blocks = parseTokenBlocks(FIXTURE);
  it('light is :root, resolved', () => {
    const light = resolveTheme(blocks, 'light');
    expect(light['--a']).toBe('#111');
    expect(light['--b']).toBe('#111');
    expect(light['--c']).toBe('1px solid #111');
  });
  it('dark overlays the dark block on :root', () => {
    const dark = resolveTheme(blocks, 'dark');
    expect(dark['--a']).toBe('#eee');
    expect(dark['--b']).toBe('#eee');
    expect(dark['--shadow']).toBe(blocks.root['--shadow']);
  });
  it('throws on an unknown var', () => {
    expect(() => resolveVars('var(--nope)', {})).toThrow(/--nope/);
  });
  it('uses a var() fallback when the variable is missing', () => {
    expect(resolveVars('var(--nope, 3px)', {})).toBe('3px');
  });
  it('throws on a cycle', () => {
    expect(() => resolveVars('var(--x)', { '--x': 'var(--y)', '--y': 'var(--x)' })).toThrow(
      /cycle/,
    );
  });
});
