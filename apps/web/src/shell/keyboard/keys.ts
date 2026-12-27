/**
 * The key grammar of the shortcut registry (ADR-0026 "Shortcut registry", plan 4.7). Pure: no DOM.
 *
 * A binding is one chord or a space-separated sequence of chords: `'mod+k'`, `'g i'`, `'shift+e'`,
 * `'?'`, `'esc'`. A chord is `modifier+...+key`. Modifiers: `mod` (Meta on macOS, Ctrl elsewhere),
 * `ctrl`, `alt`, `shift`, `meta`. A key is one printable character or a name from `KEY_NAMES`.
 * The parser is ours, not `tinykeys`: letters must match on `event.code` when `event.key` is not a
 * Latin letter, so `g i` works on a Cyrillic layout.
 */

export type Platform = 'mac' | 'other';

/** One parsed chord. `key` is a lower-case character or a name from `KEY_NAMES`. */
export interface Chord {
  key: string;
  /** True when `key` is a name (`esc`, `up`), false when it is a printable character. */
  named: boolean;
  mod: boolean;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
}

/** The part of a `KeyboardEvent` the matcher reads. */
export interface KeyEventLike {
  key: string;
  code: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
}

/** Key names and the `KeyboardEvent.key` value each stands for. */
const NAMED: Record<string, string> = {
  esc: 'Escape',
  enter: 'Enter',
  space: ' ',
  tab: 'Tab',
  backspace: 'Backspace',
  delete: 'Delete',
  up: 'ArrowUp',
  down: 'ArrowDown',
  left: 'ArrowLeft',
  right: 'ArrowRight',
  home: 'Home',
  end: 'End',
  pageup: 'PageUp',
  pagedown: 'PageDown',
  ...Object.fromEntries(
    Array.from({ length: 12 }, (_, i) => [`f${String(i + 1)}`, `F${String(i + 1)}`]),
  ),
};

export const KEY_NAMES: readonly string[] = Object.keys(NAMED);

const MODIFIERS = ['mod', 'ctrl', 'alt', 'shift', 'meta'] as const;
type Modifier = (typeof MODIFIERS)[number];

const isModifier = (token: string): token is Modifier =>
  (MODIFIERS as readonly string[]).includes(token);

function fail(binding: string, why: string): never {
  throw new Error(`Invalid key binding ${JSON.stringify(binding)}: ${why}`);
}

function parseChord(binding: string, text: string): Chord {
  if (text === '') fail(binding, 'empty chord (use single spaces between chords)');
  // The plus key itself: `+` or `mod++`.
  let modifierText: string;
  let keyText: string;
  if (text === '+') {
    modifierText = '';
    keyText = '+';
  } else if (text.endsWith('++')) {
    modifierText = text.slice(0, -2);
    keyText = '+';
    if (modifierText === '') fail(binding, 'missing modifier before the plus key');
  } else {
    const parts = text.split('+');
    keyText = parts.pop() ?? '';
    modifierText = parts.join('+');
    if (keyText === '') fail(binding, 'missing key after the last "+"');
    if (parts.length > 0 && parts.some((p) => p === '')) fail(binding, 'empty modifier');
  }

  const chord: Chord = {
    key: '',
    named: false,
    mod: false,
    ctrl: false,
    alt: false,
    shift: false,
    meta: false,
  };
  if (modifierText !== '') {
    for (const token of modifierText.split('+')) {
      const name = token.toLowerCase();
      if (!isModifier(name)) fail(binding, `unknown modifier "${token}"`);
      if (chord[name]) fail(binding, `modifier "${name}" is repeated`);
      chord[name] = true;
    }
  }

  const lower = keyText.toLowerCase();
  if (keyText.length > 1 && lower in NAMED) {
    chord.key = lower;
    chord.named = true;
  } else if (Array.from(keyText).length === 1) {
    if (/[A-Z]/.test(keyText)) fail(binding, `use "shift+${lower}" for an upper-case letter`);
    if (/\s/.test(keyText)) fail(binding, 'use "space" for the space key');
    chord.key = keyText;
  } else {
    fail(binding, `unknown key "${keyText}"`);
  }
  return chord;
}

/** Parses a binding into chords; throws an `Error` that names the binding when it is malformed. */
export function parseKeys(binding: string): Chord[] {
  if (binding === '') fail(binding, 'empty');
  return binding.split(' ').map((text) => parseChord(binding, text));
}

const LATIN_LETTER = /^[a-z]$/i;
const DIGIT = /^[0-9]$/;

