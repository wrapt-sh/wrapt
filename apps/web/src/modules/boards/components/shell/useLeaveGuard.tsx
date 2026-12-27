import type { WraptYProvider } from '@wrapt/editor/provider';
import { useBlocker } from '@tanstack/react-router';
import { lazy, Suspense, useEffect, useRef, useState, type ReactNode } from 'react';
import { useProviderState } from '../../canvas/useBoardSession';

// Base UI's dialog loads when the question is first asked (ADR-0021 lazy chunks).
const LeaveDialog = lazy(() => import('./LeaveDialog'));

/** How long a blocked navigation waits for the server to confirm the board. */
const WAIT_MS = 5000;

/**
 * The guard against leaving the board with unsaved changes (as in Notes).
 * A navigation that leaves the board (another pathname; `?peek=` and the hash pass) is held while
 * the provider reports `unpersisted`: it flushes, shows "Saving…" (`waiting`) and goes ahead the
 * moment `unpersisted` turns false. It waits on that condition, never on the displayed save
 * state, so a disconnect during the wait cannot let it through. After the wait the dialog asks.
 * A board that ended (`closed`) cannot save anything, so nothing is held.
 */
export function useLeaveGuard(provider: WraptYProvider | null): {
  waiting: boolean;
  dialog: ReactNode;
} {
  const providerRef = useRef(provider);
  useEffect(() => {
    providerRef.current = provider;
  }, [provider]);
  const [asking, setAsking] = useState(false);
  const [waiting, setWaiting] = useState(false);

  const blocker = useBlocker({
    shouldBlockFn: ({ current, next }) => {
      const p = providerRef.current;
      return p !== null && p.closed === null && p.unpersisted && current.pathname !== next.pathname;
    },
    withResolver: true,
    enableBeforeUnload: false,
  });
  const blocked = blocker.status === 'blocked';
  const proceed = blocker.status === 'blocked' ? blocker.proceed : undefined;
  const reset = blocker.status === 'blocked' ? blocker.reset : undefined;

  useEffect(() => {
    if (!blocked) return;
    const p = providerRef.current;
    if (p === null || p.closed !== null || !p.unpersisted) {
      proceed?.();
      return;
    }
    setWaiting(true);
    p.flush();
    const timer = setTimeout(() => {
      off();
      setAsking(true);
    }, WAIT_MS);
    const off = p.subscribeExtra(() => {
      if (!p.unpersisted) {
        stop();
        proceed?.();
      }
    });
    function stop(): void {
      off();
      clearTimeout(timer);
    }
    return () => {
      stop();
      setWaiting(false);
      setAsking(false);
    };
  }, [blocked, proceed]);

  // `beforeunload` is registered only while there is something to lose (reload, tab close, links
  // that leave the app).
  const unpersisted = useProviderState(provider)?.unpersisted === true;
  useEffect(() => {
    if (!unpersisted) return;
    const warn = (event: BeforeUnloadEvent): void => {
      event.preventDefault();
    };
    window.addEventListener('beforeunload', warn);
    return () => {
      window.removeEventListener('beforeunload', warn);
    };
  }, [unpersisted]);

  const dialog =
    blocked && asking ? (
      <Suspense fallback={null}>
        <LeaveDialog
          onLeave={() => {
            proceed?.();
          }}
          onStay={() => {
            reset?.();
          }}
        />
      </Suspense>
    ) : null;
  return { waiting, dialog };
}
