import * as Y from 'yjs';
import type { Viewport } from '../geometry/viewport.ts';
import { BoardIndex } from '../index-spatial/board-index.ts';
import { LOCAL_ORIGIN, getItems } from '../model/doc.ts';
import type { Rng } from '../model/ids.ts';
import { indexById, readAllItems, readItemMap } from '../model/items.ts';
import type { BoardItem } from '../model/types.ts';
import { makeBoardIndexOptions } from '../router/connector.ts';
import { changedItemIds, patchSnapshot } from './snapshot.ts';
import type { Snapshot } from './snapshot.ts';

/** The undo capture window: changes closer together than this merge into one undo step. */
export const UNDO_CAPTURE_MS = 500;

export interface BoardStoreOptions {
  doc: Y.Doc;
  /** The acting user or agent; written to `by` of new items. */
  userId: string;
  /** Clock in ms for `ts` and `up`; injected so tests are deterministic. */
  now: () => number;
  /** Source of randomness for new item ids (a seeded PRNG in tests). */
  rng?: Rng;
  /** Undo merge window in ms (default 500). */
  captureTimeout?: number;
}

export type StoreListener = () => void;

/** The snapshots of one item before and after a document transaction (undefined: absent). */
export interface ItemDelta {
  before: BoardItem | undefined;
  after: BoardItem | undefined;
}

/** What one document transaction did to the snapshots, for `subscribeDoc` listeners. */
export interface DocChange {
  /** The store's `revision` after this change. */
  revision: number;
  /** True for a transaction made here (store commands, undo, redo); false for an applied update. */
  local: boolean;
  /** Every item the transaction touched, by id. */
  deltas: ReadonlyMap<string, ItemDelta>;
}

export type DocListener = (change: DocChange) => void;

function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((id, index) => id === b[index]);
}

/**
 * The editing state of one open board: the document, one per-user undo stack, the selection, the
 * viewport and the spatial index.
 *
 * Undo: ONE `Y.UndoManager` over the `items` map tracks only `LOCAL_ORIGIN`, so undo never
 * reverts what other peers or agents wrote. Changes within `captureTimeout` merge into one undo
 * step (this is what makes typing in one item one step), therefore **callers must call
 * `gestureEnd()` at every gesture boundary** (pointer up, paste, keyboard command, tool change,
 * text editor blur); two commands without a `gestureEnd` between them merge when they are less
 * than 500 ms apart.
 */
export class BoardStore {
  readonly doc: Y.Doc;
  readonly userId: string;
  readonly now: () => number;
  readonly rng: Rng | undefined;
  readonly index: BoardIndex;

  private readonly itemsMap: Y.Map<Y.Map<unknown>>;
  private readonly undoManager: Y.UndoManager;
  private readonly listeners = new Set<StoreListener>();
  private readonly observer: (
    events: Y.YEvent<Y.AbstractType<unknown>>[],
    transaction: Y.Transaction,
  ) => void;
  private readonly docListeners = new Set<DocListener>();
  private readonly notify: () => void;
  private current: Snapshot;
  private revisionCount = 0;
  private orderRevisionCount = 0;
  private selectionIds: readonly string[] = [];
  private viewportState: Viewport = { x: 0, y: 0, zoom: 1 };
  private disposed = false;

  constructor(options: BoardStoreOptions) {
    this.doc = options.doc;
    this.userId = options.userId;
    this.now = options.now;
    this.rng = options.rng;
    this.itemsMap = getItems(options.doc);
    this.index = new BoardIndex(options.doc, makeBoardIndexOptions());
    const list = readAllItems(options.doc);
    this.current = { list, byId: indexById(list) };
    this.undoManager = new Y.UndoManager(this.itemsMap, {
      trackedOrigins: new Set<unknown>([LOCAL_ORIGIN]),
      captureTimeout: options.captureTimeout ?? UNDO_CAPTURE_MS,
    });
    this.notify = () => {
      for (const listener of Array.from(this.listeners)) listener();
    };
    this.observer = (events, transaction) => {
      this.applyEvents(events, transaction);
    };
    this.itemsMap.observeDeep(this.observer);
    this.undoManager.on('stack-item-added', this.notify);
    this.undoManager.on('stack-item-popped', this.notify);
    this.undoManager.on('stack-cleared', this.notify);
  }

  /** Runs `fn` in ONE document transaction with the local origin (the undo manager tracks it). */
  transact<T>(fn: () => T): T {
    return this.doc.transact(fn, LOCAL_ORIGIN);
  }

