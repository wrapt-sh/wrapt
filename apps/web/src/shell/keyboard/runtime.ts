import { createContext } from 'react';
import { createStore, type StoreApi } from 'zustand';
import type { LocalPrefs } from '../prefs';
import type { Platform } from './keys';
import {
  createShortcutRegistry,
  type BindingInfo,
  type PendingSequence,
  type ShortcutRegistry,
} from './registry';

/** The shortcut state the UI reads: the registered bindings, the waiting sequence, the off-switch. */
export interface ShortcutState {
  bindings: readonly BindingInfo[];
  pending: PendingSequence | null;
  /** Single-key shortcuts on (the WCAG 2.1.4 off-switch; on by default). */
  singleKey: boolean;
  /** Turns single-key shortcuts on or off and persists it in `LocalPrefs`. */
  setSingleKey: (on: boolean) => void;
}

/** What `ShortcutProvider` provides: the registry and the Zustand store that mirrors it. */
export interface ShortcutRuntime {
  registry: ShortcutRegistry;
  store: StoreApi<ShortcutState>;
  platform: Platform;
}

export function createShortcutRuntime({
  platform,
  prefs,
}: {
  platform: Platform;
  prefs: LocalPrefs;
}): ShortcutRuntime {
  const store = createStore<ShortcutState>()((set) => ({
    bindings: [],
    pending: null,
    singleKey: prefs.singleKeyShortcuts(),
    setSingleKey: (on) => {
      prefs.setSingleKeyShortcuts(on);
      set({ singleKey: on });
    },
  }));
  const registry = createShortcutRegistry({
    platform,
    now: () => performance.now(),
    singleKeyEnabled: () => store.getState().singleKey,
  });
  registry.subscribe(() => {
    store.setState({ bindings: registry.bindings(), pending: registry.pending() });
  });
  return { registry, store, platform };
}

export const ShortcutContext = createContext<ShortcutRuntime | null>(null);
