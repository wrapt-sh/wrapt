import { Suspense, useState } from 'react';
import { createRetryableLazy, LazyBoundary } from './LazyBoundary';
import { useShellServices } from '@/shell/services';
import { saveThemePreference } from '@/boot/theme-sync';
import { useThemePreference } from '@/shell/theme-store';
import { hasSwitcher } from '@/boot/desktop';
import { AccountTrigger } from './AccountTrigger';

// Base UI Menu (with Floating UI) is ~57 KB gzip. It is loaded on intent (pointer over, focus) or
// on the first click, so it is not part of the entry chunk.
const loadPopup = () => import('./AccountMenuPopup');
const AccountMenuPopup = createRetryableLazy(loadPopup);

/**
 * The account menu: the user's initials as an eager trigger, the menu itself (profile, settings,
 * keyboard shortcuts, "Switch Wrapt…" in the desktop app, theme, admin, sign out) lazy-loaded. Takes over the theme menu (ADR-0022
 * follow-up): the theme is stored in this browser.
 */
export function AccountMenu() {
  const { user, api } = useShellServices();
  const preference = useThemePreference();
  // null: nothing requested yet; otherwise how the first open was made (a keyboard click has detail 0).
  const [requested, setRequested] = useState<{ keyboard: boolean } | null>(null);
  const preload = () => {
    loadPopup().catch(() => undefined);
    // The desktop app's answer is ready before the menu opens (no entry appearing late).
    void hasSwitcher();
  };
  if (requested === null) {
    return (
      <AccountTrigger
        name={user.name}
        seed={user.id}
        onPointerEnter={preload}
        onFocus={preload}
        onClick={(event) => {
          setRequested({ keyboard: event.detail === 0 });
        }}
      />
    );
  }
  return (
    <LazyBoundary onReload={AccountMenuPopup.reset}>
      <Suspense fallback={<AccountTrigger name={user.name} seed={user.id} />}>
        <AccountMenuPopup
          preference={preference}
          openedByKeyboard={requested.keyboard}
          onPreferenceChange={(next) => {
            // Applies at once, then saves to the server; failures raise their own toast.
            void saveThemePreference(api, next);
          }}
        />
      </Suspense>
    </LazyBoundary>
  );
}
