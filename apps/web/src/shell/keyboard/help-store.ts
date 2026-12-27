import { create } from 'zustand';

/**
 * Whether the keyboard help sheet was asked for. The account menu's "Keyboard shortcuts" item
 * calls `openHelp()`; the help sheet (a later group) consumes it.
 */
export interface HelpState {
  open: boolean;
  openHelp: () => void;
  closeHelp: () => void;
}

export const useHelpStore = create<HelpState>()((set) => ({
  open: false,
  openHelp: () => {
    set({ open: true });
  },
  closeHelp: () => {
    set({ open: false });
  },
}));
