import { describe, expect, it } from 'vitest';
import { createConnector } from '../store/commands.ts';
import { countTransactions } from '../store/fixtures.ts';
import { drag, id, key, must, pointer, rig, toolsBoard } from './fixtures.ts';
import type { Rig } from './fixtures.ts';

function setup(): Rig {
  const r = rig();
  toolsBoard(r.doc);
  return r;
}

describe('create tools', () => {
  it('a click places a default-size sticky centred on the point, selects it, edits it', () => {
    const r = setup();
    key(r, 'n');
    expect(r.c.tool).toBe('sticky');
    let out = drag(r, { x: 200, y: 200 }, { x: 200, y: 200 });
    const count = countTransactions(r.doc, () => {
      out = drag(r, { x: 500, y: 200 }, { x: 500, y: 200 });
    });
    expect(count).toBe(0);
    // The first click already created one and left the tool, so this one only clicked on empty.
    expect(r.c.tool).toBe('select');
    expect(out.length).toBe(3);
    const created = r.store.sortedItems().filter((item) => item.text === '' && item.t === 'sticky');
    expect(created.length).toBe(1);
    expect(created[0]?.g).toEqual([125, 125, 150, 150, 0, null]);
  });

  it('commits one item in one transaction, then selects, edits and returns to select', () => {
    const r = setup();
    key(r, 'n');
    pointer(r, 'down', { x: 500, y: 200 });
    const count = countTransactions(r.doc, () => {
      const out = pointer(r, 'up', { x: 500, y: 200 });
      expect(out.committed).toBe(true);
      expect(out.effects).toContainEqual({ type: 'tool-changed', tool: 'select' });
      const made = must(r.store.selection[0]);
      expect(out.effects).toContainEqual({ type: 'edit-text', id: made });
    });
    expect(count).toBe(1);
    expect(r.c.tool).toBe('select');
    expect(r.store.selection.length).toBe(1);
  });

  it('a drag sizes the item with a ghost and creates it on release', () => {
    const r = setup();
    key(r, 's');
    pointer(r, 'down', { x: 450, y: 100 });
    const during = countTransactions(r.doc, () => {
      const out = pointer(r, 'move', { x: 650, y: 200 });
      expect(out.preview?.ghosts).toEqual([
        { id: null, rect: { x: 450, y: 100, w: 200, h: 100 }, rotation: 0 },
      ]);
    });
    expect(during).toBe(0);
    pointer(r, 'up', { x: 650, y: 200 });
    const item = must(r.store.item(must(r.store.selection[0])));
    expect(item.t).toBe('shape');
    expect(item.g).toEqual([450, 100, 200, 100, 0, null]);
  });

  it('a drag from bottom right to top left makes a positive rectangle', () => {
    const r = setup();
    key(r, 'k');
    drag(r, { x: 700, y: 300 }, { x: 500, y: 200 });
    expect(must(r.store.item(must(r.store.selection[0]))).g).toEqual([500, 200, 200, 100, 0, null]);
  });

  it('every create tool makes its type; text types ask for editing, frames do not', () => {
    const cases = [
      ['n', 'sticky', true],
      ['t', 'text', true],
      ['s', 'shape', true],
      ['k', 'card', true],
      ['f', 'frame', false],
    ] as const;
    for (const [k, type, edits] of cases) {
      const r = setup();
      key(r, k);
      const out = drag(r, { x: 800, y: 800 }, { x: 800, y: 800 });
      expect(must(r.store.item(must(r.store.selection[0]))).t).toBe(type);
      const effects = out.flatMap((o) => o.effects);
      expect(effects.some((e) => e.type === 'edit-text')).toBe(edits);
    }
  });

  it('an item created over a frame joins it', () => {
    const r = setup();
    key(r, 'n');
    drag(r, { x: 250, y: 500 }, { x: 250, y: 500 });
    const item = must(r.store.item(must(r.store.selection[0])));
    expect(item.g).toEqual([175, 125, 150, 150, 0, id('F')]);
  });

  it('Shift on release and a repeated key keep the tool', () => {
    const r = setup();
    key(r, 'n');
    drag(r, { x: 800, y: 800 }, { x: 800, y: 800 }, { shift: true });
    expect(r.c.tool).toBe('sticky');
    key(r, 'Escape');
    expect(r.c.tool).toBe('select');
    key(r, 'n');
    key(r, 'n');
    expect(r.c.toolLocked).toBe(true);
    drag(r, { x: 900, y: 800 }, { x: 900, y: 800 });
    drag(r, { x: 1100, y: 800 }, { x: 1100, y: 800 });
    expect(r.c.tool).toBe('sticky');
    expect(r.store.sortedItems().filter((item) => item.t === 'sticky').length).toBe(7);
    key(r, 'v');
    expect(r.c.tool).toBe('select');
    expect(r.c.toolLocked).toBe(false);
  });

  it('the comment tool opens a comment at the point, on an item when over one', () => {
    const r = setup();
    key(r, 'x');
    const out = drag(r, { x: 500, y: 200 }, { x: 500, y: 200 });
    expect(out.flatMap((o) => o.effects)).toContainEqual({
      type: 'open-comment',
      point: { x: 500, y: 200 },
    });
    key(r, 'x');
    const over = drag(r, { x: 50, y: 50 }, { x: 50, y: 50 });
    expect(over.flatMap((o) => o.effects)).toContainEqual({
      type: 'open-comment',
      point: { x: 50, y: 50 },
      itemId: id('A'),
    });
  });
});

