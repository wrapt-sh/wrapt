import { useMemo } from 'react';
import { useShortcutScope, useShortcuts, type ShortcutBinding } from '@/shell/sdk';
import {
  chordSignature,
  chordText,
  detectPlatform,
  isReservedChord,
  parseChord,
  type Platform,
} from '../shortcuts/chord';
import type { BoardUi, PlaceTool } from './board-ui';

/**
 * The board's keyboard map (PRD-11 section 6) as bindings of the shell's registry, so the help
 * sheet lists them and the registry's rules apply (single keys follow the off-switch of WCAG 2.1.4,
 * overlays block them, text fields keep their keys). Each binding names the key the engine's
 * keymap reads (`keyToAction`): the registry decides when a press counts, the engine what it means.
 * Left out on purpose: `Cmd+V` (the browser's paste event carries images and text), Space (a held
 * key: the canvas listens for its release) and `?` (the shell's own shortcuts sheet). The tools
 * `C`, `F`, `X`, `P`, `B`, `E`, `U` and the editing keys do nothing for a read-only person (the board UI refuses
 * them); `Cmd+F` finds on the board for everybody.
 */
export interface BoardKey {
  id: string;
  /** The registry's chord. */
  keys: string;
  label: string;
  /** The key the engine's keymap is given. */
  key: string;
  shift?: boolean;
  /** Ctrl or Cmd. */
  meta?: boolean;
  /**
   * A placing tool of the board UI (Table, Embed link, File) instead of an engine key: the engine's
   * keymap has no action for these, so the binding sets the tool itself.
   */
  placeTool?: PlaceTool;
}

export const BOARD_KEYS: readonly BoardKey[] = [
  { id: 'select', keys: 'v', label: 'Select tool', key: 'v' },
  { id: 'hand', keys: 'h', label: 'Hand tool', key: 'h' },
  { id: 'sticky', keys: 'n', label: 'Sticky note tool', key: 'n' },
  { id: 'text', keys: 't', label: 'Text tool', key: 't' },
  { id: 'shape', keys: 's', label: 'Shape tool', key: 's' },
  { id: 'card', keys: 'k', label: 'Card tool', key: 'k' },
  { id: 'frame', keys: 'f', label: 'Frame tool', key: 'f' },
  { id: 'connector', keys: 'c', label: 'Connector tool', key: 'c' },
  { id: 'comment', keys: 'x', label: 'Comment tool', key: 'x' },
  { id: 'pen', keys: 'p', label: 'Pen tool', key: 'p' },
  { id: 'table', keys: 'b', label: 'Table tool', key: 'b', placeTool: 'table' },
  { id: 'embed', keys: 'e', label: 'Embed link tool', key: 'e', placeTool: 'embed' },
  { id: 'file', keys: 'u', label: 'File tool', key: 'u', placeTool: 'file' },
  { id: 'zoom-in', keys: '=', label: 'Zoom in', key: '=' },
  { id: 'zoom-in-plus', keys: '+', label: 'Zoom in', key: '+' },
  { id: 'zoom-out', keys: '-', label: 'Zoom out', key: '-' },
  { id: 'zoom-fit', keys: '1', label: 'Zoom to fit', key: '1' },
  { id: 'zoom-selection', keys: '2', label: 'Zoom to selection', key: '2' },
  { id: 'zoom-reset', keys: '0', label: 'Zoom to 100%', key: '0' },
  { id: 'minimap', keys: 'm', label: 'Toggle minimap', key: 'm' },
  { id: 'undo', keys: 'mod+z', label: 'Undo', key: 'z', meta: true },
  { id: 'redo', keys: 'shift+mod+z', label: 'Redo', key: 'z', meta: true, shift: true },
  { id: 'duplicate', keys: 'mod+d', label: 'Duplicate', key: 'd', meta: true },
  { id: 'copy', keys: 'mod+c', label: 'Copy', key: 'c', meta: true },
  { id: 'cut', keys: 'mod+x', label: 'Cut', key: 'x', meta: true },
  { id: 'select-all', keys: 'mod+a', label: 'Select all', key: 'a', meta: true },
  { id: 'lock', keys: 'mod+l', label: 'Lock or unlock', key: 'l', meta: true },
  { id: 'find', keys: 'mod+f', label: 'Find on board', key: 'f', meta: true },
  { id: 'forward', keys: 'mod+]', label: 'Bring forward', key: ']', meta: true },
  { id: 'backward', keys: 'mod+[', label: 'Send backward', key: '[', meta: true },
  // Shift turns `]` into `}` on a US layout, which is the key the registry sees.
  { id: 'front', keys: 'mod+}', label: 'Bring to front (⇧⌘])', key: ']', meta: true, shift: true },
  { id: 'back', keys: 'mod+{', label: 'Send to back (⇧⌘[)', key: '[', meta: true, shift: true },
  { id: 'delete', keys: 'delete', label: 'Delete', key: 'Delete' },
  { id: 'backspace', keys: 'backspace', label: 'Delete', key: 'Backspace' },
  { id: 'edit', keys: 'enter', label: 'Edit text', key: 'Enter' },
  { id: 'escape', keys: 'esc', label: 'Deselect or leave the tool', key: 'Escape' },
  { id: 'nudge-left', keys: 'left', label: 'Nudge left', key: 'ArrowLeft' },
  { id: 'nudge-right', keys: 'right', label: 'Nudge right', key: 'ArrowRight' },
  { id: 'nudge-up', keys: 'up', label: 'Nudge up', key: 'ArrowUp' },
  { id: 'nudge-down', keys: 'down', label: 'Nudge down', key: 'ArrowDown' },
  {
    id: 'nudge-left-10',
    keys: 'shift+left',
    label: 'Nudge left 10 px',
    key: 'ArrowLeft',
    shift: true,
  },
  {
    id: 'nudge-right-10',
    keys: 'shift+right',
    label: 'Nudge right 10 px',
    key: 'ArrowRight',
    shift: true,
  },
  { id: 'nudge-up-10', keys: 'shift+up', label: 'Nudge up 10 px', key: 'ArrowUp', shift: true },
  {
    id: 'nudge-down-10',
    keys: 'shift+down',
    label: 'Nudge down 10 px',
    key: 'ArrowDown',
    shift: true,
  },
];

