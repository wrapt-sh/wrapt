import { create } from 'zustand';

/**
 * The element that opened the current peek, so focus can return to it when the peek closes
 * (ADR-0026 "Focus management"). Ephemeral shell state (ADR-0020: one small Zustand store).
 */
export interface PeekInvokerState {
  invoker: HTMLElement | null;
  setInvoker: (element: HTMLElement | null) => void;
  clear: () => void;
}

export const usePeekInvokerStore = create<PeekInvokerState>()((set) => ({
  invoker: null,
  setInvoker: (element) => {
    set({ invoker: element });
  },
  clear: () => {
    set({ invoker: null });
  },
}));
