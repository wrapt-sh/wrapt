import { createStore, useStore, type StoreApi } from 'zustand';

/** The environment banner's data (bootstrap's `environment`, PRD-00 SHL-FR-05). */
export interface EnvironmentInfo {
  name: string;
  release: string;
  data_mode: 'sample' | 'real';
}

/** The realtime client's state as the banners need it (ADR-0005 client contract). */
export interface ConnectionInput {
  state: 'connecting' | 'open' | 'reconnecting' | 'fallback' | 'stopped';
  /** `Date.now()` of the moment the socket stopped being open; `null` while open. */
  downSince: number | null;
}

export const OPEN_CONNECTION: ConnectionInput = { state: 'open', downSince: null };

export interface StatusState {
  environment: EnvironmentInfo | undefined;
  connection: ConnectionInput;
  setEnvironment: (environment: EnvironmentInfo | undefined) => void;
  setConnection: (connection: ConnectionInput) => void;
}

export type StatusStore = StoreApi<StatusState>;

export function createStatusStore(): StatusStore {
  return createStore<StatusState>()((set) => ({
    environment: undefined,
    connection: OPEN_CONNECTION,
    setEnvironment: (environment) => {
      set({ environment });
    },
    setConnection: (connection) => {
      set({ connection });
    },
  }));
}

/** Boot and the realtime hook write here; the banners read. */
export const statusStore: StatusStore = createStatusStore();

export function useStatus(store: StatusStore = statusStore): {
  environment: EnvironmentInfo | undefined;
  connection: ConnectionInput;
} {
  return {
    environment: useStore(store, (s) => s.environment),
    connection: useStore(store, (s) => s.connection),
  };
}
