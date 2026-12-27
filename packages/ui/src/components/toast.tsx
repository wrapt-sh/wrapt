// Source: shadcn/ui sonner-style toast, on Base UI `toast` (shadcn's Base UI registry has none).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.toast`, final override).
import { Toast as BaseToast } from '@base-ui/react/toast';
import { X } from 'lucide-react';
import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react';
import { Icon } from '../glyphs/icon';
import { cn } from '../lib/cn';

/** At most one unsolicited toast in this window (ADR-0022 Feedback row). */
export const UNSOLICITED_WINDOW_MS = 10_000;

export interface ToastInput {
  title: string;
  description?: string;
  /** One action button, for example Undo. */
  action?: { label: string; onClick: () => void };
  /**
   * True for a toast nobody asked for (a background event). Those are limited to one per 10 s.
   * Leave it out for a toast that answers a user action: those are never limited.
   */
  unsolicited?: boolean;
}

export type AddToastResult = { ok: true; id: string } | { ok: false; reason: 'rate-limited' };

interface ToastApi {
  add: (input: ToastInput) => AddToastResult;
  close: (id: string) => void;
}

interface Limiter {
  /** True, and the window restarts, when no unsolicited toast was shown in the last 10 s. */
  tryAcquire: () => boolean;
}

function createLimiter(): Limiter {
  let lastShownAt: number | null = null;
  return {
    tryAcquire() {
      const now = Date.now();
      if (lastShownAt !== null && now - lastShownAt < UNSOLICITED_WINDOW_MS) return false;
      lastShownAt = now;
      return true;
    },
  };
}

const LimiterContext = createContext<Limiter | null>(null);

/**
 * `const toast = useToast(); toast.add({ title })`. Returns `{ ok: true, id }` or, for an
 * unsolicited toast inside the 10 s window, `{ ok: false, reason: 'rate-limited' }` and shows
 * nothing, so the caller can route the message elsewhere.
 */
export function useToast(): ToastApi {
  const limiter = useContext(LimiterContext);
  const manager = BaseToast.useToastManager();
  if (limiter === null) throw new Error('useToast must be used inside <Toaster>');
  const { add: baseAdd, close } = manager;
  const add = useCallback(
    ({ title, description, action, unsolicited = false }: ToastInput): AddToastResult => {
      if (unsolicited && !limiter.tryAcquire()) return { ok: false, reason: 'rate-limited' };
      const id = baseAdd({
        title,
        ...(description === undefined ? {} : { description }),
        ...(action === undefined
          ? {}
          : { actionProps: { children: action.label, onClick: action.onClick } }),
      });
      return { ok: true, id };
    },
    [baseAdd, limiter],
  );
  return useMemo(() => ({ add, close }), [add, close]);
}

export interface ToasterProps {
  children?: ReactNode;
  /** Milliseconds before a toast closes itself; 0 keeps it until dismissed. Default 5000. */
  timeout?: number;
}

/**
 * Provider and viewport in one: put it once near the root and wrap the app in it. The viewport is
 * a polite live region at the bottom right (`--z-toast`, safe-area insets).
 */
export function Toaster({ children, timeout }: ToasterProps) {
  const [limiter] = useState(createLimiter);
  return (
    <LimiterContext.Provider value={limiter}>
      <BaseToast.Provider {...(timeout === undefined ? {} : { timeout })}>
        {children}
        <BaseToast.Portal>
          <BaseToast.Viewport
            data-slot="toast-viewport"
            className="fixed right-[calc(16px+env(safe-area-inset-right,0px))] bottom-[calc(16px+env(safe-area-inset-bottom,0px))] z-(--z-toast) flex w-[min(380px,calc(100vw-32px))] flex-col gap-2 outline-none"
          >
            <ToastList />
          </BaseToast.Viewport>
        </BaseToast.Portal>
      </BaseToast.Provider>
    </LimiterContext.Provider>
  );
}

function ToastList() {
  const { toasts } = BaseToast.useToastManager();
  return toasts.map((toast) => (
    <BaseToast.Root
      key={toast.id}
      toast={toast}
      data-slot="toast"
      className={cn(
        'flex items-start gap-2.5 rounded-md border border-line-2 bg-surface px-3.5 py-2.5 text-md text-fg shadow-md transition-[opacity,translate] duration-(--dur) [transform:translateX(var(--toast-swipe-movement-x,0px))] data-ending-style:opacity-0 data-starting-style:translate-y-1.5 data-starting-style:opacity-0',
      )}
    >
      <BaseToast.Content className="flex min-w-0 flex-1 flex-col gap-0.5">
        <BaseToast.Title render={<div />} className="font-medium" />
        <BaseToast.Description className="text-sm text-fg-2" />
        <BaseToast.Action className="mt-1 self-start rounded-xs text-sm font-medium text-accent-ink underline underline-offset-2" />
      </BaseToast.Content>
      <BaseToast.Close
        aria-label="Dismiss"
        // Base UI hides the Close from assistive tech while the stack is collapsed (not hovered,
        // not keyboard-focused) and the Close has no focus, but leaves it at tabindex 0: a hidden
        // control in the tab order (axe aria-hidden-focus). Take it out of the tab order whenever
        // it is hidden. A keyboard user still reaches it: Tab lands on the toast first, which
        // expands the stack, and the Close is back in the tab order. Clicks are unaffected.
        render={(props) => (
          <button {...props} tabIndex={props['aria-hidden'] === true ? -1 : props.tabIndex} />
        )}
        className="inline-grid size-5.5 shrink-0 place-items-center rounded-xs text-fg-3 hover:bg-hover hover:text-fg"
      >
        <Icon icon={X} size={14} />
      </BaseToast.Close>
    </BaseToast.Root>
  ));
}
