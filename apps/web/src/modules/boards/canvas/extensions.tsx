import { Fragment, useSyncExternalStore, type ReactNode } from 'react';
import type { ItemMenuEntry } from '../components/shell/ItemMenu';
import type { BoardUi } from './board-ui';

/*
 * The extension points of the board screen (BD4). The frame panel, Present mode, the versions
 * panel, the find bar and the comment threads are built by other groups; each registers what it
 * draws here instead of editing the shell files, so those files change once.
 *
 *  - `panels`: a left column beside the canvas (the frame panel);
 *  - `overlays`: floating UI over the canvas (Present mode, the find bar, side panels on the right);
 *  - `itemMenuExtras`: extra entries of the item menu (Convert to task, Comment).
 *
 * A registration is keyed: registering the same id again replaces it (the slot keeps its place),
 * and the returned function removes it. The registries are module level because only one board
 * is open at a time.
 */

export interface Registration<T> {
  id: string;
  entry: T;
}

/** A keyed, ordered list of registrations that components can subscribe to. */
export class Registry<T> {
  private readonly entries = new Map<string, T>();
  private readonly listeners = new Set<() => void>();
  private snapshot: readonly Registration<T>[] = [];

  /** Adds (or replaces) a registration; the result removes it. */
  register = (id: string, entry: T): (() => void) => {
    this.entries.set(id, entry);
    this.publish();
    return () => {
      if (this.entries.get(id) === entry) {
        this.entries.delete(id);
        this.publish();
      }
    };
  };

  /** The registrations, in the order they were first added (stable until the next change). */
  list = (): readonly Registration<T>[] => this.snapshot;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private publish(): void {
    this.snapshot = Array.from(this.entries, ([id, entry]) => ({ id, entry }));
    for (const listener of Array.from(this.listeners)) listener();
  }
}

/** What a panel or overlay draws for the open board. */
export type SlotRender = (ui: BoardUi) => ReactNode;

/** The entries a registration adds to the menu of item `id`. */
export type ItemMenuExtra = (ui: BoardUi, id: string) => ItemMenuEntry[];

export const boardExtensions = {
  panels: new Registry<SlotRender>(),
  overlays: new Registry<SlotRender>(),
  itemMenuExtras: new Registry<ItemMenuExtra>(),
} as const;

/** The registrations of one registry, re-read when it changes. */
export function useRegistry<T>(registry: Registry<T>): readonly Registration<T>[] {
  return useSyncExternalStore(registry.subscribe, registry.list, registry.list);
}

/** Draws every registration of a slot in order. */
export function ExtensionSlot({ ui, slot }: { ui: BoardUi; slot: 'panels' | 'overlays' }) {
  const registrations = useRegistry(boardExtensions[slot]);
  return (
    <>
      {registrations.map((registration) => (
        <Fragment key={registration.id}>{registration.entry(ui)}</Fragment>
      ))}
    </>
  );
}
