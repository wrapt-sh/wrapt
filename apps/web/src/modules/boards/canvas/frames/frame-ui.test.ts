import {
  presentedFrames,
  resolveWorldRect,
  setFramePresentation,
  setPresentationRank,
  type BoardStore,
} from '@wrapt/board-engine';
import { describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore, type TestItem } from '../test-support';
import {
  frameName,
  frameRows,
  frameUi,
  movePresented,
  outlineRows,
  presentedIndex,
  startPresenting,
  stopPresenting,
  togglePresentation,
  zoomToFrame,
} from './frame-ui';

const frame = (n: number, title: string | undefined, x = 0): TestItem => ({
  n,
  t: 'frame',
  x,
  y: 0,
  w: 300,
  h: 200,
  ...(title === undefined ? {} : { d: { title } }),
});

function must<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('expected a value');
  return value;
}

/** Presents the frames of `numbers`, in that order. */
function present(store: BoardStore, ...numbers: number[]): void {
  for (const n of numbers) setFramePresentation(store, itemId(n), true);
}

describe('frame names and rows (BD4 T2, T3)', () => {
  it('names a frame by its title, "Frame" when it has none', () => {
    const store = makeBoardStore([frame(1, 'Start'), frame(2, undefined), frame(3, '  ')]);
    expect([1, 2, 3].map((n) => frameName(must(store.item(itemId(n)))))).toEqual([
      'Start',
      'Frame',
      'Frame',
    ]);
  });

  it('lists the presented frames first, then the rest, numbered, with live counts', () => {
    const store = makeBoardStore([
      frame(1, 'One'),
      frame(2, 'Two', 400),
      frame(3, 'Three', 800),
      { n: 4, x: 10, y: 10, parent: 3 },
      { n: 5, x: 20, y: 20, parent: 3 },
      { n: 6, x: 10, y: 10, parent: 1 },
    ]);
    present(store, 3, 2);
    expect(frameRows(store)).toEqual([
      { id: itemId(3), number: 1, name: 'Three', count: 2, presented: true },
      { id: itemId(2), number: 2, name: 'Two', count: 0, presented: true },
      { id: itemId(1), number: 3, name: 'One', count: 1, presented: false },
    ]);
  });

  it('lists up to 40 items in the outline, no connectors, a card by its key and never its title', () => {
    const items: TestItem[] = Array.from({ length: 45 }, (_, index) => ({
      n: index + 1,
      x: index * 10,
      y: 0,
      text: `Note ${String(index + 1)}`,
    }));
    const store = makeBoardStore([
      frame(100, 'Release'),
      {
        n: 101,
        t: 'ref_card',
        x: 0,
        y: 300,
        d: { ref: 'T-205', title: 'Secret roadmap' },
      },
      {
        n: 102,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 0, y: 0 }, b: { x: 5, y: 5 }, shape: 'straight' },
      },
      ...items,
    ]);
    const rows = outlineRows(store);
    expect(rows).toHaveLength(40);
    expect(rows.some((row) => row.type === 'connector')).toBe(false);
    expect(rows[0]).toEqual({ id: itemId(100), type: 'frame', label: 'Release' });
    expect(rows[1]).toEqual({ id: itemId(101), type: 'ref_card', label: 'T-205' });
    expect(rows[2]?.label).toBe('Note 1');
  });
});