describe('connector tool', () => {
  it('press on an item, drag onto another, release: one connector attached to both', () => {
    const r = setup();
    key(r, 'c');
    pointer(r, 'down', { x: 50, y: 50 });
    const during = countTransactions(r.doc, () => {
      const out = pointer(r, 'move', { x: 350, y: 50 });
      expect(out.preview?.connectorPreview?.targetId).toBe(id('B'));
      expect(out.preview?.connectorPreview?.points.length).toBeGreaterThan(1);
    });
    expect(during).toBe(0);
    const count = countTransactions(r.doc, () => {
      pointer(r, 'up', { x: 350, y: 50 });
    });
    expect(count).toBe(1);
    const connector = must(r.store.item(must(r.store.selection[0])));
    expect(connector.t).toBe('connector');
    expect(connector.c?.['a']).toMatchObject({ i: id('A'), s: 'auto' });
    expect(connector.c?.['b']).toMatchObject({ i: id('B'), s: 'auto' });
    expect(r.c.tool).toBe('select');
  });

  it('starting on a connection dot and ending on one uses those sides', () => {
    const r = setup();
    key(r, 'c');
    drag(r, { x: 100, y: 50 }, { x: 300, y: 52 });
    const connector = must(r.store.item(must(r.store.selection[0])));
    expect(connector.c?.['a']).toMatchObject({ i: id('A'), s: 'r' });
    expect(connector.c?.['b']).toMatchObject({ i: id('B'), s: 'l' });
  });

  it('released over empty canvas it ends free', () => {
    const r = setup();
    key(r, 'c');
    drag(r, { x: 50, y: 50 }, { x: 500, y: 200 });
    const connector = must(r.store.item(must(r.store.selection[0])));
    expect(connector.c?.['b']).toEqual({ x: 500, y: 200 });
  });

  it('a click without a drag, or a press on empty canvas, does nothing', () => {
    const r = setup();
    key(r, 'c');
    const count = countTransactions(r.doc, () => {
      drag(r, { x: 50, y: 50 }, { x: 50, y: 50 });
      drag(r, { x: 500, y: 200 }, { x: 650, y: 50 });
    });
    expect(count).toBe(0);
    expect(r.c.tool).toBe('connector');
  });

  it('keeps existing connectors untouched', () => {
    const r = setup();
    const existing = must(createConnector(r.store, { i: id('A') }, { i: id('B') }));
    key(r, 'c');
    drag(r, { x: 650, y: 50 }, { x: 800, y: 300 });
    expect(r.store.item(existing)).toBeDefined();
  });
});
