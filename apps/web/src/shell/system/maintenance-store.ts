import { createStore, useStore, type StoreApi } from 'zustand';

export interface MaintenanceState {
  readOnly: boolean;
  message?: string | undefined;
  /** A `system {kind: 'maintenance'}` frame (plan D21): `read_only: false` clears it. */
  setMaintenance: (info: { read_only: boolean; message?: string | undefined }) => void;
}

export type MaintenanceStore = StoreApi<MaintenanceState>;

export function createMaintenanceStore(): MaintenanceStore {
  return createStore<MaintenanceState>()((set) => ({
    readOnly: false,
    message: undefined,
    setMaintenance: ({ read_only, message }) => {
      set({ readOnly: read_only, message: read_only ? message : undefined });
    },
  }));
}

export const maintenanceStore: MaintenanceStore = createMaintenanceStore();

export function useMaintenance(store: MaintenanceStore = maintenanceStore): {
  readOnly: boolean;
  message: string | undefined;
} {
  const readOnly = useStore(store, (s) => s.readOnly);
  const message = useStore(store, (s) => s.message);
  return { readOnly, message };
}
