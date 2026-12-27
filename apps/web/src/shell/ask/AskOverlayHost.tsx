import { Suspense, useEffect, useState } from 'react';
import { createRetryableLazy, LazyBoundary } from '../frame/LazyBoundary';
import { whenIdle } from '../palette/PaletteHost';
import { useAskAvailability } from './availability';
import { useAskOverlayStore } from './overlay-store';

const loadAskOverlay = () => import('./AskOverlay');

// The overlay carries HL6's box and answer card and the Base UI dialog: its own chunk, loaded when
// the browser is idle where Ask is offered, or on the first ⌘J at the latest.
const AskOverlay = createRetryableLazy(loadAskOverlay);

/**
 * Mounted once in the app frame (plan home-launchpad E14, HL7). Where Ask is offered it preloads the
 * overlay when the browser is idle, mounts it once it has been asked for and keeps it mounted, so the
 * dialog can animate out and give the focus back. Where Ask is not offered nothing is mounted, and
 * an open overlay closes.
 */
export function AskOverlayHost() {
  const open = useAskOverlayStore((s) => s.open);
  const available = useAskAvailability().available;
  const [requested, setRequested] = useState(open);
  if (open && !requested) setRequested(true);

  useEffect(() => {
    if (!available) return undefined;
    return whenIdle(() => {
      loadAskOverlay().catch(() => undefined);
    });
  }, [available]);

  useEffect(() => {
    if (!available && open) useAskOverlayStore.getState().closeAsk();
  }, [available, open]);

  if (!requested || !available) return null;
  return (
    <LazyBoundary floating onReload={AskOverlay.reset}>
      <Suspense fallback={null}>
        <AskOverlay />
      </Suspense>
    </LazyBoundary>
  );
}
