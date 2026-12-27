import { describe, expect, it } from 'vitest';
import { countTransactions } from '../store/fixtures.ts';
import { drag, geometry, id, key, must, rig, toolsBoard } from './fixtures.ts';
import type { Rig } from './fixtures.ts';

const CMD = { meta: true };

function setup(): Rig {
  const r = rig();
  toolsBoard(r.doc);
  return r;
}

describe('controller keyboard commands', () => {
  it('tool keys switch tools and report it; Escape leaves the tool, then clears selection', () => {
    const r = setup();
    const out = key(r, 'n');
    expect(out.effects).toEqual([{ type: 'tool-changed', tool: 'sticky' }]);
    expect(key(r, 'Escape').effects).toEqual([{ type: 'tool-changed', tool: 'select' }]);
    r.store.select([id('A')]);
    key(r, 'Escape');
    expect(r.store.selection).toEqual([]);
  });

  it('undo and redo with Cmd+Z and Shift+Cmd+Z', () => {
    const r = setup();
    drag(r, { x: 50, y: 50 }, { x: 80, y: 70 });
    key(r, 'z', CMD);
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
    key(r, 'z', { meta: true, shift: true });
    expect(geometry(r, id('A'))).toEqual([30, 20, 100, 100, 0, null]);
  });

  it('arrow nudges commit per key press: 1 px, 10 px with shift, one undo each', () => {
    const r = setup();
    r.store.select([id('A')]);
    const count = countTransactions(r.doc, () => {
      key(r, 'ArrowRight');
      key(r, 'ArrowDown', { shift: true });
    });
    expect(count).toBe(2);
    expect(geometry(r, id('A'))).toEqual([1, 10, 100, 100, 0, null]);
    key(r, 'z', CMD);
    expect(geometry(r, id('A'))).toEqual([1, 0, 100, 100, 0, null]);
    key(r, 'z', CMD);
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
  });

  it('duplicate, select all, delete and lock', () => {
    const r = setup();
    r.store.select([id('A')]);
    key(r, 'd', CMD);
    expect(r.store.sortedItems().length).toBe(6);
    expect(r.store.selection.length).toBe(1);
    key(r, 'a', CMD);
    expect(r.store.selection.length).toBe(6);
    r.store.select([id('A')]);
    key(r, 'l', CMD);
    expect(r.store.item(id('A'))?.lock).toBe(true);
    key(r, 'Delete');
    expect(r.store.item(id('A'))).toBeDefined();
    key(r, 'l', CMD);
    expect(r.store.item(id('A'))?.lock).toBe(false);
    key(r, 'Backspace');
    expect(r.store.item(id('A'))).toBeUndefined();
    key(r, 'z', CMD);
    expect(r.store.item(id('A'))).toBeDefined();
  });

  it('forward and front change the stacking order', () => {
    const r = setup();
    r.store.select([id('A')]);
    key(r, ']', CMD);
    const order = r.store.sortedItems().map((item) => item.id);
    expect(order.indexOf(id('A'))).toBeGreaterThan(order.indexOf(id('B')));
    key(r, ']', { meta: true, shift: true });
    expect(r.store.sortedItems().at(-1)?.id).toBe(id('A'));
    key(r, '[', { meta: true, shift: true });
    expect(r.store.sortedItems().filter((item) => item.t !== 'frame')[0]?.id).toBe(id('A'));
  });

  it('copy and cut return the text through an effect, paste is an input method', () => {
    const r = setup();
    r.store.select([id('A')]);
    const copied = key(r, 'c', CMD).effects[0];
    expect(copied?.type).toBe('clipboard-write');
    const text = copied?.type === 'clipboard-write' ? copied.text : '';
    expect(text).toContain('alpha');
    expect(key(r, 'v', CMD).effects).toEqual([{ type: 'paste-request' }]);
    const count = countTransactions(r.doc, () => {
      expect(r.c.paste(text, { x: 800, y: 600 }).committed).toBe(true);
    });
    expect(count).toBe(1);
    const pasted = must(r.store.item(must(r.store.selection[0])));
    expect(pasted.text).toBe('alpha');
    expect(pasted.g[0] + pasted.g[2] / 2).toBe(800);
    expect(pasted.g[1] + pasted.g[3] / 2).toBe(600);
    const cut = key(r, 'x', CMD);
    expect(cut.effects[0]?.type).toBe('clipboard-write');
    expect(r.store.item(pasted.id)).toBeUndefined();
    expect(r.c.paste('not json', { x: 0, y: 0 }).committed).toBe(false);
  });

  it('M, Cmd+F and Cmd+/ are effects for the host', () => {
    const r = setup();
    expect(key(r, 'm').effects).toEqual([{ type: 'toggle-minimap' }]);
    expect(key(r, 'f', CMD).effects).toEqual([{ type: 'find' }]);
    expect(key(r, '/', CMD).effects).toEqual([{ type: 'shortcuts' }]);
  });

  it('keys other than Escape and Space do nothing while the pointer is down', () => {
    const r = setup();
    r.c.pointer({
      type: 'down',
      world: { x: 50, y: 50 },
      screen: { x: 50, y: 50 },
      shift: false,
      alt: false,
      meta: false,
      button: 0,
      time: 1,
    });
    r.store.select([id('A')]);
    const count = countTransactions(r.doc, () => {
      key(r, 'Delete');
      key(r, 'ArrowRight');
    });
    expect(count).toBe(0);
  });
});
