import {
  addItem,
  createBoardDoc,
  generateNKeysBetween,
  ToolController,
  type AddItemSpec,
  type BoardItem,
  type ItemType,
  type PointerInput,
} from '@wrapt/board-engine';
import { createRng } from '@wrapt/board-engine/testing';
import type { WraptYProvider } from '@wrapt/editor/provider';
import type { Awareness } from 'y-protocols/awareness';
import { BoardUi, type BoardUiOptions } from './board-ui';
import { BoardEditStore } from './edit-store';
import type { BoardSession } from './session';

/** Test helpers: a board store and session without a socket, and item and pointer builders. */

export const TEST_USER = 'user:00000000-0000-7000-8000-000000000001';

export const itemId = (n: number): string => `bd${String(n).padStart(10, '0')}`;

export interface TestItem {
  n: number;
  t?: ItemType;
  x: number;
  y: number;
  w?: number;
  h?: number;
  text?: string;
  s?: Record<string, unknown>;
  d?: Record<string, unknown>;
  lock?: boolean;
  c?: Record<string, unknown>;
  /** The number of the parent frame; x and y are then relative to it. */
  parent?: number;
}

/** A store over a document made of `items`, written with a non-local origin (no undo history). */
export function makeBoardStore(items: readonly TestItem[] = []): BoardEditStore {
  const doc = createBoardDoc();
  const ranks = generateNKeysBetween(null, null, Math.max(1, items.length));
  items.forEach((item, index) => {
    const spec: AddItemSpec = {
      id: itemId(item.n),
      t: item.t ?? 'sticky',
      g: [
        item.x,
        item.y,
        item.w ?? 100,
        item.h ?? 100,
        0,
        item.parent === undefined ? null : itemId(item.parent),
      ],
      z: ranks[index] ?? 'a0',
      by: TEST_USER,
      ts: 1_700_000_000_000,
      ...(item.text === undefined ? {} : { text: item.text }),
      ...(item.s === undefined ? {} : { s: item.s }),
      ...(item.d === undefined ? {} : { d: item.d }),
      ...(item.lock === undefined ? {} : { lock: item.lock }),
      ...(item.c === undefined ? {} : { c: item.c }),
    };
    addItem(doc, spec, 'setup');
  });
  return new BoardEditStore({
    doc,
    userId: TEST_USER,
    now: () => 1_700_000_000_000,
    rng: createRng(7),
  });
}

/** A session around a store: no provider, no awareness (the parts a canvas test does not read). */
export function fakeSession(store: BoardEditStore = makeBoardStore()): BoardSession {
  return {
    docRef: 'test-board',
    doc: store.doc,
    awareness: {} as Awareness,
    provider: {} as WraptYProvider,
    store,
    controller: new ToolController(store),
    restored: false,
    offline: null,
    destroy: () => {
      store.dispose();
    },
  };
}

export function fakeUi(
  store: BoardEditStore = makeBoardStore(),
  options: BoardUiOptions = {},
  readOnly = false,
): BoardUi {
  const ui = new BoardUi(fakeSession(store), options, readOnly);
  if (!readOnly) ui.setReadOnly(false);
  return ui;
}

/** A pointer input at a world point (zoom 1 and no pan: the screen point is the same). */
export function pointerAt(
  type: PointerInput['type'],
  at: { x: number; y: number },
  mods: Partial<Pick<PointerInput, 'shift' | 'alt' | 'meta' | 'button'>> = {},
): PointerInput {
  return {
    type,
    world: at,
    screen: at,
    shift: mods.shift ?? false,
    alt: mods.alt ?? false,
    meta: mods.meta ?? false,
    button: mods.button ?? 0,
    time: 0,
  };
}

/** A whole item as the engine reads it, for the item view tests. */
export function boardItem(over: Partial<BoardItem> & Pick<BoardItem, 't'>): BoardItem {
  return {
    id: itemId(1),
    g: [0, 0, 150, 150, 0, null],
    z: 'a0',
    lock: false,
    s: {},
    d: {},
    c: null,
    by: TEST_USER,
    ts: 1,
    up: 1,
    pr: null,
    text: '',
    ...over,
  };
}
