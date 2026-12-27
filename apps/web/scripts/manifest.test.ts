import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { themeColorTags } from '../vite-pwa.ts';
import { inlineScripts, hashOf } from './csp-hash.ts';

const web = join(import.meta.dirname, '..');
const pwaDir = join(web, 'pwa');
const tokens = readFileSync(join(web, '..', '..', 'packages', 'ui', 'src', 'tokens.css'), 'utf8');
const html = readFileSync(join(web, 'index.html'), 'utf8');

interface Icon {
  src: string;
  sizes: string;
  type: string;
  purpose: string;
}
const manifest = JSON.parse(readFileSync(join(pwaDir, 'manifest.webmanifest'), 'utf8')) as {
  name: string;
  display: string;
  start_url: string;
  scope: string;
  theme_color: string;
  background_color: string;
  icons: Icon[];
};

/** The `--chrome` values of tokens.css: light (the `:root` block) and dark (the first dark block). */
function chromeTokens(): { light: string; dark: string } {
  const values = [...tokens.matchAll(/--chrome:\s*(#[0-9a-fA-F]{6})\s*;/g)].map((m) =>
    (m[1] ?? '').toLowerCase(),
  );
  const [light, dark] = values;
  if (light === undefined || dark === undefined)
    throw new Error('--chrome not found in tokens.css');
  return { light, dark };
}

/** Width and height from a PNG's IHDR chunk. */
function pngSize(file: string): { width: number; height: number } {
  const bytes = readFileSync(file);
  expect(bytes.subarray(1, 4).toString('latin1')).toBe('PNG');
  return { width: bytes.readUInt32BE(16), height: bytes.readUInt32BE(20) };
}

describe('manifest.webmanifest', () => {
  it('is an installable standalone app at the root', () => {
    expect(manifest.name).toBe('Wrapt');
    expect(manifest.display).toBe('standalone');
    expect(manifest.start_url).toBe('/');
    expect(manifest.scope).toBe('/');
  });

  it('lists icons that exist with the declared pixel sizes, one of them maskable', () => {
    expect(manifest.icons.length).toBeGreaterThanOrEqual(3);
    for (const icon of manifest.icons) {
      const [w, h] = icon.sizes.split('x').map(Number);
      expect(pngSize(join(pwaDir, icon.src.replace(/^\//, '')))).toEqual({ width: w, height: h });
    }
    expect(manifest.icons.some((i) => i.purpose === 'maskable' && i.sizes === '512x512')).toBe(
      true,
    );
    expect(manifest.icons.some((i) => i.purpose === 'any' && i.sizes === '192x192')).toBe(true);
    expect(manifest.icons.some((i) => i.purpose === 'any' && i.sizes === '512x512')).toBe(true);
  });

  it('has an apple-touch-icon of 180 by 180', () => {
    expect(pngSize(join(pwaDir, 'apple-touch-icon.png'))).toEqual({ width: 180, height: 180 });
  });

  it('uses the light --chrome token for theme and background colour', () => {
    const { light } = chromeTokens();
    expect(manifest.theme_color.toLowerCase()).toBe(light);
    expect(manifest.background_color.toLowerCase()).toBe(light);
  });
});

describe('index.html head', () => {
  it('links the manifest and the apple touch icon', () => {
    expect(html).toContain('<link rel="manifest" href="/manifest.webmanifest" />');
    expect(html).toContain('<link rel="apple-touch-icon" href="/apple-touch-icon.png" />');
  });

  it('links the Ribbon W favicon (SVG first, a 32 px PNG as the fallback)', () => {
    expect(html).toContain('<link rel="icon" href="/favicon.svg" type="image/svg+xml" />');
    expect(html).toContain(
      '<link rel="icon" href="/favicon-32.png" type="image/png" sizes="32x32" />',
    );
    expect(pngSize(join(pwaDir, 'favicon-32.png'))).toEqual({ width: 32, height: 32 });
    expect(readFileSync(join(pwaDir, 'favicon.svg'), 'utf8')).toContain('#8ea2f0');
  });

  it('gets a theme-color meta per scheme from the --chrome tokens at build time', () => {
    const { light, dark } = chromeTokens();
    expect(html).not.toContain('theme-color');
    expect(themeColorTags(tokens).map((t) => t.attrs)).toEqual([
      { name: 'theme-color', content: light, media: '(prefers-color-scheme: light)' },
      { name: 'theme-color', content: dark, media: '(prefers-color-scheme: dark)' },
    ]);
  });

  it('extends the viewport to the notch and asks for iOS standalone mode', () => {
    expect(html).toMatch(/<meta name="viewport" content="[^"]*viewport-fit=cover[^"]*" \/>/);
    expect(html).toContain('<meta name="apple-mobile-web-app-capable" content="yes" />');
  });

  it('keeps the inline theme script byte for byte (its CSP hash is recorded in csp.json)', () => {
    const csp = JSON.parse(readFileSync(join(web, 'csp.json'), 'utf8')) as {
      'script-src': string[];
    };
    const bodies = inlineScripts(html);
    expect(bodies).toHaveLength(1);
    expect(csp['script-src']).toContain(hashOf(bodies[0] ?? ''));
  });
});
