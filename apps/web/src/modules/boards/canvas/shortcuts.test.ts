import { keyToAction } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { chordSignature } from '../shortcuts/chord';
import { boardBindings, BOARD_KEYS, rebindProblem, resolveBoardKeys } from './shortcuts';
import { fakeUi, makeBoardStore } from './test-support';

describe('board shortcuts (BD3 T3)', () => {
  it('has a unique id and chord for each entry', () => {
    expect(new Set(BOARD_KEYS.map((k) => k.id)).size).toBe(BOARD_KEYS.length);
    expect(new Set(BOARD_KEYS.map((k) => k.keys)).size).toBe(BOARD_KEYS.length);
  });

  it('maps every entry onto an action of the engine keymap, but the placing tools', () => {
    for (const entry of BOARD_KEYS) {
      if (entry.placeTool !== undefined) continue;
      const action = keyToAction({
        type: 'down',
        key: entry.key,
        shift: entry.shift === true,
        alt: false,
        meta: entry.meta === true,
      });
      expect(action, entry.id).not.toBeNull();
    }
  });

  it('binds every tool, with C, F and X for the connector, frame and comment tools', () => {
    const tools = BOARD_KEYS.flatMap((entry) => {
      const action = keyToAction({
        type: 'down',
        key: entry.key,
        shift: entry.shift === true,
        alt: false,
        meta: entry.meta === true,
      });
      return action?.type === 'tool' ? [action.tool] : [];
    });
    expect(tools.sort()).toEqual([
      'card',
      'comment',
      'connector',
      'frame',
      'hand',
      'pen',
      'select',
      'shape',
      'sticky',
      'text',
    ]);
    const chords = new Map(BOARD_KEYS.map((entry) => [entry.id, entry.keys]));
    expect(chords.get('pen')).toBe('p');
    expect(chords.get('connector')).toBe('c');
    expect(chords.get('frame')).toBe('f');
    expect(chords.get('comment')).toBe('x');
    expect(chords.get('find')).toBe('mod+f');
  });

  it('runs the board UI and stands down while a text is edited', () => {
    const ui = fakeUi(makeBoardStore([{ n: 1, x: 0, y: 0 }]));
    const bindings = boardBindings(ui);
    const find = (id: string) => {
      const found = bindings.find((b) => b.id === `boards.${id}`);
      if (!found) throw new Error(id);
      return found;
    };
    const event = {} as Parameters<ReturnType<typeof find>['run']>[0];
    find('sticky').run(event);
    expect(ui.state.get().tool).toBe('sticky');
    expect(find('sticky').when?.()).toBe(true);
    ui.startEditing('bd0000000001');
    expect(find('sticky').when?.()).toBe(false);
    ui.stopEditing();
    find('select-all').run(event);
    expect(ui.session.store.selection).toEqual(['bd0000000001']);
    find('zoom-in').run(event);
    expect(ui.session.store.viewport.zoom).toBe(1.25);
  });

  it('puts them in the help sheet group Boards, in the board scope', () => {
    const bindings = boardBindings(fakeUi());
    expect(new Set(bindings.map((b) => b.group))).toEqual(new Set(['Boards']));
    expect(new Set(bindings.map((b) => b.scope))).toEqual(new Set(['list:board']));
  });

  it('ignores C, F, X and the editing keys for a viewer, and keeps Cmd+F', () => {
    const ui = fakeUi(makeBoardStore([{ n: 1, x: 0, y: 0 }]), {}, true);
    const bindings = boardBindings(ui);
    const event = {} as Parameters<(typeof bindings)[number]['run']>[0];
    const run = (id: string): void => {
      const found = bindings.find((b) => b.id === `boards.${id}`);
      if (!found) throw new Error(id);
      found.run(event);
    };
    for (const id of ['connector', 'frame', 'comment', 'sticky']) run(id);
    expect(ui.state.get().tool).toBe('hand');
    run('delete');
    expect(ui.session.store.sortedItems()).toHaveLength(1);
    expect(ui.find.get()).toBe(false);
    run('find');
    expect(ui.find.get()).toBe(true);
  });
});

const chordsOf = (keys: readonly { id: string; keys: string }[]) =>
  Object.fromEntries(keys.map((k) => [k.id, k.keys]));
const DEFAULTS = chordsOf(BOARD_KEYS);

