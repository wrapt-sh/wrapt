import { describe, expect, it, vi } from 'vitest';
import { setGeometry } from '../model/items.ts';
import { resolveConnector } from '../router/connector.ts';
import { createConnector, lockItems } from '../store/commands.ts';
import { countTransactions } from '../store/fixtures.ts';
import { drag, geometry, id, key, must, pointer, rig, toolsBoard } from './fixtures.ts';

function setup(): ReturnType<typeof rig> {
  const r = rig();
  toolsBoard(r.doc);
  return r;
}

describe('select: clicks and marquee', () => {
  it('click selects the topmost item, shift toggles, empty clears', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 50, y: 50 });
    expect(r.store.selection).toEqual([id('A')]);
    drag(r, { x: 350, y: 50 }, { x: 350, y: 50 }, { shift: true });
    expect(r.store.selection).toEqual([id('A'), id('B')]);
    drag(r, { x: 50, y: 50 }, { x: 50, y: 50 }, { shift: true });
    expect(r.store.selection).toEqual([id('B')]);
    drag(r, { x: 500, y: 200 }, { x: 500, y: 200 });
    expect(r.store.selection).toEqual([]);
  });

  it('picks the child above its frame and the frame only by its border or title', () => {
    const r = setup();
    drag(r, { x: 100, y: 400 }, { x: 100, y: 400 });
    expect(r.store.selection).toEqual([id('C')]);
    drag(r, { x: 300, y: 500 }, { x: 300, y: 500 });
    expect(r.store.selection).toEqual([]);
    drag(r, { x: 200, y: 300 }, { x: 200, y: 300 });
    expect(r.store.selection).toEqual([id('F')]);
    drag(r, { x: 200, y: 290 }, { x: 200, y: 290 });
    expect(r.store.selection).toEqual([id('F')]);
  });

  it('a marquee selects what it touches, shift adds, and never writes', () => {
    const r = setup();
    let outputs: ReturnType<typeof drag> = [];
    const count = countTransactions(r.doc, () => {
      outputs = drag(r, { x: -20, y: -20 }, { x: 320, y: 50 });
    });
    expect(count).toBe(0);
    expect(r.store.selection).toEqual([id('A'), id('B')]);
    expect(outputs[1]?.preview?.marquee).toEqual({ x: -20, y: -20, w: 340, h: 70 });
    drag(r, { x: 590, y: -20 }, { x: 650, y: 50 }, { shift: true });
    expect(r.store.selection).toEqual([id('A'), id('B'), id('D')]);
  });

  it('a marquee takes a frame only when it contains it', () => {
    const r = setup();
    drag(r, { x: 10, y: 350 }, { x: 390, y: 650 }, {});
    // The press at (10, 350) is inside the frame body (not a pick), so this is a marquee.
    expect(r.store.selection).toEqual([id('C')]);
    drag(r, { x: -10, y: 290 }, { x: 410, y: 610 });
    expect(r.store.selection).toEqual([id('F'), id('C')]);
  });
});

