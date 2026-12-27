/**
 * Chords of the board's customisable shortcuts. Pure: no DOM except `detectPlatform`.
 *
 * The grammar is the shell registry's and the server's (`PATCH /api/v1/boards/shortcuts`): one
 * chord, `modifier+...+key`, modifiers `mod`, `ctrl`, `alt`, `shift`, `meta` (lower case, each
 * once), then one key: a single printable character (not an upper-case ASCII letter, not a
 * space) or a name from `KEY_NAMES`. Boards keeps its own copy of the parser (module rule: a
 * module reaches the shell only through its SDK); the registry stays the judge of what runs.
 */

export type Platform = 'mac' | 'other';

export interface ParsedChord {
  key: string;
  named: boolean;
  mod: boolean;
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
}

/** Key names and the `KeyboardEvent.key` each stands for. */
const NAMED: Readonly<Record<string, string>> = {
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

const NAME_OF_KEY: ReadonlyMap<string, string> = new Map(
  Object.entries(NAMED).map(([name, key]) => [key, name]),
);

const MODIFIERS = ['mod', 'ctrl', 'alt', 'shift', 'meta'] as const;
type Modifier = (typeof MODIFIERS)[number];
const isModifier = (token: string): token is Modifier =>
  (MODIFIERS as readonly string[]).includes(token);

/** The platform, for what `mod` means (Cmd on a Mac, Ctrl elsewhere). */
export function detectPlatform(): Platform {
  if (typeof navigator === 'undefined') return 'other';
  return /Mac|iPhone|iPad/.test(navigator.platform) ? 'mac' : 'other';
}

/** Parses one chord; null when the text is not in the grammar. Never throws. */
export function parseChord(text: unknown): ParsedChord | null {
  if (typeof text !== 'string' || text === '') return null;
  let modifierText: string;
  let keyText: string;
  if (text === '+') {
    modifierText = '';
    keyText = '+';
  } else if (text.endsWith('++')) {
    modifierText = text.slice(0, -2);
    keyText = '+';
    if (modifierText === '') return null;
  } else {
    const parts = text.split('+');
    keyText = parts.pop() ?? '';
    modifierText = parts.join('+');
    if (keyText === '' || parts.some((p) => p === '')) return null;
  }
  const chord: ParsedChord = {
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
      if (!isModifier(token) || chord[token]) return null;
      chord[token] = true;
    }
  }
  if (keyText.length > 1 && keyText in NAMED) {
    chord.key = keyText;
    chord.named = true;
  } else if (Array.from(keyText).length === 1) {
    // The server accepts printable ASCII only (not upper-case, not a space).
    if (!/^[!-~]$/.test(keyText) || /[A-Z]/.test(keyText)) return null;
    chord.key = keyText;
  } else {
    return null;
  }
  return chord;
}

/** Whether the text is a chord of the grammar. */
export const isValidChord = (text: unknown): boolean => parseChord(text) !== null;

const isLetterOrDigit = (key: string): boolean =>
  key.toLowerCase() !== key.toUpperCase() || /^[0-9]$/.test(key);

/**
 * The same key press under any spelling gives the same signature: `mod` is folded into `ctrl` or
 * `meta` for the platform, and Shift counts only where the registry's matcher reads it (letters,
 * digits and named keys; for `?` or `}` the layout decides). Two bindings with one signature
 * would clash in the registry.
 */
export function chordSignature(chord: string, platform: Platform): string | null {
  const parsed = parseChord(chord);
  if (parsed === null) return null;
  const ctrl = parsed.ctrl || (parsed.mod && platform === 'other');
  const meta = parsed.meta || (parsed.mod && platform === 'mac');
  const shift = parsed.shift && (parsed.named || isLetterOrDigit(parsed.key));
  return [ctrl, meta, parsed.alt, shift, parsed.key].join(',');
}

/** Chords the browser or the OS keeps: refused when rebinding (the defaults are exempt). */
export const RESERVED_CHORDS: readonly string[] = [
  'mod+t',
  'mod+w',
  'mod+n',
  'mod+q',
  'mod+l',
  'mod+r',
  'mod+tab',
  'mod+shift+t',
  'mod+shift+n',
  'f5',
  'f11',
  'f12',
  'alt+f4',
  'mod+shift+i',
];

