import { resolveWorldRect, worldToScreen } from '@wrapt/board-engine';
import { useEffect, useMemo, useSyncExternalStore, type CSSProperties } from 'react';
import type { BoardUi } from './board-ui';
import { useFollowDriver } from './follow-hooks';
import { PresenceModel, PresencePublisher, type PresencePeer } from './presence';
import { useStoreChange } from './store-hooks';

const NONE: PresencePeer[] = [];

/** The other people on the board, live (cursor, selection), from the session's awareness. */
export function usePresence(ui: BoardUi): PresencePeer[] {
  const awareness = ui.session.awareness;
  const model = useMemo(() => new PresenceModel(awareness), [awareness]);
  // Attached for as long as the component is mounted (StrictMode mounts, unmounts, mounts again).
  useEffect(() => {
    model.attach();
    return () => {
      model.detach();
    };
  }, [model]);
  return useSyncExternalStore(
    model.subscribe,
    () => model.peers(),
    () => NONE,
  );
}

/**
 * Publishes the local pointer (throttled to 50 ms) and selection to awareness while the board is
 * open, and clears them on the way out.
 */
export function usePresencePublisher(ui: BoardUi): void {
  const awareness = ui.session.awareness;
  const store = ui.session.store;
  useEffect(() => {
    const publisher = new PresencePublisher(awareness);
    const offPointer = ui.onPointerWorld((world) => {
      publisher.cursor(world);
    });
    publisher.selection(store.selection);
    publisher.viewport(store.viewport, ui.state.get().size);
    const offStore = store.subscribe(() => {
      publisher.selection(store.selection);
      publisher.viewport(store.viewport, ui.state.get().size);
    });
    const offSize = ui.state.subscribe(() => {
      publisher.viewport(store.viewport, ui.state.get().size);
    });
    return () => {
      offPointer();
      offStore();
      offSize();
      publisher.dispose();
    };
  }, [awareness, store, ui]);
}

function firstName(name: string): string {
  return name.split(' ')[0] ?? name;
}

function tint(hue: number): CSSProperties {
  return { '--h': String(hue) } as CSSProperties;
}

/**
 * The other people's pointers and selections (mockup `.bd-cursor`): an arrow with the first name in
 * the person's colour at their pointer, and an outline in the same colour around what they have
 * selected. Drawn in screen space over the items, so they keep their size at every zoom.
 */
export function Cursors({ ui }: { ui: BoardUi }) {
  const store = ui.session.store;
  useStoreChange(store, 'doc');
  useStoreChange(store, 'viewport');
  usePresencePublisher(ui);
  const peers = usePresence(ui);
  useFollowDriver(ui, peers);
  const viewport = store.viewport;
  const items = store.items();
  return (
    <div
      data-slot="presence"
      className="pointer-events-none absolute inset-0 z-[6] overflow-hidden"
      aria-hidden="true"
    >
      {peers.flatMap((peer) =>
        peer.selection.flatMap((id) => {
          const rect = resolveWorldRect(items, id);
          if (!rect) return [];
          const at = worldToScreen(viewport, { x: rect.x, y: rect.y });
          return [
            <div
              key={`${String(peer.clientId)}:${id}`}
              data-slot="peer-selection"
              data-presence=""
              data-peer={peer.userId}
              data-item={id}
              className="absolute rounded-[3px] outline-2 outline-(--c)"
              style={{
                ...tint(peer.hue),
                left: at.x,
                top: at.y,
                width: rect.w * viewport.zoom,
                height: rect.h * viewport.zoom,
                ...(rect.r % 360 === 0 ? {} : { transform: `rotate(${String(rect.r)}deg)` }),
              }}
            >
              <span className="absolute -top-5 left-0 rounded-sm bg-(--c) px-1.5 text-[11px] font-medium whitespace-nowrap text-on-glyph">
                {firstName(peer.name)}
              </span>
            </div>,
          ];
        }),
      )}
      {peers.map((peer) => {
        if (peer.cursor === null) return null;
        const at = worldToScreen(viewport, peer.cursor);
        return (
          <div
            key={peer.clientId}
            data-slot="peer-cursor"
            data-presence=""
            data-peer={peer.userId}
            className="bd-cursor absolute"
            style={{ ...tint(peer.hue), left: at.x, top: at.y }}
          >
            <svg viewBox="0 0 16 20" width="16" height="20">
              <path
                d="M1 1 15 8.5 8.2 10.2 5.4 17z"
                style={{ fill: 'var(--c)', stroke: 'var(--surface)', strokeWidth: 1.2 }}
              />
            </svg>
            <span className="bd-cname absolute top-3.5 left-3.5 rounded-[10px] bg-(--c) px-[7px] py-0.5 text-[11.5px] font-medium whitespace-nowrap text-on-glyph">
              {firstName(peer.name)}
            </span>
          </div>
        );
      })}
    </div>
  );
}
