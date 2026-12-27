import { describe, expect, it } from 'vitest';
import {
  formatKeys,
  hasCommandModifier,
  isSingleKeyBinding,
  matchChord,
  parseKeys,
  type KeyEventLike,
} from './keys';

const ev = (init: Partial<KeyEventLike> & { key: string }): KeyEventLike => ({
  code: '',
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  metaKey: false,
  ...init,
});

/** Matches the first chord of a binding. */
const match = (binding: string, event: KeyEventLike, platform: 'mac' | 'other' = 'other') => {
  const chord = parseKeys(binding)[0];
  if (!chord) throw new Error('no chord');
  return matchChord(chord, event, platform);
};

describe('parseKeys', () => {
  it('parses a single key, a modifier chord and a sequence', () => {
    expect(parseKeys('g')).toHaveLength(1);
    expect(parseKeys('mod+k')).toEqual([
      { key: 'k', named: false, mod: true, ctrl: false, alt: false, shift: false, meta: false },
    ]);
    expect(parseKeys('g i').map((c) => c.key)).toEqual(['g', 'i']);
  });

  it('parses shift+letter, ?, named keys and function keys', () => {
    expect(parseKeys('shift+e')[0]).toMatchObject({ key: 'e', shift: true });
    expect(parseKeys('?')[0]).toMatchObject({ key: '?', named: false });
    for (const name of [
      'esc',
      'enter',
      'space',
      'tab',
      'backspace',
      'delete',
      'up',
      'down',
      'left',
      'right',
      'home',
      'end',
      'pageup',
      'pagedown',
      'f1',
      'f12',
    ]) {
      expect(parseKeys(name)[0]).toMatchObject({ key: name, named: true });
    }
  });

  it('parses every modifier, in any order', () => {
    expect(parseKeys('ctrl+alt+shift+meta+x')[0]).toMatchObject({
      ctrl: true,
      alt: true,
      shift: true,
      meta: true,
      mod: false,
    });
    expect(parseKeys('shift+mod+k')[0]).toMatchObject({ shift: true, mod: true, key: 'k' });
  });

  it('parses the plus key and digits', () => {
    expect(parseKeys('+')[0]).toMatchObject({ key: '+', named: false });
    expect(parseKeys('mod++')[0]).toMatchObject({ key: '+', mod: true });
    expect(parseKeys('mod+1')[0]).toMatchObject({ key: '1' });
  });

  it.each([
    '',
    ' ',
    'mod+',
    '+k',
    'mod+mod+k',
    'g  i',
    ' g',
    'g ',
    'foo',
    'mod+foo',
    'f13',
    'f0',
    'ab',
    'shift',
    'mod',
    'G',
    'mod+shift',
    'esc+k',
    'g,i',
  ])('rejects the malformed binding %j', (binding) => {
    expect(() => parseKeys(binding)).toThrow(/key binding/i);
  });
});

