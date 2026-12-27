import { parseRef } from '@wrapt/api-client/refs';
import { Suspense } from 'react';
import { createRetryableLazy, LazyBoundary } from '../frame/LazyBoundary';
import type { ModuleRegistry } from '../registry';
import { useShellServices } from '../services';
import { useEntityVisit } from '../visits';
import { usePeekFocusReturn } from './focus-return';
import { usePeek } from './usePeek';

// The drawer carries the Base UI drawer; it loads the first time a peek is requested.
const PeekDrawer = createRetryableLazy(() => import('./PeekDrawer'));

/** Whether `ref` is a key ref whose kind has a `Peek` (the shell records a visit for those). */
function hasPeek(registry: ModuleRegistry, ref: string | undefined): boolean {
  if (ref === undefined) return false;
  const parsed = parseRef(ref);
  return (
    parsed.ok &&
    parsed.value.type === 'key' &&
    registry.refSpecFor(parsed.value.prefix)?.Peek !== undefined
  );
}

/**
 * The peek host, mounted once in the app frame (SHL-FR-23). Without `?peek=` it renders nothing
 * and imports nothing heavy. With it, it loads `PeekDrawer` and wires it to `usePeek()`: Close
 * and a merged ref go through the history rules there. It also returns focus when the peek goes,
 * and records a visit for every kind with a `Peek` (home-launchpad E8).
 */
export function PeekHost() {
  const { ref, open, close } = usePeek();
  const { registry } = useShellServices();
  usePeekFocusReturn(ref);
  useEntityVisit(hasPeek(registry, ref) ? ref : undefined);
  if (ref === undefined) return null;
  return (
    <LazyBoundary floating onReload={PeekDrawer.reset}>
      <Suspense fallback={null}>
        <PeekDrawer
          peekRef={ref}
          onClose={close}
          onReplace={(canonical) => {
            void open(canonical);
          }}
        />
      </Suspense>
    </LazyBoundary>
  );
}
