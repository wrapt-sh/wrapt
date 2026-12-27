import { THEME_STORAGE_KEY, applyThemePreference } from '@wrapt/ui';
import { act, renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { useThemePreference } from './theme-store';

vi.mock('@wrapt/ui', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@wrapt/ui')>();
  return { ...actual, applyThemePreference: vi.fn(actual.applyThemePreference) };
});

afterEach(() => {
  vi.mocked(applyThemePreference).mockClear();
  localStorage.clear();
  document.documentElement.removeAttribute('data-theme');
  document.documentElement.style.colorScheme = '';
});

describe('theme store, cross-tab', () => {
  it('a storage event for the theme key updates the page and the store value', () => {
    const { result } = renderHook(() => useThemePreference());
    expect(result.current).toBe('system');
    act(() => {
      // Another tab wrote the preference.
      localStorage.setItem(THEME_STORAGE_KEY, 'dark');
      window.dispatchEvent(
        new StorageEvent('storage', { key: THEME_STORAGE_KEY, newValue: 'dark' }),
      );
    });
    expect(result.current).toBe('dark');
    expect(document.documentElement.dataset['theme']).toBe('dark');
  });

  it('a storage event for another key changes nothing', () => {
    renderHook(() => useThemePreference());
    act(() => {
      localStorage.setItem(THEME_STORAGE_KEY, 'dark');
      window.dispatchEvent(new StorageEvent('storage', { key: 'other', newValue: 'x' }));
    });
    expect(document.documentElement.dataset['theme']).toBeUndefined();
  });
});

describe('theme store, one listener', () => {
  it('applies the preference once per storage event however many components read it', () => {
    const first = renderHook(() => useThemePreference());
    const second = renderHook(() => useThemePreference());
    vi.mocked(applyThemePreference).mockClear();
    act(() => {
      localStorage.setItem(THEME_STORAGE_KEY, 'dark');
      window.dispatchEvent(
        new StorageEvent('storage', { key: THEME_STORAGE_KEY, newValue: 'dark' }),
      );
    });
    expect(applyThemePreference).toHaveBeenCalledTimes(1);
    expect(first.result.current).toBe('dark');
    expect(second.result.current).toBe('dark');
  });

  it('removes its window listener when the last reader unmounts', () => {
    const add = vi.spyOn(window, 'addEventListener');
    const remove = vi.spyOn(window, 'removeEventListener');
    const first = renderHook(() => useThemePreference());
    const second = renderHook(() => useThemePreference());
    const adds = add.mock.calls.filter(([type]) => type === 'storage').length;
    expect(adds).toBe(1);
    first.unmount();
    expect(remove.mock.calls.filter(([type]) => type === 'storage')).toHaveLength(0);
    second.unmount();
    expect(remove.mock.calls.filter(([type]) => type === 'storage')).toHaveLength(1);
    add.mockRestore();
    remove.mockRestore();
  });
});
