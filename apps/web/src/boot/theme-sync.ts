import { ApiError } from '@wrapt/api-client/query';
import type { Bootstrap } from '@wrapt/api-client/platform';
import { applyThemePreference, readThemePreference, type ThemePreference } from '@wrapt/ui';
import { guardedMutationFn, type WriteGuardOptions } from '@/data/write-guard';
import { notify } from '@/data/notify';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { setThemePreference } from '@/shell/theme-store';
import { setPreferencesQueryData } from '@/shell/settings/queries';

/**
 * Theme sync (plan D7). At boot the server's `preferences.theme` wins over what this browser
 * stored and is written back to `localStorage['wrapt.theme']`, so the pre-paint script uses it
 * next time. The shell module always sends preferences; `version` 1 means the user has saved
 * none (defaults), and then the stored choice stays.
 */
export function applyBootstrapTheme(bootstrap: Pick<Bootstrap, 'preferences'>): void {
  const { theme, version } = bootstrap.preferences;
  if (version <= 1) return;
  if (readThemePreference() !== theme) applyThemePreference(theme);
}

export type ThemeSaveResult = 'saved' | 'local' | 'failed';

// Saves go out one at a time, in the order the user chose, so the server ends on the last choice.
let queue: Promise<unknown> = Promise.resolve();

/**
 * A theme change from the account menu or the palette: applies it here at once, then sends
 * `PATCH /api/v1/me/preferences` through the write guard (plan D20). Offline or in maintenance
 * nothing is sent and the toast says it is saved on this device only; any other failure keeps the
 * local choice and shows an error toast.
 */
export function saveThemePreference(
  api: Pick<PlatformApi, 'savePreferences'>,
  theme: ThemePreference,
  guard: WriteGuardOptions = {},
): Promise<ThemeSaveResult> {
  setThemePreference(theme);
  const idempotencyKey = newIdempotencyKey();
  const send = guardedMutationFn(
    (value: ThemePreference) => api.savePreferences({ theme: value }, { idempotencyKey }),
    guard,
  );
  const run = async (): Promise<ThemeSaveResult> => {
    try {
      setPreferencesQueryData(await send(theme));
      return 'saved';
    } catch (error) {
      if (error instanceof ApiError && (error.kind === 'offline' || error.kind === 'maintenance')) {
        notify({
          title: 'Saved on this device only',
          description:
            error.kind === 'offline'
              ? 'You are offline. The theme will not follow you to other browsers.'
              : 'The server is read-only right now. The theme will not follow you to other browsers.',
        });
        return 'local';
      }
      notify({
        title: "Couldn't save your theme",
        description: 'It is applied in this browser. Try again later.',
      });
      return 'failed';
    }
  };
  const result = queue.then(run, run);
  queue = result;
  return result;
}