export function isReservedChord(chord: string, platform: Platform): boolean {
  const signature = chordSignature(chord, platform);
  if (signature === null) return false;
  return RESERVED_CHORDS.some((reserved) => chordSignature(reserved, platform) === signature);
}

/**
 * The chord a key press is, for recording a shortcut; null for a lone modifier or a key with no
 * name in the grammar. Alt changes `event.key` on a Mac (Alt+G types a copyright sign), so a
 * letter or digit is read from `event.code` then. Shift is written for letters, digits and named
 * keys only (`?` is already the shifted key).
 */
export function eventToChord(
  event: {
    key: string;
    code?: string;
    ctrlKey: boolean;
    altKey: boolean;
    shiftKey: boolean;
    metaKey: boolean;
  },
  platform: Platform,
): string | null {
  let key = event.key;
  // Alt changes `event.key` on a Mac, and a non-Latin layout types `ф` for the G key: both are read
  // from `event.code`, as the shell registry does, so the chord is always ASCII.
  const nonLatin = Array.from(key).length === 1 && !/^[\x20-\x7e]$/.test(key);
  if ((event.altKey || nonLatin) && event.code !== undefined) {
    const letter = /^Key([A-Z])$/.exec(event.code);
    const digit = /^Digit([0-9])$/.exec(event.code);
    if (letter?.[1] !== undefined) key = letter[1].toLowerCase();
    else if (digit?.[1] !== undefined) key = digit[1];
  }
  let name: string;
  let named = false;
  if (key.length > 1) {
    const found = NAME_OF_KEY.get(key);
    if (found === undefined) return null;
    name = found;
    named = true;
  } else if (Array.from(key).length === 1) {
    if (key === ' ') {
      name = 'space';
      named = true;
    } else if (/\s/.test(key)) {
      return null;
    } else {
      name = key.toLowerCase();
    }
  } else {
    return null;
  }
  const mods: string[] = [];
  const mac = platform === 'mac';
  if (mac ? event.metaKey : event.ctrlKey) mods.push('mod');
  if (mac ? event.ctrlKey : event.metaKey) mods.push(mac ? 'ctrl' : 'meta');
  if (event.altKey) mods.push('alt');
  if (event.shiftKey && (named || isLetterOrDigit(name))) mods.push('shift');
  const text = [...mods, name].join('+');
  return parseChord(text) === null ? null : text;
}

const MAC_MODS: Record<Modifier, string> = { mod: '⌘', ctrl: '⌃', alt: '⌥', shift: '⇧', meta: '⌘' };
const OTHER_MODS: Record<Modifier, string> = {
  mod: 'Ctrl',
  ctrl: 'Ctrl',
  alt: 'Alt',
  shift: 'Shift',
  meta: 'Meta',
};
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

/** The pills of a chord, one per part (`mod+shift+z` is `⌘`, `⇧`, `Z` on a Mac). */
export function chordParts(chord: string, platform: Platform): string[] {
  const parsed = parseChord(chord);
  if (parsed === null) return [chord];
  const table = platform === 'mac' ? MAC_MODS : OTHER_MODS;
  const parts: string[] = [];
  const add = (label: string): void => {
    if (!parts.includes(label)) parts.push(label);
  };
  if (parsed.ctrl) add(table.ctrl);
  if (parsed.alt) add(table.alt);
  if (parsed.shift) add(table.shift);
  if (parsed.meta) add(table.meta);
  if (parsed.mod) add(table.mod);
  add(
    parsed.named ? (NAME_LABEL[parsed.key] ?? parsed.key.toUpperCase()) : parsed.key.toUpperCase(),
  );
  return parts;
}

/** A chord as one phrase, for messages (`⌘Z`, `Ctrl Z`). */
export function chordText(chord: string, platform: Platform): string {
  return chordParts(chord, platform).join(platform === 'mac' ? '' : ' ');
}
