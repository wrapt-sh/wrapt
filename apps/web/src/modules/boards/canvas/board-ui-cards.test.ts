import { describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore, pointerAt } from './test-support';

const card = {
  n: 1,
  t: 'ref_card' as const,
  x: 100,
  y: 100,
  w: 280,
  h: 92,
  d: { ref: 'T-205', title: 'Fix checkout' },
};

describe('pasting references (BD4 T4)', () => {
  it.each(['T-205', '[[T-205]]'])('turns %s into a Wrapt card at the pointer', (text) => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    ui.pasteText(text, { x: 400, y: 300 });
    const item = store.sortedItems()[0];
    expect(item?.t).toBe('ref_card');
    expect(item?.d['ref']).toBe('T-205');
    expect(item?.g.slice(0, 4)).toEqual([260, 254, 280, 92]);
    expect(store.selection).toEqual([item?.id]);
  });

  it('turns the task link into a Wrapt card', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    ui.pasteText(`${window.location.origin}/tasks/T-205`, { x: 0, y: 0 });
    expect(store.sortedItems()[0]?.d['ref']).toBe('T-205');
  });

  it('still turns other text into a text item', () => {
    const store = makeBoardStore();
    fakeUi(store).pasteText('see T-205 later', { x: 0, y: 0 });
    expect(store.sortedItems()[0]?.t).toBe('text');
  });

  it('puts nothing on the board for a read-only person', () => {
    const store = makeBoardStore();
    fakeUi(store, {}, true).pasteText('T-205', { x: 0, y: 0 });
    expect(store.sortedItems()).toHaveLength(0);
  });
});

describe('clicking a Wrapt card (BD4 T4)', () => {
  const click = (ui: ReturnType<typeof fakeUi>, to = { x: 200, y: 140 }) => {
    ui.pointer(pointerAt('down', { x: 200, y: 140 }));
    ui.pointer(pointerAt('move', to));
    ui.pointer(pointerAt('up', to));
  };

  it('opens the entity drawer on a click', () => {
    const openRef = vi.fn();
    const ui = fakeUi(makeBoardStore([card]), { openRef });
    click(ui);
    expect(openRef).toHaveBeenCalledWith('T-205');
  });

  it('opens it for a read-only person too', () => {
    const openRef = vi.fn();
    const ui = fakeUi(makeBoardStore([card]), { openRef }, true);
    click(ui);
    expect(openRef).toHaveBeenCalledWith('T-205');
  });

  it('does not open it after a drag (the card moves instead)', () => {
    const openRef = vi.fn();
    const store = makeBoardStore([card]);
    const ui = fakeUi(store, { openRef });
    click(ui, { x: 260, y: 200 });
    expect(openRef).not.toHaveBeenCalled();
    expect(store.item(itemId(1))?.g[0]).not.toBe(100);
  });

  it('does not open it on a shift click (it selects)', () => {
    const openRef = vi.fn();
    const store = makeBoardStore([card]);
    const ui = fakeUi(store, { openRef });
    ui.pointer(pointerAt('down', { x: 200, y: 140 }, { shift: true }));
    ui.pointer(pointerAt('up', { x: 200, y: 140 }, { shift: true }));
    expect(openRef).not.toHaveBeenCalled();
    expect(store.selection).toEqual([itemId(1)]);
  });

  it('does not open a sticky', () => {
    const openRef = vi.fn();
    const ui = fakeUi(makeBoardStore([{ n: 2, x: 100, y: 100, w: 280, h: 92 }]), { openRef });
    click(ui);
    expect(openRef).not.toHaveBeenCalled();
  });
});

describe('addRefCard (Add Wrapt item)', () => {
  it('inserts a card of the entity in one undo step', () => {
    const store = makeBoardStore();
    const ui = fakeUi(store);
    const id = ui.addRefCard('N-12', { x: 500, y: 500 });
    expect(store.item(id ?? '')?.d['ref']).toBe('N-12');
    store.undo();
    expect(store.sortedItems()).toHaveLength(0);
  });
});
