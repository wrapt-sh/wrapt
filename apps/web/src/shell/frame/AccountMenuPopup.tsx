import {
  Kbd,
  Menu,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuShortcut,
  MenuTrigger,
  type ThemePreference,
} from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { useEffect, useRef, useState } from 'react';
import { hasSwitcher, showSwitcher } from '@/boot/desktop';
import { signOut } from '@/boot/sign-out';
import { useHelpStore } from '@/shell/keyboard/help-store';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import { useShellServices } from '@/shell/services';
import { AccountTrigger } from './AccountTrigger';
import { usePhoneLayout } from './use-phone-layout';

export const THEME_OPTIONS: { value: ThemePreference; label: string }[] = [
  { value: 'system', label: 'System' },
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
];

/** The menu itself, loaded on intent (see AccountMenu): it carries Base UI Menu and Floating UI. */
export default function AccountMenuPopup({
  preference,
  onPreferenceChange,
  openedByKeyboard,
}: {
  preference: ThemePreference;
  onPreferenceChange: (next: ThemePreference) => void;
  /** The first open comes from the eager trigger's click; keep what a native open would do. */
  openedByKeyboard: boolean;
}) {
  const { user } = useShellServices();
  const phone = usePhoneLayout();
  const openHelp = useHelpStore((s) => s.openHelp);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popupRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(true);
  // Inside the Wrapt desktop app: "Switch Wrapt…" shows the app's list of Wrapts (OS3h-2).
  const [switcher, setSwitcher] = useState(false);
  useEffect(() => {
    let live = true;
    void hasSwitcher().then((offered) => {
      if (live) setSwitcher(offered);
    });
    return () => {
      live = false;
    };
  }, []);
  // The handoff belongs to the first open only (the eager trigger's click that mounted this
  // popup). Every later open goes through the real MenuTrigger, which handles focus natively.
  const handoffDone = useRef(false);
  const keyPressed = useRef(false);
  useEffect(() => {
    const onKey = () => {
      keyPressed.current = true;
    };
    document.addEventListener('keydown', onKey, true);
    return () => {
      document.removeEventListener('keydown', onKey, true);
    };
  }, []);
  // An open menu is an overlay: `g i` and `?` do not fire behind it; `mod+k` and Esc still do.
  useShortcutScope('overlay:account-menu', open);
  return (
    <Menu
      defaultOpen
      onOpenChange={setOpen}
      onOpenChangeComplete={(open) => {
        // The trigger that was clicked is gone, so Base UI cannot tell this open was by keyboard:
        // move focus to the first item ourselves (the same as a native keyboard open).
        if (!open || handoffDone.current) return;
        handoffDone.current = true;
        if (!openedByKeyboard) return;
        const popup = popupRef.current;
        if (!popup) return;
        // The user already navigated (a key since the click, or focus on an item): leave it.
        const active = document.activeElement;
        if (keyPressed.current || (active !== popup && popup.contains(active))) return;
        popup.querySelector<HTMLElement>('[role^="menuitem"]')?.focus();
      }}
    >
      <MenuTrigger ref={triggerRef} render={<AccountTrigger name={user.name} seed={user.id} />} />
      <MenuContent
        side={phone ? 'bottom' : 'right'}
        align="end"
        ref={popupRef}
        finalFocus={triggerRef}
      >
        <MenuGroup>
          <MenuGroupLabel>{user.name}</MenuGroupLabel>
          <MenuItem render={<Link to="/settings" />}>Profile</MenuItem>
          <MenuItem render={<Link to="/settings" />}>Settings</MenuItem>
          <MenuItem onClick={openHelp}>
            Keyboard shortcuts
            <MenuShortcut>
              <Kbd>?</Kbd>
            </MenuShortcut>
          </MenuItem>
          {switcher && (
            <MenuItem
              onClick={() => {
                void showSwitcher();
              }}
            >
              Switch Wrapt…
            </MenuItem>
          )}
        </MenuGroup>
        <MenuSeparator />
        <MenuGroup>
          <MenuGroupLabel>Theme</MenuGroupLabel>
          <MenuRadioGroup
            value={preference}
            onValueChange={(value) => {
              onPreferenceChange(value as ThemePreference);
            }}
          >
            {THEME_OPTIONS.map((option) => (
              <MenuRadioItem key={option.value} value={option.value}>
                {option.label}
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuGroup>
        <MenuSeparator />
        {user.role === 'admin' && <MenuItem render={<Link to="/admin" />}>Admin</MenuItem>}
        <MenuItem
          onClick={() => {
            void signOut();
          }}
        >
          Sign out
        </MenuItem>
      </MenuContent>
    </Menu>
  );
}
