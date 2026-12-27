import { create } from 'zustand';

/**
 * Text for the app's one polite live region (`RouteAnnouncer`). Route changes use it, and so do
 * shell actions such as "Link copied". Ephemeral shell state (ADR-0020: one small Zustand store).
 */
export interface AnnouncerState {
  message: string;
  /** Bumped on every announcement, so the same text twice is announced twice. */
  seq: number;
  announce: (message: string) => void;
  clear: () => void;
}

export const useAnnouncerStore = create<AnnouncerState>()((set) => ({
  message: '',
  seq: 0,
  announce: (message) => {
    set((state) => ({ message, seq: state.seq + 1 }));
  },
  clear: () => {
    set({ message: '', seq: 0 });
  },
}));

/** Announces `message` politely (no focus change). */
export function announce(message: string): void {
  useAnnouncerStore.getState().announce(message);
}
