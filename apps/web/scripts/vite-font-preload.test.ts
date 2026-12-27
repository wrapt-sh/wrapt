import { describe, expect, it } from 'vitest';
import { fontPreloadTags } from '../vite-font-preload.ts';

const both = [
  'assets/index-abc.js',
  'assets/inter-latin-opsz-normal-X1y2.woff2',
  'assets/inter-latin-ext-opsz-normal-Zz.woff2',
  'assets/jetbrains-mono-latin-wght-normal-Q9.woff2',
];

describe('fontPreloadTags', () => {
  it('returns one preload tag per required font with crossorigin', () => {
    const tags = fontPreloadTags(both, '/');
    expect(tags).toHaveLength(2);
    expect(tags.map((t) => t.attrs?.href)).toEqual([
      '/assets/inter-latin-opsz-normal-X1y2.woff2',
      '/assets/jetbrains-mono-latin-wght-normal-Q9.woff2',
    ]);
    for (const tag of tags) {
      expect(tag.tag).toBe('link');
      expect(tag.injectTo).toBe('head');
      expect(tag.attrs).toMatchObject({
        rel: 'preload',
        as: 'font',
        type: 'font/woff2',
        crossorigin: '',
      });
    }
  });

  it('honours a base path', () => {
    const tags = fontPreloadTags(both, '/app/');
    expect(tags[0]?.attrs?.href).toBe('/app/assets/inter-latin-opsz-normal-X1y2.woff2');
  });

  it('throws when the Inter latin file is missing', () => {
    expect(() =>
      fontPreloadTags(
        both.filter((f) => !f.includes('/inter-latin-opsz')),
        '/',
      ),
    ).toThrow(/inter-latin-opsz-normal/);
  });

  it('throws when the JetBrains Mono latin file is missing', () => {
    expect(() =>
      fontPreloadTags(
        both.filter((f) => !f.includes('jetbrains')),
        '/',
      ),
    ).toThrow(/jetbrains-mono-latin-wght-normal/);
  });
});
