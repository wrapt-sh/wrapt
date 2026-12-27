import { create } from 'zustand';

/**
 * The ⌘J Ask overlay's app-wide state (plan home-launchpad E14, HL7; ADR-0020: one small Zustand
 * store, as the palette's). `mod+j`, the palette's Ask row and ⌘J over the palette call these;
 * `AskOverlayHost` mounts the (lazy) overlay while `open` is true.
 */
export interface AskOverlayOpen {
  /** The question the box starts with (the palette's query). */
  text: string;
  /** Bumped by every open: the overlay starts a fresh box and conversation for it. */
  id: number;
}

export interface AskOverlayState {
  open: boolean;
  /** What the box starts with: the last open's (kept while the overlay animates out). */
  seed: AskOverlayOpen | null;
  /** The element focus returns to when the overlay closes. */
  invoker: HTMLElement | null;
  /** Opens the overlay (again, with a fresh box, when it is open). */
  openAsk: (options?: { text?: string; invoker?: Element | null }) => void;
  closeAsk: () => void;
}

let opened = 0;

export const useAskOverlayStore = create<AskOverlayState>()((set, get) => ({
  open: false,
  seed: null,
  invoker: null,
  openAsk: (options = {}) => {
    opened += 1;
    const seed = { text: options.text ?? '', id: opened };
    // Opened again while open (⌘J over the palette over the overlay): focus still goes back to
    // where it was before the first open.
    if (get().open) {
      set({ seed });
      return;
    }
    const from = options.invoker === undefined ? document.activeElement : options.invoker;
    set({
      open: true,
      seed,
      invoker: from instanceof HTMLElement && from !== document.body ? from : null,
    });
  },
  // The seed stays while the dialog animates out; the next open brings a new one.
  closeAsk: () => {
    if (get().open) set({ open: false });
  },
}));