describe('the presentation order (BD4 T3)', () => {
  const four = () => {
    const store = makeBoardStore([
      frame(1, 'A'),
      frame(2, 'B', 400),
      frame(3, 'C', 800),
      frame(4, 'D', 1200),
    ]);
    present(store, 1, 2, 3, 4);
    return store;
  };
  const order = (store: BoardStore) =>
    presentedFrames(store.sortedItems()).map((id) => id.slice(-1));

  it('toggles a frame in and out of the presentation, one undo step each', () => {
    const store = makeBoardStore([frame(1, 'A')]);
    expect(togglePresentation(store, itemId(1), true)).toBe(true);
    expect(store.item(itemId(1))?.pr).not.toBeNull();
    expect(togglePresentation(store, itemId(1), false)).toBe(true);
    expect(store.item(itemId(1))?.pr).toBeNull();
    // Nothing to do when the state already is the wanted one.
    expect(togglePresentation(store, itemId(1), false)).toBe(false);
  });

  it.each([
    ['to the front of the list', 3, 0, '4123'],
    ['to the end', 0, 3, '2341'],
    ['one step down', 1, 2, '1324'],
    ['one step up', 2, 1, '1324'],
    ['a jump over two', 0, 2, '2314'],
    ['a jump back over two', 3, 1, '1423'],
  ])('moves a frame %s in one undo step', (_name, from, to, expected) => {
    const store = four();
    const id = must(presentedFrames(store.sortedItems())[from]);
    expect(movePresented(store, id, to)).toBe(true);
    expect(order(store)).toEqual(expected.split(''));
    // One step undoes the whole move, whatever route the write took.
    store.undo();
    expect(order(store)).toEqual(['1', '2', '3', '4']);
  });

  it('does not move a frame to where it is, nor one that is not presented', () => {
    const store = four();
    const first = must(presentedFrames(store.sortedItems())[0]);
    expect(movePresented(store, first, 0)).toBe(false);
    setFramePresentation(store, first, false);
    expect(movePresented(store, first, 2)).toBe(false);
    expect(presentedIndex(store, first)).toBe(-1);
  });

  it('repairs frames that share a presentation rank before it inserts one', () => {
    const store = four();
    // Two peers added the same rank: three frames tie, and a jump still lands between neighbours.
    for (const n of [1, 2, 3]) setPresentationRank(store.doc, itemId(n), 'a1');
    setPresentationRank(store.doc, itemId(4), 'a2');
    expect(order(store)).toEqual(['1', '2', '3', '4']);
    expect(movePresented(store, itemId(1), 2)).toBe(true);
    expect(order(store)).toEqual(['2', '3', '1', '4']);
  });
});

describe('zoom and Present state (BD4 T3)', () => {
  it('zooms to a frame with room around it and selects it', () => {
    const store = makeBoardStore([frame(1, 'A', 2000)]);
    const ui = fakeUi(store);
    expect(zoomToFrame(ui, itemId(1))).toBe(true);
    expect(store.selection).toEqual([itemId(1)]);
    const rect = must(resolveWorldRect(store.items(), itemId(1)));
    const { x, y, zoom } = store.viewport;
    // The frame is on screen, wholly, inside the 80 px padding.
    expect(rect.x * zoom + x).toBeGreaterThanOrEqual(80 - 0.5);
    expect((rect.x + rect.w) * zoom + x).toBeLessThanOrEqual(1440 - 80 + 0.5);
    expect(rect.y * zoom + y).toBeGreaterThan(0);
    expect(zoomToFrame(ui, 'nope')).toBe(false);
  });

  it('starts at the first presented frame and clears the selection', () => {
    const store = makeBoardStore([frame(1, 'A'), frame(2, 'B', 400)]);
    present(store, 2);
    store.select([itemId(1)]);
    const ui = fakeUi(store);
    expect(startPresenting(ui)).toBe(true);
    expect(frameUi(ui).step.get()).toBe(0);
    expect(store.selection).toEqual([]);
    stopPresenting(ui);
    expect(frameUi(ui).step.get()).toBeNull();
  });

  it('says to add frames first when the presentation is empty, even to a viewer', () => {
    const store = makeBoardStore([frame(1, 'A')]);
    const notify = vi.fn();
    const ui = fakeUi(store, { notify }, true);
    expect(startPresenting(ui)).toBe(false);
    expect(notify).toHaveBeenCalledWith('Add frames to the presentation first');
    expect(frameUi(ui).step.get()).toBeNull();
  });

  it('lets a viewer present a board that has a presentation', () => {
    const store = makeBoardStore([frame(1, 'A')]);
    present(store, 1);
    const ui = fakeUi(store, {}, true);
    expect(startPresenting(ui)).toBe(true);
  });

  it('opens the panel by default, on the Frames tab', () => {
    const ui = fakeUi();
    expect(frameUi(ui).panel.get()).toBe(true);
    expect(frameUi(ui).tab.get()).toBe('frames');
    expect(frameUi(ui)).toBe(frameUi(ui));
  });
});
