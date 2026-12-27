import { useNavigate } from '@tanstack/react-router';
import { useMemo } from 'react';
import { useAskAvailability } from '../ask/availability';
import { useAskOverlayStore } from '../ask/overlay-store';
import { useNavModel } from '../nav/use-nav';
import { usePaletteStore } from '../palette/store';
import { useShellServices } from '../services';
import { createGlobalBindings } from './global-shortcuts';
import { useHelpStore } from './help-store';
import { useShortcuts } from './hooks';

/**
 * ⌘J (home-launchpad E14; mockup `lp-ask-toggle`): closes the Ask overlay when it is open, else
 * opens it. Over the palette it closes the palette first. The palette binds `mod+j` itself while it
 * is mounted, to carry its query, so here it is a palette still loading (a cold open).
 */
function toggleAsk(): void {
  const ask = useAskOverlayStore.getState();
  if (ask.open) {
    ask.closeAsk();
    return;
  }
  const palette = usePaletteStore.getState();
  if (palette.open) {
    const { invoker } = palette;
    palette.closePalette();
    ask.openAsk({ invoker });
    return;
  }
  ask.openAsk();
}

/** Registers the shell's global bindings for the life of the app frame. Renders nothing. */
export function GlobalShortcuts() {
  const { registry, user, features } = useShellServices();
  const nav = useNavModel();
  const navigate = useNavigate();
  const askable = useAskAvailability().available;
  const bindings = useMemo(() => {
    const visible = new Set(
      registry.visibleModules({ role: user.role, features }).map((m) => m.id),
    );
    return createGlobalBindings({
      nav,
      isVisible: (id) => visible.has(id),
      go: (to, search) => {
        void navigate({ to, ...(search ? { search } : {}) } as never);
      },
      togglePalette: () => {
        usePaletteStore.getState().togglePalette();
      },
      openHelp: () => {
        useHelpStore.getState().openHelp();
      },
      toggleAsk: askable ? toggleAsk : undefined,
    });
  }, [registry, user.role, features, nav, navigate, askable]);
  useShortcuts(bindings);
  return null;
}
