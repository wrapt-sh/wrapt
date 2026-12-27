import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  SEQUENCE_WINDOW_MS,
  createShortcutRegistry,
  scopeRank,
  type DispatchEvent,
  type ShortcutRegistry,
} from './registry';

let time = 0;
let singleKeys = true;
let registry: ShortcutRegistry;

beforeEach(() => {
  time = 1000;
  singleKeys = true;
  registry = createShortcutRegistry({
    platform: 'other',
    now: () => time,
    singleKeyEnabled: () => singleKeys,
  });
  document.body.innerHTML = '';
});

interface PressInit {
  ctrl?: boolean;
  alt?: boolean;
  shift?: boolean;
  meta?: boolean;
  target?: EventTarget;
  composing?: boolean;
  repeat?: boolean;
  prevented?: boolean;
}

const NAMES: Record<string, string> = { esc: 'Escape', enter: 'Enter', up: 'ArrowUp' };

function press(key: string, init: PressInit = {}): DispatchEvent & { prevented: () => boolean } {
  const name = NAMES[key] ?? key;
  let prevented = init.prevented ?? false;
  const event = {
    key: name,
    code: /^[a-z]$/.test(key) ? `Key${key.toUpperCase()}` : '',
    ctrlKey: init.ctrl ?? false,
    altKey: init.alt ?? false,
    shiftKey: init.shift ?? false,
    metaKey: init.meta ?? false,
    isComposing: init.composing ?? false,
    repeat: init.repeat ?? false,
    target: init.target ?? document.body,
    get defaultPrevented() {
      return prevented;
    },
    preventDefault() {
      prevented = true;
    },
    prevented: () => prevented,
  };
  registry.dispatch(event);
  return event;
}

const bind = (keys: string, scope: string, run = vi.fn(), id = `${scope}:${keys}`) => {
  registry.register({ id, keys, scope: scope as never, group: 'Test', label: id, run });
  return run;
};

describe('register', () => {
  it('runs a binding and stops after it is unregistered', () => {
    const run = vi.fn();
    const off = registry.register({
      id: 'a',
      keys: 'shift+e',
      scope: 'global',
      group: 'G',
      label: 'A',
      run,
    });
    press('e', { shift: true });
    expect(run).toHaveBeenCalledTimes(1);
    off();
    press('e', { shift: true });
    expect(run).toHaveBeenCalledTimes(1);
    expect(registry.bindings()).toEqual([]);
  });

  it('lists registered bindings with their label, group and parsed chords', () => {
    bind('g i', 'global');
    const [info] = registry.bindings();
    expect(info).toMatchObject({ keys: 'g i', scope: 'global', group: 'Test', singleKey: true });
    expect(info?.chords).toHaveLength(2);
  });

  it('throws on a duplicate key in one scope, also spelled differently (mod+k and ctrl+k)', () => {
    bind('mod+k', 'global');
    expect(() => bind('mod+k', 'global', vi.fn(), 'other-id')).toThrow(/already bound/);
    expect(() => bind('ctrl+k', 'global', vi.fn(), 'third')).toThrow(/already bound/);
    bind('mod+k', 'overlay:x'); // another scope is fine
  });

  it('throws on a duplicate id', () => {
    bind('a', 'global', vi.fn(), 'same');
    expect(() => bind('b', 'global', vi.fn(), 'same')).toThrow(/id/);
  });

  it('throws when a single chord is also a sequence start in the same scope', () => {
    bind('g', 'global');
    expect(() => bind('g i', 'global')).toThrow(/sequence/);
    bind('h i', 'global');
    expect(() => bind('h', 'global')).toThrow(/sequence/);
    bind('g i', 'list:x'); // another scope is fine
  });

  it('throws on a malformed binding or scope', () => {
    expect(() => bind('mod+', 'global')).toThrow(/key binding/i);
    expect(() => bind('a', 'nowhere')).toThrow(/scope/);
  });
});

