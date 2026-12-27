import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { THEME_STORAGE_KEY, applyThemePreference, readThemePreference } from './theme';

function resetRoot(): void {
  document.documentElement.removeAttribute('data-theme');
  document.documentElement.style.colorScheme = '';
}

beforeEach(() => {
  localStorage.clear();
  resetRoot();
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe('THEME_STORAGE_KEY', () => {
  it('is wrapt.theme (the inline pre-paint script reads the same key)', () => {
    expect(THEME_STORAGE_KEY).toBe('wrapt.theme');
  });
});

describe('readThemePreference', () => {
  it.each([
    ['light', 'light'],
    ['dark', 'dark'],
    ['system', 'system'],
    ['', 'system'],
    ['LIGHT', 'system'],
    ['garbage', 'system'],
  ])('maps stored %j to %s', (stored, expected) => {
    localStorage.setItem(THEME_STORAGE_KEY, stored);
    expect(readThemePreference()).toBe(expected);
  });

  it('is system when nothing is stored', () => {
    expect(readThemePreference()).toBe('system');
  });

  it('is system when storage throws', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('denied');
    });
    expect(readThemePreference()).toBe('system');
  });
});

describe('applyThemePreference', () => {
  it.each(['light', 'dark'] as const)(
    'sets data-theme, color-scheme and storage for %s',
    (pref) => {
      applyThemePreference(pref);
      const root = document.documentElement;
      expect(root.getAttribute('data-theme')).toBe(pref);
      expect(root.style.colorScheme).toBe(pref);
      expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe(pref);
      expect(readThemePreference()).toBe(pref);
    },
  );

  it('removes data-theme, color-scheme and the stored key for system', () => {
    applyThemePreference('dark');
    applyThemePreference('system');
    const root = document.documentElement;
    expect(root.hasAttribute('data-theme')).toBe(false);
    expect(root.style.colorScheme).toBe('');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBeNull();
  });

  it('leaves storage untouched with persist: false', () => {
    localStorage.setItem(THEME_STORAGE_KEY, 'light');
    applyThemePreference('dark', { persist: false });
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('light');
    applyThemePreference('system', { persist: false });
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('light');
  });

  it('applies to a custom root', () => {
    const el = document.createElement('div');
    applyThemePreference('dark', { root: el, persist: false });
    expect(el.getAttribute('data-theme')).toBe('dark');
    expect(el.style.colorScheme).toBe('dark');
    expect(document.documentElement.hasAttribute('data-theme')).toBe(false);
  });

  it('does not throw when storage throws', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota');
    });
    vi.spyOn(Storage.prototype, 'removeItem').mockImplementation(() => {
      throw new Error('denied');
    });
    expect(() => {
      applyThemePreference('dark');
    }).not.toThrow();
    expect(() => {
      applyThemePreference('system');
    }).not.toThrow();
    expect(document.documentElement.hasAttribute('data-theme')).toBe(false);
  });
});