/**
 * The shell's own chords a board binding must not take (the shell registry's global scope sits
 * under the board's scope, so a board binding on one of these would shadow it): the command
 * palette, the shortcuts sheet and `g`, the start of every `g <letter>` sequence. The list is
 * static because a module reaches the registry only through the SDK, which does not list bindings.
 */
export const SHELL_CHORDS: readonly string[] = ['mod+k', '?', 'g'];

export interface ResolveOptions {
  platform?: Platform;
  /** Replaces `SHELL_CHORDS` (tests, or a registry that knows more). */
  shell?: readonly string[];
}

const has = (record: object, key: string): boolean =>
  Object.prototype.hasOwnProperty.call(record, key);

/**
 * The board's keys with a person's overrides applied. Never throws: an override is dropped (the
 * default stays) when it names no binding, is not a chord of the grammar, is reserved by the
 * browser, takes a shell chord, or clashes with another resolved board binding after `mod` and
 * `ctrl` are folded for the platform. Clashes between overrides drop every override in the clash,
 * so the result does not depend on the order of the map, and defaults are never touched, so a
 * default that changes later cannot stop a board from opening. A single set of keys always
 * registers: no two bindings of the result share a signature unless the defaults already do.
 */
export function resolveBoardKeys(
  overrides: unknown,
  options: ResolveOptions = {},
): readonly BoardKey[] {
  if (typeof overrides !== 'object' || overrides === null || Array.isArray(overrides)) {
    return BOARD_KEYS;
  }
  const platform = options.platform ?? detectPlatform();
  const shell = new Set(
    (options.shell ?? SHELL_CHORDS).map((chord) => chordSignature(chord, platform)),
  );
  const accepted = new Map<string, string>();
  for (const entry of BOARD_KEYS) {
    if (!has(overrides, entry.id)) continue;
    const chord = (overrides as Record<string, unknown>)[entry.id];
    if (typeof chord !== 'string' || chord === entry.keys) continue;
    const signature = chordSignature(chord, platform);
    if (signature === null || isReservedChord(chord, platform) || shell.has(signature)) continue;
    accepted.set(entry.id, chord);
  }
  for (;;) {
    const groups = new Map<string, string[]>();
    for (const entry of BOARD_KEYS) {
      const signature = chordSignature(accepted.get(entry.id) ?? entry.keys, platform);
      if (signature === null) continue;
      groups.set(signature, [...(groups.get(signature) ?? []), entry.id]);
    }
    let dropped = false;
    for (const ids of groups.values()) {
      if (ids.length < 2) continue;
      for (const id of ids) dropped = accepted.delete(id) || dropped;
    }
    if (!dropped) break;
  }
  return BOARD_KEYS.map((entry) => {
    const chord = accepted.get(entry.id);
    return chord === undefined ? entry : { ...entry, keys: chord };
  });
}

