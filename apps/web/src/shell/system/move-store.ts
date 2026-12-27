import { createStore, useStore, type StoreApi } from 'zustand';

/** Whether this Wrapt is being moved to another server (OV4f): `normal`, `moving` or `moved`. */
export interface MoveStoreState {
  state: string;
  /** The new origin, once `moved`. */
  movedTo: string | undefined;
  /** The bootstrap's `move` block, or a `system {kind: 'move'}` frame. */
  setMove: (info: { state: string; moved_to?: string | null | undefined }) => void;
}

export type MoveStore = StoreApi<MoveStoreState>;

export function createMoveStore(): MoveStore {
  return createStore<MoveStoreState>()((set) => ({
    state: 'normal',
    movedTo: undefined,
    setMove: ({ state, moved_to }) => {
      set({ state, movedTo: moved_to ?? undefined });
    },
  }));
}

export const moveStore: MoveStore = createMoveStore();

/** True while the move has frozen writes: the read-only banner shows. */
export function useMoving(store: MoveStore = moveStore): boolean {
  return useStore(store, (s) => s.state === 'moving');
}
