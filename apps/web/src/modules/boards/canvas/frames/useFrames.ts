import type { BoardStore } from '@wrapt/board-engine';
import { useCallback, useMemo, useSyncExternalStore } from 'react';
import type { BoardUi, Cell } from '../board-ui';
import { useStoreChange } from '../store-hooks';
import { frameCount, frameRows, outlineRows, type FrameRow, type OutlineRow } from './frame-ui';

/** The value of a UI cell, re-read when it changes. */
export function useCell<T>(cell: Cell<T>): T {
  return useSyncExternalStore(cell.subscribe, cell.get, cell.get);
}

/** The frames of the panel, in panel order; recomputed when the document changes. */
export function useFrameRows(ui: BoardUi): FrameRow[] {
  const store = ui.session.store;
  const revision = useStoreChange(store, 'doc');
  // eslint-disable-next-line react-hooks/exhaustive-deps -- `revision` is the document's change counter
  return useMemo(() => frameRows(store), [store, revision]);
}

/** The items of the Outline tab; recomputed when the document changes. */
export function useOutlineRows(ui: BoardUi): OutlineRow[] {
  const store = ui.session.store;
  const revision = useStoreChange(store, 'doc');
  // eslint-disable-next-line react-hooks/exhaustive-deps -- `revision` is the document's change counter
  return useMemo(() => outlineRows(store), [store, revision]);
}

/**
 * How many items a frame holds, live. The snapshot is a number, so a frame view renders again only
 * when its own count changes, not at every change of the board.
 */
export function useFrameCount(store: BoardStore | null, frameId: string): number {
  const subscribe = useCallback(
    (listener: () => void) => (store === null ? () => undefined : store.subscribe(listener)),
    [store],
  );
  return useSyncExternalStore(
    subscribe,
    () => (store === null ? 0 : frameCount(store, frameId)),
    () => 0,
  );
}
