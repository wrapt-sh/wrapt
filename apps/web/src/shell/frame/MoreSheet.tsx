import { Icon } from '@wrapt/ui';
import {
  Circle,
  LogOut,
  Moon,
  Plus,
  Search,
  Settings,
  Shield,
  Sun,
  type LucideIcon,
} from 'lucide-react';
import { useEffect, useRef, type ReactNode, type RefObject } from 'react';
import { saveThemePreference } from '@/boot/theme-sync';
import { signOut } from '@/boot/sign-out';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import { usePaletteStore } from '@/shell/palette/store';
import { useShellServices } from '@/shell/services';
import { useThemePreference } from '@/shell/theme-store';
import { iconFor } from './icons';
import type { InstallState } from './InstallHint';
import { ModelLink } from './ModelLink';
import type { PhoneEntry } from './phone-model';

const FOCUSABLE = 'a[href], button:not([tabindex="-1"])';
const ROW =
  'flex min-h-12 w-full items-center gap-3 rounded-md px-2 text-left text-md text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent active:bg-hover';
const MOD =
  'flex min-h-[76px] flex-col items-center justify-center gap-1.5 rounded-[12px] bg-sunken px-1 py-2.5 text-center text-[12.5px] font-medium text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent active:bg-hover data-[status=active]:bg-rail-on data-[status=active]:shadow-[inset_0_0_0_1px_var(--line-2)]';

export interface MoreSheetProps {
  /** The modules the tab bar does not hold, in the model's order. */
  entries: readonly PhoneEntry[];
  install: InstallState;
  /** Close the sheet; `restore` puts focus back on the More tab (Escape, the scrim). */
  onClose: (restore: boolean) => void;
  /** The element the palette returns focus to: the More tab. */
  invoker: RefObject<HTMLElement | null>;
}

function Row({
  icon,
  children,
  onClick,
}: {
  icon: LucideIcon;
  children: ReactNode;
  onClick: () => void;
}) {
  return (
    <button type="button" onClick={onClick} className={ROW}>
      <Icon icon={icon} size={18} className="text-fg-2" />
      <span>{children}</span>
    </button>
  );
}

/**
 * The More sheet (OS3e; mockup `.more-sheet`): every module the tab bar does not hold, then
 * Search, Settings, Admin (admins), the theme switch, Install app and Sign out. A modal dialog:
 * focus moves in, Tab stays inside, Escape and the scrim close it. Lazy: the phone frame loads it
 * when More is first opened.
 */
export default function MoreSheet({ entries, install, onClose, invoker }: MoreSheetProps) {
  const { user, api } = useShellServices();
  const preference = useThemePreference();
  const openPalette = usePaletteStore((s) => s.openPalette);
  const sheet = useRef<HTMLDivElement>(null);
  const closeRef = useRef(onClose);
  useEffect(() => {
    closeRef.current = onClose;
  });
  // An overlay: `g i` and `?` do not fire behind it.
  useShortcutScope('overlay:more-sheet');

  // Focus moves in; Tab stays inside; Escape closes and returns focus to the More tab.
  useEffect(() => {
    const element = sheet.current;
    if (!element) return undefined;
    const focusable = () => [...element.querySelectorAll<HTMLElement>(FOCUSABLE)];
    focusable()[0]?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeRef.current(true);
        return;
      }
      if (event.key !== 'Tab') return;
      const items = focusable();
      const first = items[0];
      const last = items[items.length - 1];
      if (!first || !last) return;
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    element.addEventListener('keydown', onKeyDown);
    return () => {
      element.removeEventListener('keydown', onKeyDown);
    };
  }, []);

  const dark =
    preference === 'dark' ||
    (preference === 'system' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-color-scheme: dark)').matches);

  const close = () => {
    onClose(false);
  };

  return (
    <>
      <button
        type="button"
        tabIndex={-1}
        aria-label="Dismiss"
        onClick={() => {
          onClose(true);
        }}
        className="fixed inset-0 z-(--z-overlay) cursor-default bg-scrim"
      />
      <div
        ref={sheet}
        role="dialog"
        aria-modal="true"
        aria-label="More"
        className="fixed right-0 bottom-0 left-0 z-(--z-dialog) flex max-h-[88dvh] flex-col gap-2 overflow-y-auto rounded-t-[16px] border-t border-line bg-bg px-3 pt-2 pb-[calc(12px+env(safe-area-inset-bottom,0px))] shadow-md"
      >
        <div aria-hidden="true" className="mx-auto mb-1 h-1 w-9 flex-none rounded-sm bg-line-2" />
        <div className="grid grid-cols-3 gap-2">
          {entries.map((entry) => (
            <ModelLink
              key={entry.id}
              to={entry.to}
              current={entry.current}
              onClick={close}
              className={MOD}
            >
              <Icon icon={iconFor(entry.icon) ?? Circle} size={22} className="text-fg-2" />
              <span>{entry.label}</span>
            </ModelLink>
          ))}
        </div>
        <div className="flex flex-col border-t border-line pt-1">
          <Row
            icon={Search}
            onClick={() => {
              onClose(false);
              openPalette(invoker.current);
            }}
          >
            Search
          </Row>
          <ModelLink to="/settings" current={false} onClick={close} className={ROW}>
            <Icon icon={Settings} size={18} className="text-fg-2" />
            <span>Settings</span>
          </ModelLink>
          {user.role === 'admin' && (
            <ModelLink to="/admin" current={false} onClick={close} className={ROW}>
              <Icon icon={Shield} size={18} className="text-fg-2" />
              <span>Admin</span>
            </ModelLink>
          )}
          <Row
            icon={dark ? Sun : Moon}
            onClick={() => {
              void saveThemePreference(api, dark ? 'light' : 'dark');
            }}
          >
            Light or dark
          </Row>
          {install.installable && (
            <Row
              icon={Plus}
              onClick={() => {
                onClose(false);
                install.install();
              }}
            >
              Install app
            </Row>
          )}
          <Row
            icon={LogOut}
            onClick={() => {
              void signOut();
            }}
          >
            Sign out
          </Row>
        </div>
      </div>
    </>
  );
}
