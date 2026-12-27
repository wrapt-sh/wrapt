import type { Awareness } from 'y-protocols/awareness';
import type { CollabConnection } from './types.ts';

/**
 * The object handed to CollaborationCaret as `provider`. TipTap's UniqueID finds it there and calls
 * `provider.on('synced', fn)` / `provider.off('synced', fn)` to delay id generation until the first
 * sync (D9). Only the `synced` event exists.
 */
export type CaretProvider = {
  readonly awareness: Awareness;
  on(event: string, listener: () => void): void;
  off(event: string, listener: () => void): void;
  /** Drops every listener and the subscription to the connection; nothing is called afterwards. */
  destroy(): void;
};

/**
 * Adapts a `CollabConnection` to the provider shape CollaborationCaret and UniqueID expect.
 *
 * - `'synced'` is emitted once, when the connection becomes synced.
 * - A listener added after that is called on the next microtask (so it never runs inside `on`).
 * - After `destroy()` no listener is ever called, including the ones waiting for a sync that has
 *   not happened (the editor was destroyed first).
 */
export function createCaretProvider(
  connection: CollabConnection,
  awareness: Awareness,
): CaretProvider {
  const listeners = new Set<() => void>();
  const life = { destroyed: false, emitted: connection.synced };
  const isDestroyed = (): boolean => life.destroyed;

  const unsubscribe = life.emitted
    ? () => undefined
    : connection.subscribe((state) => {
        if (life.destroyed || life.emitted || !state.synced) return;
        life.emitted = true;
        unsubscribe();
        // A copy: listeners may remove themselves, or each other, while they run.
        for (const listener of [...listeners]) {
          if (isDestroyed()) return;
          if (listeners.has(listener)) listener();
        }
      });

  return {
    awareness,
    on(event, listener) {
      if (event !== 'synced' || life.destroyed) return;
      listeners.add(listener);
      if (life.emitted) {
        queueMicrotask(() => {
          if (!life.destroyed && listeners.has(listener)) listener();
        });
      }
    },
    off(event, listener) {
      if (event === 'synced') listeners.delete(listener);
    },
    destroy() {
      life.destroyed = true;
      listeners.clear();
      unsubscribe();
    },
  };
}