describe('scopes', () => {
  it('ranks global < route < list|player|editor < overlay', () => {
    expect(scopeRank('global')).toBeLessThan(scopeRank('route:tasks'));
    expect(scopeRank('route:tasks')).toBeLessThan(scopeRank('list:tasks'));
    expect(scopeRank('list:tasks')).toBe(scopeRank('player'));
    expect(scopeRank('player')).toBe(scopeRank('editor'));
    expect(scopeRank('editor')).toBeLessThan(scopeRank('overlay:help'));
  });

  it('runs only bindings whose scope is active; global is always active', () => {
    const g = bind('a', 'global');
    const r = bind('b', 'route:tasks');
    press('a');
    press('b');
    expect([g.mock.calls.length, r.mock.calls.length]).toEqual([1, 0]);
    const pop = registry.pushScope('route:tasks');
    press('b');
    expect(r).toHaveBeenCalledTimes(1);
    pop();
    press('b');
    expect(r).toHaveBeenCalledTimes(1);
  });

  it('the highest-ranked active scope wins, the latest mounted first within a rank', () => {
    const global = bind('x', 'global');
    const route = bind('x', 'route:r');
    const listA = bind('x', 'list:a');
    const listB = bind('x', 'list:b');
    const overlay = bind('x', 'overlay:o');
    registry.pushScope('route:r');
    registry.pushScope('list:a');
    const popB = registry.pushScope('list:b');
    press('x');
    expect([global, route, listA, listB, overlay].map((f) => f.mock.calls.length)).toEqual([
      0, 0, 0, 1, 0,
    ]);
    popB();
    press('x');
    expect(listA).toHaveBeenCalledTimes(1);
  });

  it('a popped scope that was pushed twice stays active until both pop', () => {
    const r = bind('b', 'route:t');
    const one = registry.pushScope('route:t');
    const two = registry.pushScope('route:t');
    one();
    press('b');
    expect(r).toHaveBeenCalledTimes(1);
    two();
    press('b');
    expect(r).toHaveBeenCalledTimes(1);
  });

  it('skips a binding whose `when` is false and falls through to a lower scope', () => {
    let ok = false;
    const high = vi.fn();
    registry.register({
      id: 'hi',
      keys: 'x',
      scope: 'route:r',
      group: 'T',
      label: 'hi',
      when: () => ok,
      run: high,
    });
    const low = bind('x', 'global');
    registry.pushScope('route:r');
    press('x');
    expect([high.mock.calls.length, low.mock.calls.length]).toEqual([0, 1]);
    ok = true;
    press('x');
    expect(high).toHaveBeenCalledTimes(1);
  });

  it('an overlay blocks lower scopes except mod+k and esc', () => {
    const lowX = bind('x', 'global');
    const lowSeq = bind('g i', 'global');
    const lowK = bind('mod+k', 'global');
    const lowEsc = bind('esc', 'route:r');
    const lowCtrlS = bind('mod+s', 'route:r');
    const overlayX = bind('x', 'overlay:o');
    registry.pushScope('route:r');
    registry.pushScope('overlay:o');
    press('x');
    press('g');
    press('i');
    press('s', { ctrl: true });
    expect([lowX, lowSeq, lowCtrlS].map((f) => f.mock.calls.length)).toEqual([0, 0, 0]);
    expect(overlayX).toHaveBeenCalledTimes(1);
    press('k', { ctrl: true });
    press('esc');
    expect(lowK).toHaveBeenCalledTimes(1);
    expect(lowEsc).toHaveBeenCalledTimes(1);
  });

  it('with two overlays only the topmost is fully eligible', () => {
    const first = bind('x', 'overlay:one');
    const second = bind('y', 'overlay:two');
    registry.pushScope('overlay:one');
    registry.pushScope('overlay:two');
    press('x');
    press('y');
    expect([first.mock.calls.length, second.mock.calls.length]).toEqual([0, 1]);
  });

  it('esc in an overlay runs only the overlay binding, not a lower esc binding', () => {
    const lower = bind('esc', 'route:r');
    const upper = bind('esc', 'overlay:o');
    registry.pushScope('route:r');
    registry.pushScope('overlay:o');
    press('esc');
    expect([lower.mock.calls.length, upper.mock.calls.length]).toEqual([0, 1]);
  });
});

