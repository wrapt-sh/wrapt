import { useRouter, useRouterState } from '@tanstack/react-router';
import { useCallback } from 'react';
import { usePeekInvokerStore } from './invoker-store';
import { decideClose, decideOpen } from './peek-history';

export interface PeekOpenOptions {
  /** The element focus returns to on close. Default: the focused element at the time of the call. */
  invoker?: HTMLElement | null;
}

export interface PeekApi {
  /** The ref in `?peek=`, or undefined when no peek is open. */
  ref: string | undefined;
  open: (ref: string, options?: PeekOpenOptions) => Promise<void>;
  close: () => void;
}

/**
 * Opens and closes the peek drawer by the history rules of `peek-history.ts`. The history state
 * `{ peekPushed: true }` marks the entry the shell pushed, so Close can go back instead of
 * leaving a stale entry. Works on any route: it rewrites the current location's `peek` and
 * leaves the path, params, other search params and the hash alone.
 */
export function usePeek(): PeekApi {
  const router = useRouter();
  const ref = useRouterState({ select: (s) => (s.location.search as { peek?: string }).peek });

  const open = useCallback(
    async (target: string, options: PeekOpenOptions = {}) => {
      const location = router.state.location;
      const current = (location.search as { peek?: string }).peek;
      const decision = decideOpen({
        open: current !== undefined,
        pushed: location.state.peekPushed === true,
      });
      if (!decision.keepInvoker) {
        const active = document.activeElement;
        const invoker = options.invoker ?? (active instanceof HTMLElement ? active : null);
        usePeekInvokerStore.getState().setInvoker(invoker === document.body ? null : invoker);
      }
      await router.navigate({
        to: '.',
        params: true,
        search: (prev: Record<string, unknown>) => ({ ...prev, peek: target }),
        hash: true,
        state: decision.pushed ? { peekPushed: true } : {},
        replace: decision.mode === 'replace',
        resetScroll: false,
      } as never);
    },
    [router],
  );

  const close = useCallback(() => {
    const location = router.state.location;
    const decision = decideClose({
      open: (location.search as { peek?: string }).peek !== undefined,
      pushed: location.state.peekPushed === true,
    });
    if (decision.mode === 'back') {
      router.history.back();
    } else if (decision.mode === 'replace') {
      void router.navigate({
        to: '.',
        params: true,
        search: (prev: Record<string, unknown>) => ({ ...prev, peek: undefined }),
        hash: true,
        state: {},
        replace: true,
        resetScroll: false,
      } as never);
    }
  }, [router]);

  return { ref, open, close };
}
