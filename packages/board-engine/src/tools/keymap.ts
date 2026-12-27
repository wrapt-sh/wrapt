import type { KeyInput, ToolName, ZoomMode } from './types.ts';

/** What a key press means, independent of the board state (PRD-11 section 6). */
export type Action =
  | { type: 'tool'; tool: ToolName }
  | { type: 'pan-hold'; down: boolean }
  | { type: 'zoom'; mode: ZoomMode }
  | { type: 'toggle-minimap' }
  | { type: 'undo' }
  | { type: 'redo' }
  | { type: 'duplicate' }
  | { type: 'copy' }
  | { type: 'cut' }
  | { type: 'paste' }
  | { type: 'select-all' }
  | { type: 'reorder'; op: 'front' | 'back' | 'forward' | 'backward' }
  | { type: 'delete' }
  | { type: 'lock' }
  | { type: 'edit' }
  | { type: 'escape' }
  | { type: 'nudge'; dx: number; dy: number }
  | { type: 'find' }
  | { type: 'shortcuts' };

/** One row of the PRD-11 shortcut table, for the shortcuts overlay and for tests. */
export interface KeyBinding {
  keys: string;
  description: string;
}

/**
 * The shortcut table of PRD-11 section 6 (BRD-FR-90) as displayed. `Cmd+K` (search) belongs to the
 * app shell and maps to no action here.
 */
export const SHORTCUT_TABLE: readonly KeyBinding[] = [
  { keys: 'V', description: 'Select' },
  { keys: 'H', description: 'Hand' },
  { keys: 'N', description: 'Sticky note' },
  { keys: 'T', description: 'Text' },
  { keys: 'S', description: 'Shape' },
  { keys: 'C', description: 'Connector' },
  { keys: 'F', description: 'Frame' },
  { keys: 'K', description: 'Card' },
  { keys: 'X', description: 'Comment' },
  { keys: 'P', description: 'Pen' },
  { keys: 'Space', description: 'Pan (hold)' },
  { keys: 'Cmd+scroll, +, -', description: 'Zoom' },
  { keys: '1', description: 'Fit' },
  { keys: '2', description: 'Zoom to selection' },
  { keys: '0', description: 'Zoom to 100%' },
  { keys: 'M', description: 'Minimap' },
  { keys: 'Cmd+Z', description: 'Undo' },
  { keys: 'Shift+Cmd+Z', description: 'Redo' },
  { keys: 'Cmd+D', description: 'Duplicate' },
  { keys: 'Cmd+C', description: 'Copy' },
  { keys: 'Cmd+X', description: 'Cut' },
  { keys: 'Cmd+V', description: 'Paste' },
  { keys: 'Cmd+A', description: 'Select all' },
  { keys: 'Cmd+]', description: 'Bring forward' },
  { keys: 'Cmd+[', description: 'Send backward' },
  { keys: 'Shift+Cmd+]', description: 'Bring to front' },
  { keys: 'Shift+Cmd+[', description: 'Send to back' },
  { keys: 'Delete, Backspace', description: 'Delete' },
  { keys: 'Cmd+L', description: 'Lock' },
  { keys: 'Enter', description: 'Edit text' },
  { keys: 'Esc', description: 'Deselect or leave tool' },
  { keys: 'Arrows', description: 'Nudge 1 px (Shift 10 px)' },
  { keys: 'Cmd+F', description: 'Find on board' },
  { keys: 'Cmd+K', description: 'Search everything (app shell)' },
  { keys: 'Cmd+/', description: 'Show shortcuts' },
];

const TOOL_KEYS: Record<string, ToolName> = {
  v: 'select',
  h: 'hand',
  n: 'sticky',
  t: 'text',
  s: 'shape',
  c: 'connector',
  f: 'frame',
  k: 'card',
  x: 'comment',
  p: 'pen',
};

const ARROWS: Record<string, [number, number]> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

function commandAction(key: string, shift: boolean): Action | null {
  switch (key) {
    case 'z':
      return { type: shift ? 'redo' : 'undo' };
    case 'd':
      return { type: 'duplicate' };
    case 'c':
      return { type: 'copy' };
    case 'x':
      return { type: 'cut' };
    case 'v':
      return { type: 'paste' };
    case 'a':
      return { type: 'select-all' };
    case ']':
    case '}':
      return { type: 'reorder', op: shift ? 'front' : 'forward' };
    case '[':
    case '{':
      return { type: 'reorder', op: shift ? 'back' : 'backward' };
    case 'l':
      return { type: 'lock' };
    case 'f':
      return { type: 'find' };
    case '/':
    case '?':
      return { type: 'shortcuts' };
    default:
      return null;
  }
}

/**
 * Maps a key event to an action, or null for keys the board does not handle (including `Cmd+K`,
 * which the app shell owns). Pure: it does not look at the board. `meta` is Ctrl or Cmd.
 */
export function keyToAction(input: KeyInput): Action | null {
  if (input.key === ' ' || input.key === 'Spacebar') {
    return input.meta || input.alt ? null : { type: 'pan-hold', down: input.type === 'down' };
  }
  if (input.type === 'up') return null;
  const key = input.key.length === 1 ? input.key.toLowerCase() : input.key;
  if (input.meta) return input.alt ? null : commandAction(key, input.shift);
  if (input.alt) return null;
  const tool = TOOL_KEYS[key];
  if (tool) return { type: 'tool', tool };
  const arrow = ARROWS[key];
  if (arrow) {
    const step = input.shift ? 10 : 1;
    return { type: 'nudge', dx: arrow[0] * step, dy: arrow[1] * step };
  }
  switch (key) {
    case '+':
    case '=':
      return { type: 'zoom', mode: 'in' };
    case '-':
    case '_':
      return { type: 'zoom', mode: 'out' };
    case '1':
      return { type: 'zoom', mode: 'fit' };
    case '2':
      return { type: 'zoom', mode: 'selection' };
    case '0':
      return { type: 'zoom', mode: 'reset' };
    case 'm':
      return { type: 'toggle-minimap' };
    case 'Delete':
    case 'Backspace':
      return { type: 'delete' };
    case 'Enter':
      return { type: 'edit' };
    case 'Escape':
      return { type: 'escape' };
    default:
      return null;
  }
}