describe('sequences', () => {
  it('fires `g i` within the window', () => {
    const run = bind('g i', 'global');
    press('g');
    expect(registry.pending()?.chords.map((c) => c.key)).toEqual(['g']);
    time += SEQUENCE_WINDOW_MS;
    press('i');
    expect(run).toHaveBeenCalledTimes(1);
    expect(registry.pending()).toBeNull();
  });

  it('does not fire after the window, and the late key is not a sequence start', () => {
    const run = bind('g i', 'global');
    press('g');
    time += SEQUENCE_WINDOW_MS + 1;
    press('i');
    expect(run).not.toHaveBeenCalled();
    expect(registry.pending()).toBeNull();
  });

  it('a late first chord starts a fresh sequence', () => {
    const run = bind('g i', 'global');
    press('g');
    time += SEQUENCE_WINDOW_MS + 1;
    press('g');
    press('i');
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('a wrong second key resets and the old first chord is forgotten', () => {
    const run = bind('g i', 'global');
    press('g');
    press('x');
    expect(registry.pending()).toBeNull();
    press('i');
    expect(run).not.toHaveBeenCalled();
  });

  it('g then mod+k within the window runs mod+k once and clears the sequence', () => {
    bind('g i', 'global');
    const palette = bind('mod+k', 'global');
    const g = press('g');
    expect(g.prevented()).toBe(true);
    const k = press('k', { ctrl: true });
    expect(palette).toHaveBeenCalledTimes(1);
    expect(k.prevented()).toBe(true);
    expect(registry.pending()).toBeNull();
  });

  it('g then ? runs the help binding', () => {
    bind('g i', 'global');
    const help = bind('?', 'global');
    press('g');
    press('?', { shift: true });
    expect(help).toHaveBeenCalledTimes(1);
    expect(registry.pending()).toBeNull();
  });

  it('g then g leaves a new pending g, which a following key can complete', () => {
    const run = bind('g i', 'global');
    press('g');
    press('g');
    expect(registry.pending()?.chords.map((c) => c.key)).toEqual(['g']);
    press('i');
    expect(run).toHaveBeenCalledTimes(1);
    expect(registry.pending()).toBeNull();
  });

  it('a continuing chord still completes the sequence and does not run a first-chord binding', () => {
    const seq = bind('g i', 'global');
    const single = bind('i', 'list:x');
    registry.pushScope('list:x');
    press('g');
    press('i');
    expect(seq).toHaveBeenCalledTimes(1);
    expect(single).not.toHaveBeenCalled();
  });

  it('a non-continuing chord bound to nothing returns false and clears the pending sequence', () => {
    bind('g i', 'global');
    press('g');
    const event = { ...press('x'), defaultPrevented: false };
    expect(event.prevented()).toBe(false);
    expect(registry.pending()).toBeNull();
    press('g');
    expect(registry.dispatch({ ...event, repeat: false })).toBe(false);
  });

  it('clearPending drops the wait (the timer in the React layer calls it)', () => {
    bind('g i', 'global');
    press('g');
    registry.clearPending();
    expect(registry.pending()).toBeNull();
  });

  it('a bare modifier key press does not break a sequence', () => {
    const run = bind('g i', 'global');
    press('g');
    press('Shift', { shift: true });
    press('i');
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('supports sequences longer than two chords', () => {
    const run = bind('g x y', 'global');
    press('g');
    press('x');
    expect(run).not.toHaveBeenCalled();
    press('y');
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('auto-repeat does not advance or start a sequence', () => {
    const run = bind('g i', 'global');
    press('g', { repeat: true });
    expect(registry.pending()).toBeNull();
    press('g');
    press('i', { repeat: true });
    expect(run).not.toHaveBeenCalled();
  });

  it('`g` in an active list scope beats `g i` in global; `g i` works once the list is gone', () => {
    const list = bind('g', 'list:x');
    const seq = bind('g i', 'global');
    const pop = registry.pushScope('list:x');
    press('g');
    press('i');
    expect(list).toHaveBeenCalledTimes(1);
    expect(seq).not.toHaveBeenCalled();
    pop();
    press('g');
    press('i');
    expect(seq).toHaveBeenCalledTimes(1);
    expect(list).toHaveBeenCalledTimes(1);
  });

  it('a sequence start in a higher scope beats a single `g` in a lower scope', () => {
    const single = bind('g', 'global');
    const seq = bind('g i', 'list:x');
    registry.pushScope('list:x');
    press('g');
    expect(single).not.toHaveBeenCalled();
    press('i');
    expect(seq).toHaveBeenCalledTimes(1);
  });

  it('sequences of different scopes share a first chord', () => {
    const globalSeq = bind('g i', 'global');
    const listSeq = bind('g x', 'list:x');
    registry.pushScope('list:x');
    press('g');
    press('i');
    expect(globalSeq).toHaveBeenCalledTimes(1);
    press('g');
    press('x');
    expect(listSeq).toHaveBeenCalledTimes(1);
  });
});

describe('editable targets', () => {
  const targets: [string, () => Element][] = [
    ['input', () => document.createElement('input')],
    ['textarea', () => document.createElement('textarea')],
    ['select', () => document.createElement('select')],
    [
      'contenteditable="true"',
      () => {
        const el = document.createElement('div');
        el.setAttribute('contenteditable', 'true');
        return el;
      },
    ],
    [
      'contenteditable=""',
      () => {
        const el = document.createElement('div');
        el.setAttribute('contenteditable', '');
        return el;
      },
    ],
    [
      'a child of .xterm',
      () => {
        const host = document.createElement('div');
        host.className = 'xterm';
        const child = document.createElement('textarea');
        host.append(child);
        document.body.append(host);
        return child;
      },
    ],
    [
      'a child of a contenteditable host',
      () => {
        const host = document.createElement('div');
        host.setAttribute('contenteditable', 'true');
        const child = document.createElement('span');
        host.append(child);
        document.body.append(host);
        return child;
      },
    ],
  ];

  it.each(targets)('ignores single keys and shift+letter in %s', (_name, make) => {
    const el = make();
    if (!el.parentElement) document.body.append(el);
    const single = bind('x', 'global');
    const shifted = bind('shift+e', 'global');
    const seq = bind('g i', 'global');
    press('x', { target: el });
    press('e', { shift: true, target: el });
    press('g', { target: el });
    press('i', { target: el });
    expect([single, shifted, seq].map((f) => f.mock.calls.length)).toEqual([0, 0, 0]);
    expect(registry.pending()).toBeNull();
  });

  it.each(targets)('still runs mod+k, alt+x and esc in %s', (_name, make) => {
    const el = make();
    if (!el.parentElement) document.body.append(el);
    const k = bind('mod+k', 'global');
    const alt = bind('alt+x', 'global');
    const esc = bind('esc', 'global');
    press('k', { ctrl: true, target: el });
    press('x', { alt: true, target: el });
    press('esc', { target: el });
    expect([k, alt, esc].map((f) => f.mock.calls.length)).toEqual([1, 1, 1]);
  });

  it('contenteditable="false" is not editable', () => {
    const el = document.createElement('div');
    el.setAttribute('contenteditable', 'false');
    document.body.append(el);
    const run = bind('x', 'global');
    press('x', { target: el });
    expect(run).toHaveBeenCalledTimes(1);
  });

  it('a button or a link is not editable', () => {
    const run = bind('x', 'global');
    press('x', { target: document.createElement('button') });
    expect(run).toHaveBeenCalledTimes(1);
  });
});

describe('the single-key off-switch', () => {
  it('ignores single keys, shift+letter, ? and sequences, but not mod, esc, arrows or enter', () => {
    const single = bind('x', 'global');
    const shifted = bind('shift+e', 'global');
    const question = bind('?', 'global');
    const seq = bind('g i', 'global');
    const mod = bind('mod+k', 'global');
    const alt = bind('alt+j', 'global');
    const esc = bind('esc', 'global');
    const up = bind('up', 'global');
    const enter = bind('enter', 'global');
    singleKeys = false;
    press('x');
    press('e', { shift: true });
    press('?', { shift: true });
    press('g');
    press('i');
    expect([single, shifted, question, seq].map((f) => f.mock.calls.length)).toEqual([0, 0, 0, 0]);
    press('k', { ctrl: true });
    press('j', { alt: true });
    press('esc');
    press('up');
    press('enter');
    expect([mod, alt, esc, up, enter].map((f) => f.mock.calls.length)).toEqual([1, 1, 1, 1, 1]);
  });

  it('is read at every key press', () => {
    const single = bind('x', 'global');
    singleKeys = false;
    press('x');
    singleKeys = true;
    press('x');
    expect(single).toHaveBeenCalledTimes(1);
  });

  it('a lower-scope esc is not blocked by an off single-key binding above it', () => {
    const esc = bind('esc', 'global');
    bind('x', 'list:l');
    registry.pushScope('list:l');
    singleKeys = false;
    press('esc');
    expect(esc).toHaveBeenCalledTimes(1);
  });
});

describe('dispatch rules', () => {
  it('skips events that are already defaultPrevented', () => {
    const run = bind('x', 'global');
    press('x', { prevented: true });
    expect(run).not.toHaveBeenCalled();
  });

  it('ignores IME composition', () => {
    const run = bind('x', 'global');
    press('x', { composing: true });
    expect(run).not.toHaveBeenCalled();
  });

  it('a matched binding calls preventDefault; an unmatched key does not', () => {
    bind('x', 'global');
    expect(press('x').prevented()).toBe(true);
    expect(press('y').prevented()).toBe(false);
  });

  it('a sequence start calls preventDefault', () => {
    bind('g i', 'global');
    expect(press('g').prevented()).toBe(true);
  });

  it('passes the event to run, and a throwing `when` counts as false', () => {
    const run = vi.fn();
    registry.register({
      id: 'w',
      keys: 'x',
      scope: 'global',
      group: 'T',
      label: 'w',
      when: () => {
        throw new Error('boom');
      },
      run,
    });
    press('x');
    expect(run).not.toHaveBeenCalled();
    const ok = vi.fn();
    registry.register({ id: 'ok', keys: 'y', scope: 'global', group: 'T', label: 'ok', run: ok });
    const event = press('y');
    expect(ok).toHaveBeenCalledWith(event);
  });

  it('notifies subscribers on register, scope and pending changes', () => {
    const listener = vi.fn();
    const off = registry.subscribe(listener);
    const unregister = registry.register({
      id: 'a',
      keys: 'g i',
      scope: 'global',
      group: 'T',
      label: 'a',
      run: vi.fn(),
    });
    const pop = registry.pushScope('route:r');
    press('g');
    pop();
    unregister();
    expect(listener.mock.calls.length).toBeGreaterThanOrEqual(5);
    off();
    const before = listener.mock.calls.length;
    registry.pushScope('route:q')();
    expect(listener.mock.calls.length).toBe(before);
  });
});

describe('mod+j: Ask from anywhere (plan home-launchpad E14, ADR-0026 amendment)', () => {
  /** A textarea inside the thread console's terminal (`.xterm`). */
  const terminal = (): HTMLElement => {
    const host = document.createElement('div');
    host.className = 'xterm';
    const input = document.createElement('textarea');
    host.append(input);
    document.body.append(host);
    return input;
  };

  it('passes every overlay as mod+k does: a peek, a dialog and the palette', () => {
    const ask = bind('mod+j', 'global');
    const lowX = bind('x', 'global');
    const lowCtrlL = bind('mod+l', 'global');
    registry.pushScope('overlay:peek');
    registry.pushScope('overlay:dialog');
    registry.pushScope('overlay:palette');
    const event = press('j', { ctrl: true });
    expect(ask).toHaveBeenCalledTimes(1);
    expect(event.prevented()).toBe(true);
    // The rule is for mod+j alone: another chord or a variant of it is still blocked.
    press('x');
    press('l', { ctrl: true });
    press('j', { ctrl: true, shift: true });
    press('j', { ctrl: true, alt: true });
    expect([lowX, lowCtrlL].map((f) => f.mock.calls.length)).toEqual([0, 0]);
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it('an overlay that binds mod+j itself wins over the global binding', () => {
    const global = bind('mod+j', 'global');
    const palette = bind('mod+j', 'overlay:palette');
    registry.pushScope('overlay:palette');
    press('j', { ctrl: true });
    expect([global.mock.calls.length, palette.mock.calls.length]).toEqual([0, 1]);
  });

  it('does not clash with a list’s j, nor with mod+k, in any scope', () => {
    const ask = bind('mod+j', 'global');
    const palette = bind('mod+k', 'global');
    const next = bind('j', 'list:l');
    const nextGlobal = bind('j', 'global');
    expect(() => bind('ctrl+j', 'global')).toThrow(/already bound/);
    registry.pushScope('list:l');
    press('j');
    expect([next, nextGlobal, ask].map((f) => f.mock.calls.length)).toEqual([1, 0, 0]);
    press('j', { ctrl: true });
    expect([next, ask].map((f) => f.mock.calls.length)).toEqual([1, 1]);
    press('k', { ctrl: true });
    expect([ask, palette].map((f) => f.mock.calls.length)).toEqual([1, 1]);
  });

  it('runs in a text field', () => {
    const ask = bind('mod+j', 'global');
    const field = document.createElement('input');
    document.body.append(field);
    press('j', { ctrl: true, target: field });
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it('with Ctrl as the modifier, leaves Ctrl+J inside the thread console to the terminal', () => {
    const ask = bind('mod+j', 'global');
    const k = bind('mod+k', 'global');
    const input = terminal();
    const event = press('j', { ctrl: true, target: input });
    expect(ask).not.toHaveBeenCalled();
    // Not taken: the terminal gets its line feed.
    expect(event.prevented()).toBe(false);
    // Only Ctrl+J: mod+k still opens the palette from the console, as before.
    press('k', { ctrl: true, target: input });
    expect(k).toHaveBeenCalledTimes(1);
    // Outside the console Ctrl+J is Ask.
    press('j', { ctrl: true });
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it('on macOS ⌘J works inside the thread console too (Ctrl+J stays the terminal’s)', () => {
    registry = createShortcutRegistry({
      platform: 'mac',
      now: () => time,
      singleKeyEnabled: () => singleKeys,
    });
    const ask = bind('mod+j', 'global');
    const input = terminal();
    press('j', { ctrl: true, target: input });
    expect(ask).not.toHaveBeenCalled();
    press('j', { meta: true, target: input });
    expect(ask).toHaveBeenCalledTimes(1);
  });
});
