import { describe, expect, it } from 'vitest';
import {
  chordParts,
  chordSignature,
  chordText,
  eventToChord,
  isReservedChord,
  isValidChord,
  parseChord,
  RESERVED_CHORDS,
} from './chord';

const press = (
  key: string,
  init: Partial<{
    code: string;
    ctrlKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
    metaKey: boolean;
  }> = {},
) => ({ key, code: '', ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...init });

describe('chord grammar', () => {
  it('accepts the registry and server grammar', () => {
    for (const ok of [
      'v',
      'mod+z',
      'shift+mod+z',
      'esc',
      'f5',
      'left',
      'mod+}',
      '+',
      'mod++',
      '=',
    ]) {
      expect(isValidChord(ok), ok).toBe(true);
    }
  });

  it('refuses everything else without throwing', () => {
    for (const bad of [
      '',
      'mod+',
      '+mod',
      'Mod+z',
      'mod+Z',
      'mod+mod+z',
      'meh+z',
      'g i',
      'mod+zz',
      'mod+ ',
      '++',
      'shift+',
    ]) {
      expect(isValidChord(bad), bad).toBe(false);
    }
    expect(parseChord(undefined)).toBeNull();
    expect(parseChord(42)).toBeNull();
  });
});

describe('chordSignature', () => {
  it('folds mod into ctrl off a Mac and into meta on a Mac', () => {
    expect(chordSignature('mod+z', 'other')).toBe(chordSignature('ctrl+z', 'other'));
    expect(chordSignature('mod+z', 'mac')).toBe(chordSignature('meta+z', 'mac'));
    expect(chordSignature('mod+z', 'mac')).not.toBe(chordSignature('ctrl+z', 'mac'));
    expect(chordSignature('mod+z', 'other')).not.toBe(chordSignature('meta+z', 'other'));
  });

  it('ignores the order of modifiers and the shift of a punctuation key', () => {
    expect(chordSignature('shift+mod+z', 'mac')).toBe(chordSignature('mod+shift+z', 'mac'));
    expect(chordSignature('mod+}', 'mac')).toBe(chordSignature('mod+shift+}', 'mac'));
    expect(chordSignature('shift+z', 'mac')).not.toBe(chordSignature('z', 'mac'));
  });

  it('is null for a text that is not a chord', () => {
    expect(chordSignature('nope+', 'mac')).toBeNull();
  });
});

describe('reserved chords', () => {
  it('lists the browser chords and matches them under any spelling', () => {
    expect(RESERVED_CHORDS).toContain('mod+w');
    expect(isReservedChord('mod+w', 'mac')).toBe(true);
    expect(isReservedChord('ctrl+w', 'other')).toBe(true);
    expect(isReservedChord('ctrl+w', 'mac')).toBe(false);
    expect(isReservedChord('shift+mod+t', 'other')).toBe(true);
    expect(isReservedChord('f5', 'other')).toBe(true);
    expect(isReservedChord('alt+f4', 'other')).toBe(true);
    expect(isReservedChord('mod+y', 'other')).toBe(false);
    expect(isReservedChord('garbage+', 'other')).toBe(false);
  });
});

describe('eventToChord', () => {
  it('writes mod for Cmd on a Mac and for Ctrl elsewhere', () => {
    expect(eventToChord(press('z', { metaKey: true }), 'mac')).toBe('mod+z');
    expect(eventToChord(press('z', { ctrlKey: true }), 'other')).toBe('mod+z');
    expect(eventToChord(press('z', { ctrlKey: true }), 'mac')).toBe('ctrl+z');
    expect(eventToChord(press('z', { metaKey: true }), 'other')).toBe('meta+z');
  });

  it('lower-cases letters and keeps shift for letters, digits and named keys only', () => {
    expect(eventToChord(press('Z', { shiftKey: true, metaKey: true }), 'mac')).toBe('mod+shift+z');
    expect(eventToChord(press('ArrowLeft', { shiftKey: true }), 'mac')).toBe('shift+left');
    expect(eventToChord(press('?', { shiftKey: true }), 'mac')).toBe('?');
    expect(eventToChord(press('}', { shiftKey: true, metaKey: true }), 'mac')).toBe('mod+}');
  });

  it('reads an Alt letter from the key code', () => {
    expect(eventToChord(press('©', { altKey: true, code: 'KeyG' }), 'mac')).toBe('alt+g');
  });

  it('reads a non-Latin letter from the key code, and refuses one with no code', () => {
    expect(eventToChord(press('ф', { code: 'KeyA' }), 'other')).toBe('a');
    expect(eventToChord(press('Ф', { code: 'KeyA', shiftKey: true }), 'other')).toBe('shift+a');
    expect(eventToChord(press('ф', { code: 'KeyA', ctrlKey: true }), 'other')).toBe('mod+a');
    expect(eventToChord(press('ф'), 'other')).toBeNull();
    expect(isValidChord('ф')).toBe(false);
    expect(isValidChord('mod+é')).toBe(false);
  });

  it('names the special keys and gives nothing for a lone modifier or an unknown key', () => {
    expect(eventToChord(press(' '), 'mac')).toBe('space');
    expect(eventToChord(press('Escape'), 'mac')).toBe('esc');
    expect(eventToChord(press('F5'), 'mac')).toBe('f5');
    expect(eventToChord(press('Shift', { shiftKey: true }), 'mac')).toBeNull();
    expect(eventToChord(press('Dead'), 'mac')).toBeNull();
    expect(eventToChord(press('Unidentified'), 'mac')).toBeNull();
  });

  it('always gives a chord of the grammar', () => {
    const samples = [
      press('+'),
      press('+', { ctrlKey: true }),
      press('ф'),
      press('1', { shiftKey: true }),
      press('Delete', { altKey: true }),
    ];
    for (const sample of samples) {
      const chord = eventToChord(sample, 'other');
      expect(chord === null || isValidChord(chord)).toBe(true);
    }
  });
});

describe('chord labels', () => {
  it('shows pills for a Mac and for the rest', () => {
    expect(chordParts('shift+mod+z', 'mac')).toEqual(['⇧', '⌘', 'Z']);
    expect(chordParts('mod+z', 'other')).toEqual(['Ctrl', 'Z']);
    expect(chordParts('left', 'mac')).toEqual(['←']);
    expect(chordText('mod+z', 'mac')).toBe('⌘Z');
    expect(chordText('mod+z', 'other')).toBe('Ctrl Z');
  });
});