describe('matchChord', () => {
  it('matches a letter on event.key', () => {
    expect(match('g', ev({ key: 'g', code: 'KeyG' }))).toBe(true);
    expect(match('g', ev({ key: 'h', code: 'KeyH' }))).toBe(false);
  });

  it('matches a letter on event.code when event.key is not Latin (Cyrillic layout)', () => {
    expect(match('g', ev({ key: 'п', code: 'KeyG' }))).toBe(true);
    expect(match('i', ev({ key: 'ш', code: 'KeyI' }))).toBe(true);
    expect(match('g', ev({ key: 'п', code: 'KeyH' }))).toBe(false);
  });

  it('prefers event.key when it is a Latin letter (Dvorak, AZERTY)', () => {
    expect(match('g', ev({ key: 'g', code: 'KeyI' }))).toBe(true);
    expect(match('i', ev({ key: 'g', code: 'KeyI' }))).toBe(false);
  });

  it('matches alt+g on macOS where Alt+G produces a copyright sign', () => {
    const event = ev({ key: '©', code: 'KeyG', altKey: true });
    expect(match('alt+g', event, 'mac')).toBe(true);
    expect(match('g', event, 'mac')).toBe(false);
  });

  it('requires the exact Shift state for letters', () => {
    expect(match('g', ev({ key: 'g', code: 'KeyG', shiftKey: true }))).toBe(false);
    expect(match('g', ev({ key: 'G', code: 'KeyG', shiftKey: true }))).toBe(false);
    expect(match('shift+e', ev({ key: 'E', code: 'KeyE', shiftKey: true }))).toBe(true);
    expect(match('shift+e', ev({ key: 'e', code: 'KeyE' }))).toBe(false);
  });

  it('matches ? on event.key and ignores Shift for other printable characters', () => {
    expect(match('?', ev({ key: '?', code: 'Slash', shiftKey: true }))).toBe(true);
    expect(match('?', ev({ key: '?', code: 'Slash' }))).toBe(true);
    expect(match('/', ev({ key: '/', code: 'Slash' }))).toBe(true);
    expect(match('/', ev({ key: '?', code: 'Slash', shiftKey: true }))).toBe(false);
  });

  it('matches digits on event.key, then on Digit<n>', () => {
    expect(match('1', ev({ key: '1', code: 'Digit1' }))).toBe(true);
    expect(match('1', ev({ key: '&', code: 'Digit1' }))).toBe(true); // AZERTY without Shift
    expect(match('1', ev({ key: '1', code: 'Digit1', shiftKey: true }))).toBe(false);
    expect(match('1', ev({ key: '2', code: 'Digit2' }))).toBe(false);
  });

  it('matches named keys', () => {
    expect(match('esc', ev({ key: 'Escape' }))).toBe(true);
    expect(match('enter', ev({ key: 'Enter' }))).toBe(true);
    expect(match('space', ev({ key: ' ' }))).toBe(true);
    expect(match('up', ev({ key: 'ArrowUp' }))).toBe(true);
    expect(match('pagedown', ev({ key: 'PageDown' }))).toBe(true);
    expect(match('f5', ev({ key: 'F5' }))).toBe(true);
    expect(match('esc', ev({ key: 'Enter' }))).toBe(false);
    expect(match('tab', ev({ key: 'Tab', shiftKey: true }))).toBe(false);
    expect(match('shift+tab', ev({ key: 'Tab', shiftKey: true }))).toBe(true);
  });

  it('maps mod to Meta on mac and Ctrl elsewhere', () => {
    const meta = ev({ key: 'k', code: 'KeyK', metaKey: true });
    const ctrl = ev({ key: 'k', code: 'KeyK', ctrlKey: true });
    expect(match('mod+k', meta, 'mac')).toBe(true);
    expect(match('mod+k', ctrl, 'mac')).toBe(false);
    expect(match('mod+k', ctrl, 'other')).toBe(true);
    expect(match('mod+k', meta, 'other')).toBe(false);
  });

  it('rejects modifiers the chord does not name', () => {
    expect(match('g', ev({ key: 'g', code: 'KeyG', altKey: true }))).toBe(false);
    expect(match('g', ev({ key: 'g', code: 'KeyG', ctrlKey: true }))).toBe(false);
    expect(match('g', ev({ key: 'g', code: 'KeyG', metaKey: true }))).toBe(false);
    expect(match('mod+k', ev({ key: 'k', code: 'KeyK', ctrlKey: true, altKey: true }))).toBe(false);
    expect(match('mod+k', ev({ key: 'k', code: 'KeyK', ctrlKey: true, shiftKey: true }))).toBe(
      false,
    );
    expect(match('esc', ev({ key: 'Escape', ctrlKey: true }))).toBe(false);
  });

  it('does not match a bare modifier key press', () => {
    expect(match('mod+k', ev({ key: 'Control', ctrlKey: true }))).toBe(false);
    expect(match('shift+e', ev({ key: 'Shift', shiftKey: true }))).toBe(false);
  });
});

describe('formatKeys', () => {
  it('labels chords per platform', () => {
    expect(formatKeys('mod+k', 'mac')).toEqual(['⌘K']);
    expect(formatKeys('mod+k', 'other')).toEqual(['Ctrl K']);
    expect(formatKeys('shift+e', 'mac')).toEqual(['⇧E']);
    expect(formatKeys('shift+e', 'other')).toEqual(['Shift E']);
    expect(formatKeys('alt+g', 'mac')).toEqual(['⌥G']);
    expect(formatKeys('ctrl+alt+x', 'other')).toEqual(['Ctrl Alt X']);
  });

  it('labels a sequence with one label per chord, and named keys', () => {
    expect(formatKeys('g i', 'other')).toEqual(['G', 'I']);
    expect(formatKeys('?', 'mac')).toEqual(['?']);
    expect(formatKeys('esc', 'other')).toEqual(['Esc']);
    expect(formatKeys('down', 'other')).toEqual(['↓']);
    expect(formatKeys('f3', 'other')).toEqual(['F3']);
  });
});

describe('classification', () => {
  const first = (binding: string) => {
    const chord = parseKeys(binding)[0];
    if (!chord) throw new Error('no chord');
    return chord;
  };

  it('knows command modifiers', () => {
    expect(hasCommandModifier(first('mod+k'))).toBe(true);
    expect(hasCommandModifier(first('alt+g'))).toBe(true);
    expect(hasCommandModifier(first('shift+e'))).toBe(false);
    expect(hasCommandModifier(first('g'))).toBe(false);
  });

  it('single-key bindings are printable and carry no command modifier', () => {
    for (const b of ['g', 'g i', 'shift+e', '?', 'space', '1']) {
      expect(isSingleKeyBinding(parseKeys(b)), b).toBe(true);
    }
    for (const b of ['mod+k', 'alt+g', 'esc', 'enter', 'up', 'tab', 'f1', 'ctrl+enter']) {
      expect(isSingleKeyBinding(parseKeys(b)), b).toBe(false);
    }
  });
});
