import {
  frameMembers,
  frameOutline,
  generateKeyBetween,
  membersByFrame,
  presentedFrames,
  rebalanceTies,
  reorderPresentation,
  resolveWorldRect,
  setFramePresentation,
  setPresentationRank,
  setUpdatedAt,
  zoomToRect,
  type BoardItem,
  type BoardStore,
} from '@wrapt/board-engine';
import { Cell, type BoardUi } from '../board-ui';
import { isInteractive } from '../edit-store';
import { stringData } from '../item-style';

/*
 * The model of the frame panel and Present mode (BD4 T2 and T3): which frames the panel lists, in
 * which order, the state the panel and the presentation keep per open board, and the writes (the
 * presentation toggle, the drag reorder). No React; the components subscribe to the cells.
 */

/** The name a frame without a title shows (the frame tool writes no title). */
export const DEFAULT_FRAME_NAME = 'Frame';

/** Screen px around a frame zoomed to from the panel. */
export const FRAME_PADDING = 80;
/** World units above a frame that its title bar needs, so a zoom to the frame shows it. */
export const TITLE_ROOM = 32;
/** The outline lists at most this many items (mockup `slice(0, 40)`). */
export const OUTLINE_LIMIT = 40;

/** The title of a frame (`d.title`), `Frame` when it has none. */
export function frameName(item: BoardItem): string {
  const title = stringData(item, 'title').trim();
  return title === '' ? DEFAULT_FRAME_NAME : title;
}

export interface FrameRow {
  id: string;
  /** 1-based position in the panel list. */
  number: number;
  name: string;
  /** Items inside the frame. */
  count: number;
  presented: boolean;
}

/** The frames in panel order: the presentation first, then the others (`frameOutline`). */
export function frameRows(store: BoardStore): FrameRow[] {
  const items = store.sortedItems();
  const byId = store.items();
  const counts = membersByFrame(items);
  return frameOutline(items).flatMap((id, index) => {
    const item = byId.get(id);
    if (!item) return [];
    return [
      {
        id,
        number: index + 1,
        name: frameName(item),
        count: counts.get(id)?.length ?? 0,
        presented: item.pr !== null,
      },
    ];
  });
}

/** How many items a frame holds. */
export function frameCount(store: BoardStore, frameId: string): number {
  return frameMembers(store.sortedItems(), frameId).length;
}

export interface OutlineRow {
  id: string;
  type: BoardItem['t'];
  label: string;
}

/**
 * What the outline shows for an item: a frame its name, a Wrapt card its key (never the stored
 * title, which the card face only shows to people who may read the entity), others their text.
 */
export function outlineLabel(item: BoardItem): string {
  if (item.t === 'frame') return frameName(item);
  if (item.t === 'ref_card') {
    const ref = stringData(item, 'ref').trim();
    return ref === '' ? 'Untitled' : ref;
  }
  if (item.t === 'card') {
    const title = stringData(item, 'title').trim();
    if (title !== '') return title;
  }
  const text = item.text.trim();
  return text === '' ? 'Untitled' : text;
}

/** The items of the Outline tab: everything but connectors, in stacking order, at most 40. */
export function outlineRows(store: BoardStore): OutlineRow[] {
  return store
    .sortedItems()
    .filter((item) => item.t !== 'connector' && isInteractive(item.t))
    .slice(0, OUTLINE_LIMIT)
    .map((item) => ({ id: item.id, type: item.t, label: outlineLabel(item) }));
}

/** Zooms to a frame (title bar included, with room around it) and selects it. */
export function zoomToFrame(ui: BoardUi, frameId: string): boolean {
  const store = ui.session.store;
  const rect = resolveWorldRect(store.items(), frameId);
  if (!rect) return false;
  const { size } = ui.state.get();
  store.setViewport(
    zoomToRect(
      size,
      { x: rect.x, y: rect.y - TITLE_ROOM, w: rect.w, h: rect.h + TITLE_ROOM },
      FRAME_PADDING,
    ),
  );
  store.select([frameId]);
  return true;
}

// Writes ---------------------------------------------------------------------------------------

/** Adds a frame to the presentation or removes it: one transaction, one undo step. */
export function togglePresentation(
  store: BoardStore,
  frameId: string,
  presented: boolean,
): boolean {
  store.gestureEnd();
  const changed = setFramePresentation(store, frameId, presented);
  store.gestureEnd();
  return changed;
}

/** The position of a frame in the presentation, -1 when it is not presented. */
export function presentedIndex(store: BoardStore, frameId: string): number {
  return presentedFrames(store.sortedItems()).indexOf(frameId);
}

/**
 * Moves a presented frame to `toIndex` of the presentation (its position in the list after the
 * move). A step to a neighbour or to an end is the engine's `reorderPresentation`; any other jump
 * writes the one new rank itself, so a drag is always one transaction and one undo step. False
 * when the frame is not presented or would not move.
 */
export function movePresented(store: BoardStore, frameId: string, toIndex: number): boolean {
  const items = store.sortedItems();
  const order = presentedFrames(items);
  const from = order.indexOf(frameId);
  if (from < 0) return false;
  const to = Math.max(0, Math.min(order.length - 1, toIndex));
  if (to === from) return false;
  store.gestureEnd();
  let moved: boolean;
  if (to === 0) moved = reorderPresentation(store, [frameId], 'back');
  else if (to === order.length - 1) moved = reorderPresentation(store, [frameId], 'front');
  else if (Math.abs(to - from) === 1) {
    moved = reorderPresentation(store, [frameId], to > from ? 'forward' : 'backward');
  } else {
    const byId = store.items();
    const others = order
      .filter((id) => id !== frameId)
      .map((id) => ({ id, z: byId.get(id)?.pr ?? '' }));
    // Neighbours that share a rank get distinct ones first, so a key fits between any two.
    const repaired = rebalanceTies(others);
    const ranks = others.map((entry) => repaired.get(entry.id) ?? entry.z);
    const key = generateKeyBetween(ranks[to - 1] ?? null, ranks[to] ?? null);
    moved = store.transact(() => {
      for (const [id, rank] of repaired) setPresentationRank(store.doc, id, rank);
      setPresentationRank(store.doc, frameId, key);
      setUpdatedAt(store.doc, frameId, store.now());
      return true;
    });
  }
  store.gestureEnd();
  return moved;
}

// State ----------------------------------------------------------------------------------------

export type PanelTab = 'frames' | 'outline';

/** What the frame panel and Present mode keep for one open board. */
export class FrameUi {
  /** The panel is open by default, as in the mockup (`S.bd.panel`). */
  readonly panel = new Cell<boolean>(true);
  readonly tab = new Cell<PanelTab>('frames');
  /** The index of the presented frame, null when not presenting. */
  readonly step = new Cell<number | null>(null);
}

const states = new WeakMap<BoardUi, FrameUi>();

export function frameUi(ui: BoardUi): FrameUi {
  const existing = states.get(ui);
  if (existing) return existing;
  const created = new FrameUi();
  states.set(ui, created);
  return created;
}

/**
 * Starts Present mode at the first presented frame. A board with no frame in the presentation says
 * so and stays as it is. Anyone who can open the board can present it.
 */
export function startPresenting(ui: BoardUi): boolean {
  const store = ui.session.store;
  if (presentedFrames(store.sortedItems()).length === 0) {
    ui.options.notify?.('Add frames to the presentation first');
    return false;
  }
  ui.stopEditing();
  ui.closeMenu();
  store.clearSelection();
  frameUi(ui).step.set(0);
  return true;
}

export function stopPresenting(ui: BoardUi): void {
  frameUi(ui).step.set(null);
}
