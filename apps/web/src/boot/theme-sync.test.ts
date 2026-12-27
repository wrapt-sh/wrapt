import { THEME_STORAGE_KEY } from '@wrapt/ui';
import { onlineManager } from '@tanstack/react-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Preferences, PreferencesPatchBody } from '@wrapt/api-client/platform';
import { ApiError } from '@wrapt/api-client/query';
import { createStubApi } from '@/data/api';
import { defaultPreferences } from '@/mocks/state';
import { takeNotifications } from '@/data/notify';
import { createMaintenanceStore } from '@/shell/system/maintenance-store';
import { applyBootstrapTheme, saveThemePreference } from './theme-sync';
import { makeLayer } from '@/test/data-layer';
import { getDataLayer, setDataLayer } from '@/data/current';

beforeEach(() => {
  makeLayer();
  localStorage.clear();
  document.documentElement.removeAttribute('data-theme');
  takeNotifications();
});
afterEach(() => {
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  onlineManager.setOnline(true);
});

describe('applyBootstrapTheme (D7)', () => {
  it('overrides the stored preference and writes it to storage', () => {
    localStorage.setItem(THEME_STORAGE_KEY, 'light');
    applyBootstrapTheme({ preferences: defaultPreferences({ theme: 'dark', version: 2 }) });
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark');
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
  });

  it('clears the stored value when the server says system', () => {
    localStorage.setItem(THEME_STORAGE_KEY, 'dark');
    applyBootstrapTheme({ preferences: defaultPreferences({ theme: 'system', version: 2 }) });
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBeNull();
  });

  it('leaves storage alone when the user has saved no preferences (version 1, defaults)', () => {
    localStorage.setItem(THEME_STORAGE_KEY, 'light');
    applyBootstrapTheme({ preferences: defaultPreferences() });
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('light');
  });
});

describe('saveThemePreference (D7, D20)', () => {
  it('applies at once, then PATCHes through the guard', async () => {
    const savePreferences = vi.fn((body: PreferencesPatchBody) =>
      Promise.resolve(defaultPreferences({ theme: body.theme ?? 'system' })),
    );
    const pending = saveThemePreference(createStubApi({ savePreferences }), 'dark');
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark');
    expect(await pending).toBe('saved');
    expect(savePreferences).toHaveBeenCalledWith(
      { theme: 'dark' },
      { idempotencyKey: expect.stringMatching(/^[0-9A-HJKMNP-TV-Z]{26}$/) as string },
    );
    expect(takeNotifications()).toEqual([]);
  });

  it('keeps the local choice and toasts an error when the save fails', async () => {
    const savePreferences = vi.fn(() =>
      Promise.reject(new ApiError({ kind: 'server', status: 500 })),
    );
    expect(await saveThemePreference(createStubApi({ savePreferences }), 'light')).toBe('failed');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('light');
    expect(takeNotifications()).toEqual([
      expect.objectContaining({ title: "Couldn't save your theme" }),
    ]);
  });

  it('offline: applies, sends nothing and says it is saved on this device only', async () => {
    onlineManager.setOnline(false);
    const savePreferences = vi.fn(() => Promise.resolve(defaultPreferences()));
    expect(await saveThemePreference(createStubApi({ savePreferences }), 'dark')).toBe('local');
    expect(savePreferences).not.toHaveBeenCalled();
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark');
    expect(takeNotifications()).toEqual([
      expect.objectContaining({ title: 'Saved on this device only' }),
    ]);
  });

  it('read-only maintenance: nothing is sent either', async () => {
    const maintenance = createMaintenanceStore();
    maintenance.getState().setMaintenance({ read_only: true });
    const savePreferences = vi.fn(() => Promise.resolve(defaultPreferences()));
    const result = await saveThemePreference(createStubApi({ savePreferences }), 'dark', {
      maintenance,
    });
    expect(result).toBe('local');
    expect(savePreferences).not.toHaveBeenCalled();
  });

  it('sends saves one at a time, in the order chosen', async () => {
    const order: string[] = [];
    const releases: (() => void)[] = [];
    const savePreferences = vi.fn(
      (body: PreferencesPatchBody) =>
        new Promise<Preferences>((resolve) => {
          order.push(`start ${body.theme ?? ''}`);
          releases.push(() => {
            order.push(`end ${body.theme ?? ''}`);
            resolve(defaultPreferences({ theme: body.theme ?? 'system' }));
          });
        }),
    );
    const api = createStubApi({ savePreferences });
    const first = saveThemePreference(api, 'dark');
    const second = saveThemePreference(api, 'light');
    await vi.waitFor(() => {
      expect(releases).toHaveLength(1);
    });
    releases[0]?.();
    await first;
    await vi.waitFor(() => {
      expect(releases).toHaveLength(2);
    });
    releases[1]?.();
    await second;
    expect(order).toEqual(['start dark', 'end dark', 'start light', 'end light']);
  });
});
