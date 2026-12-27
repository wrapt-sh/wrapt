import { create } from 'zustand';
import { beginColdOpen, endColdOpen } from './cold-open';
import { isPaletteReady, preloadPalette } from './preload';

/**
 * Shell-wide ephemeral state of the command palette (ADR-0020: one small Zustand store). The
 * module rail's search button and `mod+k` call these; `PaletteHost` mounts the (lazy) palette while
 * `open` is true. Opening remembers the element that had focus, so closing can return it.
 */
/** Where entity search looks (ADR-0112, PRD-14 5.5): the current project or every one the person can see. */
export type PaletteScope = 'this' | 'all';

export interface PaletteState {
  open: boolean;
  /** The ⌘K search scope; `this` on every open (it is not remembered between sessions of the palette). */
  scope: PaletteScope;
  setScope: (scope: PaletteScope) => void;
  /** The element focus returns to when the palette closes. */
  invoker: HTMLElement | null;
  openPalette: (invoker?: Element | null) => void;
  closePalette: () => void;
  togglePalette: () => void;
}

export const usePaletteStore = create<PaletteState>()((set, get) => {
  const open = (invoker?: Element | null) => {
    if (get().open) return;
    const from = invoker ?? document.activeElement;
    // A cold open: keys typed while the chunk loads go into the buffer, not into the page.
    if (!isPaletteReady()) {
      beginColdOpen({
        isOpen: () => get().open,
        cancel: () => {
          get().closePalette();
        },
      });
    }
    preloadPalette();
    set({
      open: true,
      invoker: from instanceof HTMLElement && from !== document.body ? from : null,
    });
  };
  return {
    open: false,
    scope: 'this',
    setScope: (scope) => {
      set({ scope });
    },
    invoker: null,
    openPalette: open,
    closePalette: () => {
      if (!get().open) return;
      endColdOpen();
      set({ open: false, scope: 'this' });
    },
    togglePalette: () => {
      if (get().open) get().closePalette();
      else open();
    },
  };
});