  // Patches the snapshot with the items the transaction touched; nothing else is read.
  private applyEvents(
    events: readonly Y.YEvent<Y.AbstractType<unknown>>[],
    transaction: Y.Transaction,
  ): void {
    const ids = changedItemIds(events, this.itemsMap);
    if (ids.size === 0) {
      this.notify();
      return;
    }
    const next = new Map<string, BoardItem | undefined>();
    for (const itemId of ids) {
      const map = this.itemsMap.get(itemId);
      next.set(itemId, map ? readItemMap(map, itemId) : undefined);
    }
    const before = this.current;
    const { snapshot, orderChanged } = patchSnapshot(before, next);
    this.current = snapshot;
    this.revisionCount += 1;
    if (orderChanged) this.orderRevisionCount += 1;
    const deltas = new Map<string, ItemDelta>();
    for (const [itemId, after] of next) {
      const prior = before.byId.get(itemId);
      if (prior === undefined && after === undefined) continue;
      deltas.set(itemId, { before: prior, after });
    }
    this.pruneSelection(next);
    const change: DocChange = {
      revision: this.revisionCount,
      local: transaction.local,
      deltas,
    };
    for (const listener of Array.from(this.docListeners)) listener(change);
    this.notify();
  }

  /** Count of document changes applied to the snapshots; goes up by one per transaction. */
  get revision(): number {
    return this.revisionCount;
  }

  /** Count of changes that added, removed or re-ranked items (so `sortedItems()` order changed). */
  get orderRevision(): number {
    return this.orderRevisionCount;
  }

  /** Snapshot of every item by id (iteration order is `(z, id)`). Stable until the next change. */
  items(): ReadonlyMap<string, BoardItem> {
    return this.current.byId;
  }

  /** Snapshot of every item in `(z, id)` order. Stable until the next change. */
  sortedItems(): readonly BoardItem[] {
    return this.current.list;
  }

  item(id: string): BoardItem | undefined {
    return this.current.byId.get(id);
  }

  /**
   * Calls `listener` once per document transaction with what it did to the snapshots. Listeners
   * run inside the Yjs observer and must not write to the document.
   */
  subscribeDoc(listener: DocListener): () => void {
    this.docListeners.add(listener);
    return () => {
      this.docListeners.delete(listener);
    };
  }

  /** Calls `listener` after every document, selection, viewport or undo-stack change. */
  subscribe(listener: StoreListener): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  // Undo ---------------------------------------------------------------------------------------

  /** Ends the current undo step: the next local change starts a new one. */
  gestureEnd(): void {
    this.undoManager.stopCapturing();
  }

  undo(): boolean {
    this.undoManager.stopCapturing();
    return this.undoManager.undo() !== null;
  }

  redo(): boolean {
    this.undoManager.stopCapturing();
    return this.undoManager.redo() !== null;
  }

  get canUndo(): boolean {
    return this.undoManager.canUndo();
  }

  get canRedo(): boolean {
    return this.undoManager.canRedo();
  }

  // Selection ----------------------------------------------------------------------------------

  /** Selected item ids, in selection order. Items that vanish are removed from it. */
  get selection(): readonly string[] {
    return this.selectionIds;
  }

  select(ids: readonly string[]): void {
    const known = this.current.byId;
    const next: string[] = [];
    for (const id of ids) if (known.has(id) && !next.includes(id)) next.push(id);
    this.setSelection(next);
  }

  addToSelection(ids: readonly string[]): void {
    this.select([...this.selectionIds, ...ids]);
  }

  removeFromSelection(ids: readonly string[]): void {
    this.setSelection(this.selectionIds.filter((id) => !ids.includes(id)));
  }

  clearSelection(): void {
    this.setSelection([]);
  }

  private setSelection(next: readonly string[]): void {
    if (sameIds(next, this.selectionIds)) return;
    this.selectionIds = next;
    this.notify();
  }

  private pruneSelection(touched: ReadonlyMap<string, BoardItem | undefined>): void {
    if (this.selectionIds.length === 0) return;
    const next = this.selectionIds.filter(
      (id) => !touched.has(id) || touched.get(id) !== undefined,
    );
    if (next.length !== this.selectionIds.length) this.selectionIds = next;
  }

  // Viewport -----------------------------------------------------------------------------------

  get viewport(): Viewport {
    return this.viewportState;
  }

  setViewport(viewport: Viewport): void {
    const current = this.viewportState;
    if (current.x === viewport.x && current.y === viewport.y && current.zoom === viewport.zoom) {
      return;
    }
    this.viewportState = { x: viewport.x, y: viewport.y, zoom: viewport.zoom };
    this.notify();
  }

  /** Stops observing the document and drops listeners and undo history. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.itemsMap.unobserveDeep(this.observer);
    this.undoManager.off('stack-item-added', this.notify);
    this.undoManager.off('stack-item-popped', this.notify);
    this.undoManager.off('stack-cleared', this.notify);
    this.undoManager.destroy();
    this.index.dispose();
    this.listeners.clear();
    this.docListeners.clear();
  }
}
