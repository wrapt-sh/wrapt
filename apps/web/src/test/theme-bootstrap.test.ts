import { THEME_STORAGE_KEY } from '@wrapt/ui';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import html from '../../index.html?raw';

function inlineScript(): string {
  const match = /<script>([\s\S]*?)<\/script>/.exec(html);
  if (!match?.[1]) throw new Error('index.html has no inline script');
  return match[1];
}

function runScript() {
  // The script is the pre-paint bootstrap; run it against the jsdom document.
  // eslint-disable-next-line @typescript-eslint/no-implied-eval -- the test runs the page's own inline script
  const bootstrap = new Function(inlineScript()) as () => void;
  bootstrap();
}

describe('theme bootstrap (index.html inline script)', () => {
  beforeEach(() => {
    localStorage.clear();
    document.documentElement.removeAttribute('data-theme');
    document.documentElement.style.colorScheme = '';
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it.each(['light', 'dark'])('applies a stored %s theme', (theme) => {
    localStorage.setItem(THEME_STORAGE_KEY, theme);
    runScript();
    expect(document.documentElement.getAttribute('data-theme')).toBe(theme);
    expect(document.documentElement.style.colorScheme).toBe(theme);
  });

  it.each([['system'], ['garbage'], [null]])('leaves System alone for %s', (stored) => {
    if (stored !== null) localStorage.setItem(THEME_STORAGE_KEY, stored);
    runScript();
    expect(document.documentElement.hasAttribute('data-theme')).toBe(false);
    expect(document.documentElement.style.colorScheme).toBe('');
  });

  it('does not throw when storage throws', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    expect(() => {
      runScript();
    }).not.toThrow();
    expect(document.documentElement.hasAttribute('data-theme')).toBe(false);
  });

  it('uses the same storage key as @wrapt/ui', () => {
    expect(inlineScript()).toContain(`getItem('${THEME_STORAGE_KEY}')`);
  });

  it('declares color-scheme for the browser canvas', () => {
    expect(html).toContain('<meta name="color-scheme" content="light dark" />');
  });

  it('runs before the app script', () => {
    expect(html.indexOf('<script>')).toBeLessThan(html.indexOf('type="module"'));
  });
});
