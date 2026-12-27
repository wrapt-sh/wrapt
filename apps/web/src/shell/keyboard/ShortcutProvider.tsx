import { useEffect, useState, type ReactNode } from 'react';
import { useShellServices } from '../services';
import { SEQUENCE_WINDOW_MS } from './registry';
import { createShortcutRuntime, ShortcutContext } from './runtime';

/**
 * Owns the shortcut registry and its Zustand store, and the one `keydown` listener on `document`
 * (bubble phase, so component handlers run first and a handled event is skipped). It also ends a
 * waiting sequence when its window runs out, which clears the "G…" hint.
 */
export function ShortcutProvider({ children }: { children: ReactNode }) {
  const { platform, prefs } = useShellServices();
  const [runtime] = useState(() => createShortcutRuntime({ platform, prefs }));

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      runtime.registry.dispatch(event);
    };
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [runtime]);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const stop = runtime.store.subscribe((state, previous) => {
      if (state.pending === previous.pending) return;
      clearTimeout(timer);
      if (state.pending) {
        timer = setTimeout(() => {
          runtime.registry.clearPending();
        }, SEQUENCE_WINDOW_MS);
      }
    });
    return () => {
      stop();
      clearTimeout(timer);
    };
  }, [runtime]);

  return <ShortcutContext value={runtime}>{children}</ShortcutContext>;
}