describe('select: move', () => {
  it('previews while dragging, writes nothing, and commits one transaction on release', () => {
    const r = setup();
    pointer(r, 'down', { x: 50, y: 50 });
    let moves = 0;
    const during = countTransactions(r.doc, () => {
      const out = pointer(r, 'move', { x: 70, y: 60 });
      moves += out.preview?.ghosts.length ?? 0;
      pointer(r, 'move', { x: 80, y: 70 });
    });
    expect(during).toBe(0);
    expect(moves).toBe(1);
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
    let committed = false;
    const onUp = countTransactions(r.doc, () => {
      committed = pointer(r, 'up', { x: 80, y: 70 }).committed;
    });
    expect(onUp).toBe(1);
    expect(committed).toBe(true);
    expect(geometry(r, id('A'))).toEqual([30, 20, 100, 100, 0, null]);
  });

  it('a drag with a 700 ms pause commits once and one undo restores the start', () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      const r = setup();
      pointer(r, 'down', { x: 50, y: 50 });
      pointer(r, 'move', { x: 70, y: 60 });
      vi.advanceTimersByTime(700);
      pointer(r, 'move', { x: 90, y: 80 });
      vi.advanceTimersByTime(700);
      pointer(r, 'move', { x: 80, y: 70 });
      const count = countTransactions(r.doc, () => {
        pointer(r, 'up', { x: 80, y: 70 });
      });
      expect(count).toBe(1);
      expect(r.store.undo()).toBe(true);
      expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
      expect(r.store.canUndo).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('two gestures 100 ms apart undo separately', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 80, y: 70 });
    r.clock.t += 100;
    drag(r, { x: 350, y: 50 }, { x: 380, y: 70 });
    r.store.undo();
    expect(geometry(r, id('B'))).toEqual([300, 0, 100, 100, 0, null]);
    expect(geometry(r, id('A'))).toEqual([30, 20, 100, 100, 0, null]);
    r.store.undo();
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
  });

  it('snaps to another item and shows a guide', () => {
    const r = setup();
    const out = drag(r, { x: 50, y: 50 }, { x: 200, y: 53 });
    expect(geometry(r, id('A'))).toEqual([150, 0, 100, 100, 0, null]);
    const guides = out[1]?.preview?.guides ?? [];
    expect(guides.some((guide) => guide.axis === 'y' && guide.pos === 0)).toBe(true);
  });

  it('snaps to the grid when the board has one and Cmd disables snapping', () => {
    const r = setup();
    r.doc.getMap('meta').set('grid', true);
    drag(r, { x: 50, y: 50 }, { x: 73, y: 67 });
    expect(geometry(r, id('A'))).toEqual([20, 20, 100, 100, 0, null]);
    drag(r, { x: 70, y: 70 }, { x: 93, y: 87 }, { meta: true });
    expect(geometry(r, id('A'))).toEqual([43, 37, 100, 100, 0, null]);
  });

  it('does not move locked items', () => {
    const r = setup();
    lockItems(r.store, [id('A')]);
    const count = countTransactions(r.doc, () => {
      drag(r, { x: 50, y: 50 }, { x: 80, y: 70 });
    });
    expect(count).toBe(0);
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
  });

  it('Alt drag duplicates in one transaction and leaves the original', () => {
    const r = setup();
    const before = r.store.sortedItems().length;
    let ghostIds: (string | null)[] = [];
    const count = countTransactions(r.doc, () => {
      const out = drag(r, { x: 50, y: 50 }, { x: 80, y: 70 }, { alt: true });
      ghostIds = out[1]?.preview?.ghosts.map((ghost) => ghost.id) ?? [];
    });
    expect(count).toBe(1);
    expect(ghostIds).toEqual([null]);
    expect(r.store.sortedItems().length).toBe(before + 1);
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
    const copy = must(r.store.item(must(r.store.selection[0])));
    expect(copy.g).toEqual([30, 20, 100, 100, 0, null]);
    expect(copy.text).toBe('alpha');
  });

  it('dropping on a frame reparents, dragging out clears the parent', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 150, y: 400 });
    expect(geometry(r, id('A'))).toEqual([100, 50, 100, 100, 0, id('F')]);
    drag(r, { x: 60, y: 400 }, { x: 660, y: 100 });
    expect(geometry(r, id('C'))).toEqual([650, 50, 100, 100, 0, null]);
  });

  it('moving a frame moves its children with it, once', () => {
    const r = setup();
    drag(r, { x: 200, y: 300 }, { x: 230, y: 340 });
    expect(geometry(r, id('F'))).toEqual([30, 340, 400, 300, 0, null]);
    expect(geometry(r, id('C'))).toEqual([50, 50, 100, 100, 0, id('F')]);
  });

  it('shift locks the drag to one axis', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 80, y: 62 }, { shift: true });
    expect(geometry(r, id('A'))).toEqual([30, 0, 100, 100, 0, null]);
  });

  it('Escape abandons a drag without writing', () => {
    const r = setup();
    pointer(r, 'down', { x: 50, y: 50 });
    pointer(r, 'move', { x: 90, y: 90 });
    const count = countTransactions(r.doc, () => {
      key(r, 'Escape');
      pointer(r, 'up', { x: 90, y: 90 });
    });
    expect(count).toBe(0);
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
    expect(r.store.selection).toEqual([id('A')]);
  });
});