/**
 * Why `chord` cannot be the shortcut of binding `id` now, as a sentence for the person; null when
 * it can. `keys` is the resolved set in force. The dialog calls this before it saves.
 */
export function rebindProblem(
  id: string,
  chord: string,
  keys: readonly BoardKey[],
  options: ResolveOptions = {},
): string | null {
  const platform = options.platform ?? detectPlatform();
  const signature = chordSignature(chord, platform);
  if (parseChord(chord) === null || signature === null) {
    return 'That is not a shortcut. Use one key, with ⌘, ⌥ or ⇧ if you like.';
  }
  const text = chordText(chord, platform);
  if (isReservedChord(chord, platform)) {
    return `${text} is reserved by the browser. Pick another shortcut.`;
  }
  const shell = (options.shell ?? SHELL_CHORDS).some(
    (other) => chordSignature(other, platform) === signature,
  );
  if (shell) return `${text} is used by the app itself. Pick another shortcut.`;
  const clash = keys.find(
    (entry) => entry.id !== id && chordSignature(entry.keys, platform) === signature,
  );
  if (clash) return `${text} is already used by ${clash.label}. Pick another shortcut.`;
  return null;
}

const FIELD = 'input, textarea, select, [contenteditable]:not([contenteditable="false"])';

/** Whether the keyboard focus is in a text field (the board must not take those keys). */
export function typingInField(): boolean {
  const active = document.activeElement;
  return active instanceof Element && active.closest(FIELD) !== null;
}

/** The registry bindings of the board, wired to the board UI. */
export function boardBindings(
  ui: BoardUi,
  keys: readonly BoardKey[] = BOARD_KEYS,
): ShortcutBinding[] {
  return keys.map((entry) => ({
    id: `boards.${entry.id}`,
    keys: entry.keys,
    scope: 'list:board' as const,
    group: 'Boards',
    label: entry.label,
    when: () => !typingInField() && ui.state.get().editingId === null,
    run: () => {
      if (entry.placeTool !== undefined) {
        ui.setTool(entry.placeTool);
        return;
      }
      ui.key({
        type: 'down',
        key: entry.key,
        shift: entry.shift === true,
        alt: false,
        meta: entry.meta === true,
      });
    },
  }));
}

/**
 * Registers the board's shortcuts while the board is open. `overrides` is the person's saved map
 * (`useBoardShortcutOverrides`); while it loads, after an error, or when it holds anything
 * unusable, the defaults stand in for it (`resolveBoardKeys`).
 */
export function useBoardShortcuts(ui: BoardUi, overrides?: Readonly<Record<string, string>>): void {
  useShortcutScope('list:board');
  const bindings = useMemo(() => boardBindings(ui, resolveBoardKeys(overrides)), [ui, overrides]);
  useShortcuts(bindings);
}
