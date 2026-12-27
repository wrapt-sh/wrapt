import * as Y from 'yjs';
import { createBoardDoc } from '../model/doc.ts';
import { addItem } from '../model/items.ts';
import type { BoardItem } from '../model/types.ts';
import { createRng, makeItem } from '../testing/index.ts';
import { BoardStore } from './store.ts';

export const USER = 'user:00000000-0000-7000-8000-000000000001';
const SETUP = 'setup';

/** A 12 character item id from a short name. */
export function id(name: string): string {
  return name.padEnd(12, '_');
}

/** Returns the value or throws; keeps tests free of non-null assertions. */
export function must<T>(value: T | undefined | null): T {
  if (value === undefined || value === null) throw new Error('expected a value');
  return value;
}

export interface TestStore {
  doc: Y.Doc;
  store: BoardStore;
  clock: { t: number };
}

/** A store over a fresh (or given) document with a manual clock and a seeded id generator. */
export function makeStore(seed = 1, doc: Y.Doc = createBoardDoc(), userId = USER): TestStore {
  const clock = { t: 1_700_000_000_000 };
  const store = new BoardStore({
    doc,
    userId,
    now: () => clock.t,
    rng: createRng(seed),
  });
  return { doc, store, clock };
}

/** A second replica of `doc` that starts from its full state. */
export function cloneDoc(doc: Y.Doc): Y.Doc {
  const copy = new Y.Doc();
  Y.applyUpdate(copy, Y.encodeStateAsUpdate(doc));
  return copy;
}

/** Number of transactions that changed the document while `fn` ran. */
export function countTransactions(doc: Y.Doc, fn: () => void): number {
  let count = 0;
  const handler = (transaction: Y.Transaction): void => {
    if (transaction.changed.size > 0) count += 1;
  };
  doc.on('afterTransaction', handler);
  try {
    fn();
  } finally {
    doc.off('afterTransaction', handler);
  }
  return count;
}

/** Number of document updates (writes) while `fn` ran. */
export function countUpdates(doc: Y.Doc, fn: () => void): number {
  let count = 0;
  const handler = (): void => {
    count += 1;
  };
  doc.on('update', handler);
  try {
    fn();
  } finally {
    doc.off('update', handler);
  }
  return count;
}

/**
 * The clipboard fixture: frame F (100,100 400x300) holding stickies A (10,10) and B (200,50),
 * a root sticky C at (600,100), connector AB (inside the frame), connector AC (A right side to
 * C left side) and a free-standing connector.
 */
export function clipboardBoard(doc: Y.Doc): void {
  const spec = (overrides: Parameters<typeof makeItem>[0]): ReturnType<typeof makeItem> =>
    makeItem({ by: USER, ...overrides });
  addItem(doc, spec({ id: id('F'), t: 'frame', g: [100, 100, 400, 300, 0, null], z: 'a0' }), SETUP);
  addItem(
    doc,
    spec({ id: id('A'), g: [10, 10, 50, 50, 0, id('F')], z: 'a1', text: 'alpha' }),
    SETUP,
  );
  addItem(
    doc,
    spec({ id: id('B'), g: [200, 50, 50, 50, 0, id('F')], z: 'a2', text: 'beta' }),
    SETUP,
  );
  addItem(
    doc,
    spec({ id: id('C'), g: [600, 100, 100, 100, 0, null], z: 'a3', text: 'gamma' }),
    SETUP,
  );
  addItem(
    doc,
    spec({
      id: id('AB'),
      t: 'connector',
      g: [160, 135, 240, 15, 0, null],
      z: 'a4',
      c: {
        a: { i: id('A'), s: 'r', o: 0.5, pt: [160, 135] },
        b: { i: id('B'), s: 'l', o: 0.5, pt: [300, 175] },
        shape: 'straight',
      },
    }),
    SETUP,
  );
  addItem(
    doc,
    spec({
      id: id('AC'),
      t: 'connector',
      g: [160, 135, 440, 15, 0, null],
      z: 'a5',
      c: {
        a: { i: id('A'), s: 'r', o: 0.5, pt: [160, 135] },
        b: { i: id('C'), s: 'l', o: 0.5, pt: [600, 150] },
        shape: 'straight',
      },
    }),
    SETUP,
  );
  addItem(
    doc,
    spec({
      id: id('FREE'),
      t: 'connector',
      g: [0, 0, 50, 50, 0, null],
      z: 'a6',
      c: { a: { x: 0, y: 0 }, b: { x: 50, y: 50 }, shape: 'straight' },
    }),
    SETUP,
  );
}

export function idsOf(items: readonly BoardItem[]): string[] {
  return items.map((item) => item.id);
}