/** Whether the chord names Ctrl (directly, or through `mod` off macOS). */
function needsCtrl(chord: Chord, platform: Platform): boolean {
  return chord.ctrl || (chord.mod && platform === 'other');
}

/** Whether the chord names Meta (directly, or through `mod` on macOS). */
function needsMeta(chord: Chord, platform: Platform): boolean {
  return chord.meta || (chord.mod && platform === 'mac');
}

/**
 * Whether a keydown event is this chord.
 * - Letters match on `event.key` when it is a Latin letter, otherwise on `event.code` (`KeyG`);
 *   digits likewise (`Digit1`). Letters, digits and named keys need the exact Shift state.
 * - Other printable characters match on `event.key` and ignore Shift (`?` is Shift+/ on US).
 * - Modifiers must match exactly: a modifier the chord does not name makes it not match, so the
 *   bare `g` does not match Alt+G, while `alt+g` matches `{ key: '©', code: 'KeyG', altKey: true }`.
 */
export function matchChord(chord: Chord, event: KeyEventLike, platform: Platform): boolean {
  if (event.ctrlKey !== needsCtrl(chord, platform)) return false;
  if (event.metaKey !== needsMeta(chord, platform)) return false;
  if (event.altKey !== chord.alt) return false;

  if (chord.named) {
    return event.shiftKey === chord.shift && event.key === NAMED[chord.key];
  }
  if (LATIN_LETTER.test(chord.key)) {
    if (event.shiftKey !== chord.shift) return false;
    return LATIN_LETTER.test(event.key)
      ? event.key.toLowerCase() === chord.key
      : event.code === `Key${chord.key.toUpperCase()}`;
  }
  if (DIGIT.test(chord.key)) {
    if (event.shiftKey !== chord.shift) return false;
    return DIGIT.test(event.key) ? event.key === chord.key : event.code === `Digit${chord.key}`;
  }
  return event.key === chord.key;
}

/** Whether the chord carries `mod`, `ctrl`, `alt` or `meta`. */
export function hasCommandModifier(chord: Chord): boolean {
  return chord.mod || chord.ctrl || chord.alt || chord.meta;
}

/** Named keys that type a character; the rest (`esc`, arrows, `enter`...) are not character keys. */
const CHARACTER_NAMES = new Set(['space']);

/**
 * Whether a binding is a "single-key" shortcut in the sense of WCAG 2.1.4: no chord carries
 * `mod`, `ctrl`, `alt` or `meta`, and every key is a character (`g`, `shift+e`, `?`, `g i`).
 * `esc`, arrows, `enter` and function keys are not.
 */
export function isSingleKeyBinding(chords: readonly Chord[]): boolean {
  return chords.every((c) => !hasCommandModifier(c) && (!c.named || CHARACTER_NAMES.has(c.key)));
}

const MAC_MODIFIER = { ctrl: '⌃', alt: '⌥', shift: '⇧', meta: '⌘', mod: '⌘' } as const;
const OTHER_MODIFIER = {
  ctrl: 'Ctrl',
  alt: 'Alt',
  shift: 'Shift',
  meta: 'Meta',
  mod: 'Ctrl',
} as const;

const NAME_LABEL: Record<string, string> = {
  esc: 'Esc',
  enter: 'Enter',
  space: 'Space',
  tab: 'Tab',
  backspace: 'Backspace',
  delete: 'Delete',
  up: '↑',
  down: '↓',
  left: '←',
  right: '→',
  home: 'Home',
  end: 'End',
  pageup: 'PgUp',
  pagedown: 'PgDn',
};

function formatChord(chord: Chord, platform: Platform): string {
  const table = platform === 'mac' ? MAC_MODIFIER : OTHER_MODIFIER;
  const labels: string[] = [];
  const add = (label: string) => {
    if (!labels.includes(label)) labels.push(label);
  };
  if (chord.ctrl) add(table.ctrl);
  if (chord.alt) add(table.alt);
  if (chord.shift) add(table.shift);
  if (chord.meta) add(table.meta);
  if (chord.mod) add(table.mod);
  const key = chord.named
    ? (NAME_LABEL[chord.key] ?? chord.key.toUpperCase())
    : chord.key.toUpperCase();
  return platform === 'mac' ? `${labels.join('')}${key}` : [...labels, key].join(' ');
}

/** One label per chord: `formatKeys('mod+k', 'mac')` is `['⌘K']`, on other platforms `['Ctrl K']`. */
export function formatKeys(binding: string | readonly Chord[], platform: Platform): string[] {
  const chords = typeof binding === 'string' ? parseKeys(binding) : binding;
  return chords.map((chord) => formatChord(chord, platform));
}