describe('select: resize and rotate', () => {
  it('resizes with the south-east handle in one transaction', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 50, y: 50 });
    const handles = must(pointer(r, 'move', { x: 500, y: 200 }).preview).handles;
    expect(handles.map((handle) => handle.kind)).toContain('rotate');
    pointer(r, 'down', { x: 100, y: 100 });
    const during = countTransactions(r.doc, () => {
      const out = pointer(r, 'move', { x: 160, y: 140 });
      expect(out.preview?.ghosts[0]?.rect).toEqual({ x: 0, y: 0, w: 160, h: 140 });
    });
    expect(during).toBe(0);
    const count = countTransactions(r.doc, () => {
      pointer(r, 'up', { x: 160, y: 140 });
    });
    expect(count).toBe(1);
    expect(geometry(r, id('A'))).toEqual([0, 0, 160, 140, 0, null]);
    r.store.undo();
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
  });

  it('offers no rotation handle for a frame (BRD-FR-13)', () => {
    const r = setup();
    r.store.select([id('F')]);
    const handles = must(pointer(r, 'move', { x: 700, y: 700 }).preview).handles;
    expect(handles.map((handle) => handle.kind)).toContain('se');
    expect(handles.map((handle) => handle.kind)).not.toContain('rotate');
  });

  it('resizes with the north-west handle and never inverts', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 50, y: 50 });
    drag(r, { x: 0, y: 0 }, { x: 20, y: 30 });
    expect(geometry(r, id('A'))).toEqual([20, 30, 80, 70, 0, null]);
    drag(r, { x: 20, y: 30 }, { x: 500, y: 500 });
    const g = geometry(r, id('A'));
    expect(g[2]).toBeGreaterThanOrEqual(1);
    expect(g[3]).toBeGreaterThanOrEqual(1);
  });

  it('resizes a rotated item along its own axes', () => {
    const r = setup();
    const a = id('A');
    // A 200 x 100 item turned 90 degrees: its east handle sits below the centre.
    setGeometry(r.doc, a, [0, 0, 200, 100, 90, null]);
    drag(r, { x: 100, y: 50 }, { x: 100, y: 50 });
    drag(r, { x: 100, y: 150 }, { x: 100, y: 180 });
    expect(geometry(r, a)).toEqual([-15, 15, 230, 100, 90, null]);
  });

  it('rotates with the rotation handle, snapping to 15 degrees with shift', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 50, y: 50 });
    const out = drag(r, { x: 50, y: -24 }, { x: 150, y: 50 });
    expect(out[1]?.preview?.ghosts[0]?.rotation).toBe(90);
    expect(geometry(r, id('A'))[4]).toBe(90);
    drag(r, { x: 124, y: 50 }, { x: 150, y: 20 }, { shift: true });
    expect(geometry(r, id('A'))[4]).toBe(75);
  });
});

describe('select: text editing and connector ends', () => {
  it('double click on a text item and Enter ask for text editing', () => {
    const r = setup();
    const out = pointer(r, 'dblclick', { x: 50, y: 50 });
    expect(out.effects).toEqual([{ type: 'edit-text', id: id('A') }]);
    expect(pointer(r, 'dblclick', { x: 200, y: 200 }).effects).toEqual([]);
    r.store.select([id('B')]);
    expect(key(r, 'Enter').effects).toEqual([{ type: 'edit-text', id: id('B') }]);
    r.store.select([id('B'), id('A')]);
    expect(key(r, 'Enter').effects).toEqual([]);
  });

  it('dragging a connector end retargets it: free, then attached', () => {
    const r = setup();
    const cid = must(createConnector(r.store, { i: id('A'), s: 'r' }, { i: id('B'), s: 'l' }));
    r.store.select([cid]);
    r.store.gestureEnd();
    const end = must(resolveConnector(r.store.items(), cid)).end.point;
    const out = drag(r, end, { x: 500, y: 200 }, {}, [{ x: 450, y: 150 }]);
    expect(out[1]?.preview?.connectorPreview?.points.length).toBeGreaterThan(1);
    expect(r.store.item(cid)?.c?.['b']).toEqual({ x: 500, y: 200 });
    const free = must(resolveConnector(r.store.items(), cid)).end.point;
    const out2 = drag(r, free, { x: 650, y: 50 });
    expect(out2[1]?.preview?.connectorPreview?.targetId).toBe(id('D'));
    expect(r.store.item(cid)?.c?.['b']).toMatchObject({ i: id('D'), s: 'auto' });
    expect(r.store.item(cid)?.c?.['a']).toMatchObject({ i: id('A') });
  });
});
