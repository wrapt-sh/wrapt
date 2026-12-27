import { describe, expect, it } from 'vitest';
import { SHORTCUT_TABLE, keyToAction } from './keymap.ts';
import type { Action } from './keymap.ts';
import type { KeyInput } from './types.ts';

function k(key: string, mods: Partial<KeyInput> = {}): KeyInput {
  return { type: 'down', key, shift: false, alt: false, meta: false, ...mods };
}

interface Case {
  input: KeyInput;
  action: Action | null;
}

const meta = { meta: true };
const metaShift = { meta: true, shift: true };

// Every row of the PRD-11 section 6 table, keyed exactly like `SHORTCUT_TABLE`.
const EXPECTED: Record<string, Case[]> = {
  V: [{ input: k('v'), action: { type: 'tool', tool: 'select' } }],
  H: [{ input: k('h'), action: { type: 'tool', tool: 'hand' } }],
  N: [{ input: k('n'), action: { type: 'tool', tool: 'sticky' } }],
  T: [{ input: k('t'), action: { type: 'tool', tool: 'text' } }],
  S: [{ input: k('s'), action: { type: 'tool', tool: 'shape' } }],
  C: [{ input: k('c'), action: { type: 'tool', tool: 'connector' } }],
  F: [{ input: k('f'), action: { type: 'tool', tool: 'frame' } }],
  K: [{ input: k('k'), action: { type: 'tool', tool: 'card' } }],
  X: [{ input: k('x'), action: { type: 'tool', tool: 'comment' } }],
  P: [{ input: k('p'), action: { type: 'tool', tool: 'pen' } }],
  Space: [
    { input: k(' '), action: { type: 'pan-hold', down: true } },
    { input: k(' ', { type: 'up' }), action: { type: 'pan-hold', down: false } },
  ],
  'Cmd+scroll, +, -': [
    { input: k('+'), action: { type: 'zoom', mode: 'in' } },
    { input: k('='), action: { type: 'zoom', mode: 'in' } },
    { input: k('-'), action: { type: 'zoom', mode: 'out' } },
  ],
  '1': [{ input: k('1'), action: { type: 'zoom', mode: 'fit' } }],
  '2': [{ input: k('2'), action: { type: 'zoom', mode: 'selection' } }],
  '0': [{ input: k('0'), action: { type: 'zoom', mode: 'reset' } }],
  M: [{ input: k('m'), action: { type: 'toggle-minimap' } }],
  'Cmd+Z': [{ input: k('z', meta), action: { type: 'undo' } }],
  'Shift+Cmd+Z': [
    { input: k('z', metaShift), action: { type: 'redo' } },
    { input: k('Z', metaShift), action: { type: 'redo' } },
  ],
  'Cmd+D': [{ input: k('d', meta), action: { type: 'duplicate' } }],
  'Cmd+C': [{ input: k('c', meta), action: { type: 'copy' } }],
  'Cmd+X': [{ input: k('x', meta), action: { type: 'cut' } }],
  'Cmd+V': [{ input: k('v', meta), action: { type: 'paste' } }],
  'Cmd+A': [{ input: k('a', meta), action: { type: 'select-all' } }],
  'Cmd+]': [{ input: k(']', meta), action: { type: 'reorder', op: 'forward' } }],
  'Cmd+[': [{ input: k('[', meta), action: { type: 'reorder', op: 'backward' } }],
  'Shift+Cmd+]': [
    { input: k(']', metaShift), action: { type: 'reorder', op: 'front' } },
    { input: k('}', metaShift), action: { type: 'reorder', op: 'front' } },
  ],
  'Shift+Cmd+[': [
    { input: k('[', metaShift), action: { type: 'reorder', op: 'back' } },
    { input: k('{', metaShift), action: { type: 'reorder', op: 'back' } },
  ],
  'Delete, Backspace': [
    { input: k('Delete'), action: { type: 'delete' } },
    { input: k('Backspace'), action: { type: 'delete' } },
  ],
  'Cmd+L': [{ input: k('l', meta), action: { type: 'lock' } }],
  Enter: [{ input: k('Enter'), action: { type: 'edit' } }],
  Esc: [{ input: k('Escape'), action: { type: 'escape' } }],
  Arrows: [
    { input: k('ArrowLeft'), action: { type: 'nudge', dx: -1, dy: 0 } },
    { input: k('ArrowRight'), action: { type: 'nudge', dx: 1, dy: 0 } },
    { input: k('ArrowUp'), action: { type: 'nudge', dx: 0, dy: -1 } },
    { input: k('ArrowDown'), action: { type: 'nudge', dx: 0, dy: 1 } },
    { input: k('ArrowLeft', { shift: true }), action: { type: 'nudge', dx: -10, dy: 0 } },
    { input: k('ArrowDown', { shift: true }), action: { type: 'nudge', dx: 0, dy: 10 } },
  ],
  'Cmd+F': [{ input: k('f', meta), action: { type: 'find' } }],
  'Cmd+K': [{ input: k('k', meta), action: null }],
  'Cmd+/': [{ input: k('/', meta), action: { type: 'shortcuts' } }],
};

describe('keyToAction', () => {
  it('covers every row of the PRD-11 shortcut table, and only those', () => {
    const rows = SHORTCUT_TABLE.map((row) => row.keys).sort();
    expect(Object.keys(EXPECTED).sort()).toEqual(rows);
  });

  for (const row of SHORTCUT_TABLE) {
    it(`maps ${row.keys} (${row.description})`, () => {
      const cases = EXPECTED[row.keys] ?? [];
      expect(cases.length).toBeGreaterThan(0);
      for (const { input, action } of cases) expect(keyToAction(input)).toEqual(action);
    });
  }

  it('ignores letters with Alt and unknown keys, and key-up events other than Space', () => {
    expect(keyToAction(k('v', { alt: true }))).toBeNull();
    expect(keyToAction(k('q'))).toBeNull();
    expect(keyToAction(k('v', { type: 'up' }))).toBeNull();
    expect(keyToAction(k('z', { meta: true, alt: true }))).toBeNull();
  });

  it('does not treat Cmd+plus as a board zoom (the browser owns it)', () => {
    expect(keyToAction(k('+', meta))).toBeNull();
  });
});
