import { useRouterState } from '@tanstack/react-router';
import { useEffect, useRef } from 'react';
import { usePeekInvokerStore } from './invoker-store';

/**
 * When `peek` goes from set to unset (Esc, scrim, Close, Back, or a link that left the page),
 * focus returns to the element that opened it if it is still in the document, otherwise to the
 * view's `h1` (ADR-0026 "Focus management"). After a deep link there is no invoker, so the `h1`.
 * If the pathname changed in the same step, the route announcer owns focus (it moves it to the
 * new view's `h1`), so this stays out of the way.
 */
export function usePeekFocusReturn(peek: string | undefined): void {
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const previous = useRef<{ peek: string | undefined; pathname: string }>({ peek, pathname });

  useEffect(() => {
    const before = previous.current;
    previous.current = { peek, pathname };
    if (before.peek === undefined || peek !== undefined) return;
    const invoker = usePeekInvokerStore.getState().invoker;
    usePeekInvokerStore.getState().clear();
    if (before.pathname !== pathname) return;
    const target =
      invoker?.isConnected === true
        ? invoker
        : document.querySelector<HTMLElement>('[data-view-heading]');
    target?.focus();
  }, [peek, pathname]);
}
