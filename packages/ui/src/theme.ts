/** Theme preference: "system" follows the OS, "light" and "dark" force a theme (ADR-0022). */
export type ThemePreference = 'system' | 'light' | 'dark';

/** localStorage key. The inline pre-paint script in apps/web/index.html reads the same key. */
export const THEME_STORAGE_KEY = 'wrapt.theme';

export interface ApplyThemeOptions {
  /** The element that carries `data-theme`; default `document.documentElement`. */
  root?: HTMLElement;
  /** Store the preference (default true). Storybook passes false. */
  persist?: boolean;
}

/** The stored preference. Anything other than `light` or `dark` is `system`; storage errors are caught. */
export function readThemePreference(): ThemePreference {
  try {
    const stored = localStorage.getItem(THEME_STORAGE_KEY);
    return stored === 'light' || stored === 'dark' ? stored : 'system';
  } catch {
    return 'system';
  }
}

/**
 * Applies a preference: sets `data-theme` and `style.colorScheme` for light and dark, removes both
 * for system, and persists unless `persist: false` (system removes the stored key).
 */
export function applyThemePreference(
  preference: ThemePreference,
  { root = document.documentElement, persist = true }: ApplyThemeOptions = {},
): void {
  if (preference === 'system') {
    root.removeAttribute('data-theme');
    root.style.colorScheme = '';
  } else {
    root.setAttribute('data-theme', preference);
    root.style.colorScheme = preference;
  }
  if (!persist) return;
  try {
    if (preference === 'system') localStorage.removeItem(THEME_STORAGE_KEY);
    else localStorage.setItem(THEME_STORAGE_KEY, preference);
  } catch {
    // Storage can be blocked; the theme still applies for this page.
  }
}
