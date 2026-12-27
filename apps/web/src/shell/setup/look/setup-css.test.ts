import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

const css = readFileSync(resolve(import.meta.dirname, 'setup.css'), 'utf8');

const tokens = readFileSync(
  resolve(import.meta.dirname, '../../../../../../packages/ui/src/tokens.css'),
  'utf8',
);

describe('the look of setup', () => {
  it('uses only colours that tokens.css has, and leaves none of them unused', () => {
    const names = (text: string, pattern: RegExp) =>
      [...new Set([...text.matchAll(pattern)].map((m) => m[1]))].sort();
    expect(names(css, /var\((--ob3-[\w-]+)/g)).toEqual(names(tokens, /^\s*(--ob3-[\w-]+):/gm));
  });

  it('never uses light-dark(), which needs a colour scheme the app does not declare', () => {
    expect(css).not.toContain('light-dark(');
  });

  it('keeps every rule under the setup classes', () => {
    const outside = [...css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/([^{}]+)\{/g)]
      .map((m) => (m[1] ?? '').trim())
      .filter((s) => !s.startsWith('@') && !/^(from|to|[\d.]+%)/.test(s))
      .flatMap((s) => s.split(/,(?![^(]*\))/))
      .filter((s) => !s.includes('.ob3'));
    expect(outside).toEqual([]);
  });
});