describe('resolveBoardKeys (BD7c1 B2)', () => {
  const mac = { platform: 'mac' } as const;
  const other = { platform: 'other' } as const;

  it('gives the defaults for no overrides and for anything that is not a map', () => {
    expect(resolveBoardKeys({}, mac)).toEqual(BOARD_KEYS);
    for (const odd of [undefined, null, 3, 'x', [], [['select', 'y']]]) {
      expect(resolveBoardKeys(odd, mac)).toBe(BOARD_KEYS);
    }
  });

  it('merges valid overrides over the defaults and leaves the rest alone', () => {
    const keys = resolveBoardKeys({ select: 'y', undo: 'mod+u' }, mac);
    expect(chordsOf(keys)).toEqual({ ...DEFAULTS, select: 'y', undo: 'mod+u' });
    const select = keys.find((k) => k.id === 'select');
    // Only the chord moves: the engine key stays what the keymap reads.
    expect(select).toMatchObject({ keys: 'y', key: 'v' });
  });

  it('ignores ids that name no binding, and prototype names', () => {
    const keys = resolveBoardKeys({ nope: 'y', constructor: 'y', toString: 'y' }, mac);
    expect(chordsOf(keys)).toEqual(DEFAULTS);
  });

  it('drops an override that is not a chord, and one that is not a string', () => {
    const keys = resolveBoardKeys({ select: 'mod+', hand: 'Ctrl+H', text: 7, shape: ['s'] }, mac);
    expect(chordsOf(keys)).toEqual(DEFAULTS);
  });

  it('drops reserved chords, but keeps the default Lock on mod+l', () => {
    const keys = resolveBoardKeys(
      { select: 'mod+t', hand: 'f5', text: 'alt+f4', undo: 'mod+w' },
      mac,
    );
    expect(chordsOf(keys)).toEqual(DEFAULTS);
    expect(DEFAULTS['lock']).toBe('mod+l');
    expect(chordsOf(resolveBoardKeys({ select: 'y' }, mac))['lock']).toBe('mod+l');
  });

  it('reads ctrl and mod as one key off a Mac, and as two on a Mac', () => {
    expect(chordsOf(resolveBoardKeys({ select: 'ctrl+z' }, other))['select']).toBe('v');
    expect(chordsOf(resolveBoardKeys({ select: 'ctrl+z' }, mac))['select']).toBe('ctrl+z');
    expect(chordsOf(resolveBoardKeys({ select: 'ctrl+t' }, other))['select']).toBe('v');
    expect(chordsOf(resolveBoardKeys({ select: 'ctrl+t' }, mac))['select']).toBe('ctrl+t');
  });

  it('drops an override that takes another default', () => {
    const keys = resolveBoardKeys({ select: 'h' }, mac);
    expect(chordsOf(keys)['select']).toBe('v');
    expect(chordsOf(keys)['hand']).toBe('h');
  });

  it('lets two bindings swap their chords', () => {
    const keys = resolveBoardKeys({ select: 'h', hand: 'v' }, mac);
    expect(chordsOf(keys)).toMatchObject({ select: 'h', hand: 'v' });
  });

  it('drops every override of a clash between overrides, whatever the order', () => {
    const a = chordsOf(resolveBoardKeys({ select: 'y', hand: 'y' }, mac));
    const b = chordsOf(resolveBoardKeys({ hand: 'y', select: 'y' }, mac));
    expect(a).toEqual(DEFAULTS);
    expect(b).toEqual(DEFAULTS);
  });

  it('drops a clash that only shows after ctrl and mod are folded', () => {
    const keys = resolveBoardKeys({ select: 'mod+y', hand: 'ctrl+y' }, other);
    expect(chordsOf(keys)).toEqual(DEFAULTS);
    const onMac = chordsOf(resolveBoardKeys({ select: 'mod+y', hand: 'ctrl+y' }, mac));
    expect(onMac).toMatchObject({ select: 'mod+y', hand: 'ctrl+y' });
  });

  it('drops overrides that take a chord of the shell', () => {
    const keys = resolveBoardKeys({ select: 'mod+k', hand: '?', text: 'g' }, mac);
    expect(chordsOf(keys)).toEqual(DEFAULTS);
    const custom = resolveBoardKeys({ select: 'q' }, { ...mac, shell: ['q'] });
    expect(chordsOf(custom)['select']).toBe('v');
  });

  it('never leaves two bindings on one chord, so the registry can register them all', () => {
    const hostile = {
      select: 'h',
      hand: 'h',
      sticky: 'mod+z',
      undo: 'ctrl+z',
      redo: 'shift+mod+z',
      text: 'shift+mod+z',
      shape: 'mod+}',
      front: 'mod+shift+}',
    };
    for (const platform of ['mac', 'other'] as const) {
      const keys = resolveBoardKeys(hostile, { platform });
      const signatures = keys.map((k) => chordSignature(k.keys, platform));
      expect(new Set(signatures).size).toBe(keys.length);
    }
  });

  it('keeps an override that equals the default as the default', () => {
    expect(resolveBoardKeys({ select: 'v' }, mac)).toEqual(BOARD_KEYS);
  });

  it('resets: an empty map is the defaults again', () => {
    expect(chordsOf(resolveBoardKeys({ select: 'y' }, mac))['select']).toBe('y');
    expect(chordsOf(resolveBoardKeys({}, mac))).toEqual(DEFAULTS);
  });
});

describe('rebindProblem (BD7c1 B2)', () => {
  const mac = { platform: 'mac' } as const;

  it('allows a free chord, and the binding keeping its own', () => {
    expect(rebindProblem('select', 'y', BOARD_KEYS, mac)).toBeNull();
    expect(rebindProblem('select', 'v', BOARD_KEYS, mac)).toBeNull();
  });

  it('names the binding that already uses the chord', () => {
    expect(rebindProblem('select', 'h', BOARD_KEYS, mac)).toBe(
      'H is already used by Hand tool. Pick another shortcut.',
    );
  });

  it('refuses reserved chords and the shell chords', () => {
    expect(rebindProblem('select', 'mod+t', BOARD_KEYS, mac)).toMatch(/reserved by the browser/);
    expect(rebindProblem('select', 'mod+k', BOARD_KEYS, mac)).toMatch(/used by the app itself/);
    expect(rebindProblem('select', 'g', BOARD_KEYS, mac)).toMatch(/used by the app itself/);
  });

  it('refuses text that is not a chord', () => {
    expect(rebindProblem('select', 'Mod+', BOARD_KEYS, mac)).toMatch(/not a shortcut/);
  });

  it('checks against the resolved keys in force, not the defaults', () => {
    const keys = resolveBoardKeys({ select: 'y' }, mac);
    expect(rebindProblem('hand', 'y', keys, mac)).toMatch(/already used by Select tool/);
    expect(rebindProblem('hand', 'v', keys, mac)).toBeNull();
  });
});
