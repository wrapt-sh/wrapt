import { describe, expect, it } from 'vitest';
import { typeColor } from './type-color';

const seeded = [
  ['dev', '#5E6AD2', 'var(--s1)'],
  ['mkt', '#D59748', 'var(--s2)'],
  ['sales', '#45A887', 'var(--s3)'],
  ['ab', '#A86BC2', 'var(--s4)'],
  ['infra', '#5A94C5', 'var(--s5)'],
  ['harness', '#C66A80', 'var(--s6)'],
] as const;

describe('typeColor (D35)', () => {
  it.each(seeded)('maps the unchanged %s seed colour to its mockup token', (key, color, token) => {
    expect(typeColor({ key, color })).toBe(token);
    expect(typeColor({ key, color: color.toLowerCase() })).toBe(token);
  });

  it.each(seeded)('preserves an administrator’s recolour of %s', (key) => {
    expect(typeColor({ key, color: '#AbC' })).toBe('#AbC');
    expect(typeColor({ key, color: '#123456' })).toBe('#123456');
    expect(typeColor({ key, color: 'var(--s4)' })).toBe('var(--s4)');
  });

  it.each(['#abc', '#A1b2C3', '#5E6AD2', 'var(--s1)', 'var(--s6)'])(
    'uses another type’s stored %s',
    (color) => {
      expect(typeColor({ key: 'research', color })).toBe(color);
    },
  );

  it.each([
    '',
    'red',
    '#abcd',
    '#12345678',
    'var(--fg)',
    'var(--s0)',
    'var(--s7)',
    'url(https://paint.example/a)',
    '#abc; color:red',
  ])('falls back for an invalid or unsupported colour %s', (color) => {
    expect(typeColor({ key: 'dev', color })).toBe('var(--fg-3)');
    expect(typeColor({ key: 'research', color })).toBe('var(--fg-3)');
  });
});
