import { Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';

/** Per-viewer convenience: the hint was dismissed (key as in the mockup). */
export const HINT_KEY = 'wrapt.pwa-hint';

/** Chrome's `beforeinstallprompt` event; it is not in the DOM typings. */
interface InstallPromptEvent extends Event {
  prompt: () => Promise<unknown>;
}

function readDismissed(): boolean {
  try {
    return window.localStorage.getItem(HINT_KEY) === '1';
  } catch {
    return false;
  }
}

function writeDismissed(): void {
  try {
    window.localStorage.setItem(HINT_KEY, '1');
  } catch {
    // storage blocked: the hint comes back next visit
  }
}

/** Whether the app already runs as an installed app (Android display mode, iOS `standalone`). */
export function isStandalone(): boolean {
  const mode =
    typeof window.matchMedia === 'function' && window.matchMedia('(display-mode: standalone)');
  if (mode && mode.matches) return true;
  return (navigator as Navigator & { standalone?: boolean }).standalone === true;
}

export interface InstallState {
  /** Whether the bar is shown: not installed, not dismissed. */
  visible: boolean;
  /** An install prompt was captured (Android Chrome): "Install app" can open it. */
  canPrompt: boolean;
  /** Whether installing is possible at all from here (not already standalone). */
  installable: boolean;
  dismiss: () => void;
  /** Opens the captured prompt; without one, shows the iOS hint bar again. */
  install: () => void;
}

/**
 * The install hint's state (OS3e, decision 9): captures `beforeinstallprompt`, remembers the
 * dismissal in `localStorage` (a throwing storage never breaks render). Used by the frame
 * (the bar's room) and by the More sheet's "Install app" row.
 */
export function useInstallHint(): InstallState {
  const [dismissed, setDismissed] = useState(readDismissed);
  const [prompt, setPrompt] = useState<InstallPromptEvent | null>(null);
  const [standalone] = useState(isStandalone);
  useEffect(() => {
    const onPrompt = (event: Event) => {
      event.preventDefault();
      setPrompt(event as InstallPromptEvent);
    };
    window.addEventListener('beforeinstallprompt', onPrompt);
    return () => {
      window.removeEventListener('beforeinstallprompt', onPrompt);
    };
  }, []);
  const dismiss = useCallback(() => {
    writeDismissed();
    setDismissed(true);
  }, []);
  const install = useCallback(() => {
    if (prompt) {
      void prompt.prompt();
      return;
    }
    setDismissed(false);
  }, [prompt]);
  return {
    visible: !standalone && !dismissed,
    canPrompt: prompt !== null,
    installable: !standalone,
    dismiss,
    install,
  };
}

const HINT_BUTTON =
  'h-11 min-w-11 rounded-md px-2 text-sm font-semibold text-inherit focus-visible:outline-2 focus-visible:outline-accent';

/**
 * The one-time install bar above the tab bar (mockup `.pwa-hint`). Android uses the captured
 * prompt; iOS shows "tap Share, then Add to Home Screen".
 */
export function InstallHint({ state }: { state: InstallState }) {
  if (!state.visible) return null;
  return (
    <div
      role="region"
      aria-label="Install Wrapt"
      className="fixed right-2 bottom-[calc(56px+4px+env(safe-area-inset-bottom,0px))] left-2 z-34 flex h-11 items-center gap-2 rounded-[10px] bg-fg pr-1.5 pl-3 text-sm leading-[1.35] text-bg shadow-md"
    >
      <Icon icon={Info} size={14} className="flex-none opacity-80" />
      <span className="min-w-0 flex-1">
        {state.canPrompt
          ? 'Install Wrapt as an app'
          : 'Install Wrapt: tap Share, then Add to Home Screen'}
      </span>
      {state.canPrompt && (
        <button type="button" onClick={state.install} className={HINT_BUTTON}>
          Install
        </button>
      )}
      <button type="button" onClick={state.dismiss} className={HINT_BUTTON}>
        Dismiss
      </button>
    </div>
  );
}
