import { useEffect, useSyncExternalStore } from 'react';
import type { BoardUi } from './board-ui';
import { FollowController } from './follow';
import type { PresencePeer } from './presence';

const controllers = new WeakMap<BoardUi, FollowController>();

function selfUserId(ui: BoardUi): string | null {
  const user: unknown = ui.session.awareness.getLocalState()?.['user'];
  if (typeof user !== 'object' || user === null) return null;
  const { id } = user as Record<string, unknown>;
  return typeof id === 'string' ? id : null;
}

/** The board's one follow controller, shared by the header avatars, the banner and the canvas. */
export function followOf(ui: BoardUi): FollowController {
  const existing = controllers.get(ui);
  if (existing) return existing;
  const store = ui.session.store;
  const controller = new FollowController({
    selfUserId: selfUserId(ui),
    getViewport: () => store.viewport,
    setViewport: (viewport) => {
      store.setViewport(viewport);
    },
    getSize: () => ui.state.get().size,
  });
  controllers.set(ui, controller);
  return controller;
}

/** The user id being followed, or null; re-renders when it changes. */
export function useFollowing(ui: BoardUi): string | null {
  const controller = followOf(ui);
  return useSyncExternalStore(controller.subscribe, controller.following, () => null);
}

/**
 * Drives following while the canvas is mounted: gives the controller each people update, ends it
 * on an own viewport change (pan, zoom, minimap, shortcuts), a wheel or pointer down on the
 * canvas, or Esc, and when the board closes. Mounted once, by `Cursors`, which has the people.
 */
export function useFollowDriver(ui: BoardUi, peers: readonly PresencePeer[]): void {
  const controller = followOf(ui);
  useEffect(() => {
    controller.update(peers);
  }, [controller, peers]);
  useEffect(() => {
    const store = ui.session.store;
    let last = store.viewport;
    // The store notifies for every change; only a new viewport counts.
    const offStore = store.subscribe(() => {
      if (store.viewport === last) return;
      last = store.viewport;
      controller.viewportChanged();
    });
    const onGesture = (event: Event): void => {
      if (controller.following() === null) return;
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (!target.closest('[data-slot="board-canvas"]')) return;
      if (target.closest('[data-slot="follow-banner"]')) return;
      controller.gesture();
    };
    const onKey = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') controller.stop();
    };
    document.addEventListener('pointerdown', onGesture, true);
    document.addEventListener('wheel', onGesture, true);
    document.addEventListener('keydown', onKey, true);
    return () => {
      offStore();
      document.removeEventListener('pointerdown', onGesture, true);
      document.removeEventListener('wheel', onGesture, true);
      document.removeEventListener('keydown', onKey, true);
      controller.stop();
    };
  }, [controller, ui]);
}
