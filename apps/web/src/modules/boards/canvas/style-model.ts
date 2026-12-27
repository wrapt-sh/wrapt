import {
  normalizeTags,
  readTags,
  setItemStyle,
  setTags,
  STICKY_NAMES,
  type BoardItem,
  type BoardStore,
  type ItemType,
} from '@wrapt/board-engine';

/*
 * What the style toolbar offers (mockup `bdToolbarHTML`) and the one write each choice makes. The
 * values are the engine's style keys: `fill` and `stroke` hold a colour token (the sixteen sticky
 * names, a theme token or `none`), `fs` the text size, `shape` the shape kind.
 */

/** The six swatches the mockup shows inline for a sticky; the rest are behind "More colours". */
export const QUICK_STICKY_COLORS: readonly string[] = [
  'light_yellow',
  'light_green',
  'light_pink',
  'light_blue',
  'orange',
  'violet',
];

/** The sixteen colours, by the engine's names (Miro's). */
export const STICKY_PALETTE_NAMES: readonly string[] = STICKY_NAMES;

/** `light_yellow` as "Light yellow". */
export function colorLabel(name: string): string {
  const words = name.replace(/_/g, ' ');
  return words.charAt(0).toUpperCase() + words.slice(1);
}

export const TEXT_SIZES: readonly number[] = [12, 14, 16, 20, 24, 32, 48];

export interface ChoiceOption {
  value: string;
  label: string;
}

export const SHAPE_KINDS: readonly ChoiceOption[] = [
  { value: 'rect', label: 'Rectangle' },
  { value: 'roundrect', label: 'Rounded rectangle' },
  { value: 'pill', label: 'Pill' },
  { value: 'ellipse', label: 'Ellipse' },
  { value: 'diamond', label: 'Diamond' },
  { value: 'triangle', label: 'Triangle' },
  { value: 'parallelogram', label: 'Parallelogram' },
  { value: 'hexagon', label: 'Hexagon' },
  { value: 'star', label: 'Star' },
  { value: 'cylinder', label: 'Cylinder' },
  { value: 'arrow', label: 'Arrow' },
  { value: 'callout', label: 'Callout' },
  { value: 'process', label: 'Process' },
  { value: 'decision', label: 'Decision' },
  { value: 'terminator', label: 'Terminator' },
  { value: 'document', label: 'Document' },
];

/** The pen colours (mockup `BD_PEN`): the theme's ink, then four literals that read on both themes. */
export const PEN_COLORS: readonly ChoiceOption[] = [
  { value: 'ink', label: 'Black' },
  { value: '#3b6fd8', label: 'Blue' }, // color-check-ignore: pen literals read on both themes (mockup BD_PEN)
  { value: '#d9455f', label: 'Red' }, // color-check-ignore: pen literals read on both themes (mockup BD_PEN)
  { value: '#2e9e68', label: 'Green' }, // color-check-ignore: pen literals read on both themes (mockup BD_PEN)
  { value: '#e58a2b', label: 'Orange' }, // color-check-ignore: pen literals read on both themes (mockup BD_PEN)
];

/** The pen widths in world units (a stroke is 1 to 24). */
export const PEN_WIDTHS: readonly number[] = [2, 3, 6, 12];

/** Fills of a shape: the surface, no fill, then the sixteen colours. */
export const SHAPE_FILLS: readonly ChoiceOption[] = [
  { value: 'surface', label: 'White' },
  { value: 'none', label: 'No fill' },
  ...STICKY_PALETTE_NAMES.map((name) => ({ value: name, label: colorLabel(name) })),
];

/** Fills of a frame: the board's frame colour, no fill, then the sixteen colours. */
export const FRAME_FILLS: readonly ChoiceOption[] = [
  { value: 'frame', label: 'Default' },
  { value: 'none', label: 'No fill' },
  ...STICKY_PALETTE_NAMES.map((name) => ({ value: name, label: colorLabel(name) })),
];

/** Borders of a shape: the theme's greys and accent, none, then the sixteen colours. */
export const SHAPE_BORDERS: readonly ChoiceOption[] = [
  { value: 'muted', label: 'Grey' },
  { value: 'ink', label: 'Black' },
  { value: 'accent', label: 'Accent' },
  { value: 'none', label: 'No border' },
  ...STICKY_PALETTE_NAMES.map((name) => ({ value: name, label: colorLabel(name) })),
];

/** The accent of a card is its border colour. */
export const CARD_ACCENTS: readonly ChoiceOption[] = [
  { value: 'line2', label: 'None' },
  { value: 'accent', label: 'Accent' },
  { value: 'good', label: 'Green' },
  { value: 'warn', label: 'Amber' },
  { value: 'bad', label: 'Red' },
];

/** Which style controls an item type has. */
export interface StyleControls {
  stickyColor: boolean;
  size: boolean;
  shapeKind: boolean;
  fill: boolean;
  border: boolean;
  accent: boolean;
  /** Pen colour and width of a stroke. */
  pen: boolean;
  /** The header row of a table. */
  tableHeader: boolean;
  /** The tag editor: every kind but a connector (its own toolbar). */
  tags: boolean;
}

export function controlsFor(type: ItemType): StyleControls {
  return {
    stickyColor: type === 'sticky',
    size: type === 'sticky' || type === 'text' || type === 'shape' || type === 'card',
    shapeKind: type === 'shape',
    fill: type === 'shape' || type === 'frame',
    border: type === 'shape',
    accent: type === 'card',
    pen: type === 'stroke',
    tableHeader: type === 'table',
    tags: type !== 'connector',
  };
}

/** The text size an item shows now (its own, else the type's default). */
export function currentSize(item: BoardItem): number {
  const value = item.s['fs'];
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  switch (item.t) {
    case 'sticky':
      return 15;
    case 'text':
      return 16;
    case 'card':
      return 14;
    default:
      return 14;
  }
}

/**
 * One style choice as one transaction and one undo step: it never merges with the change before
 * or after it, however fast the person clicks.
 */
export function applyStyle(store: BoardStore, id: string, patch: Record<string, unknown>): void {
  store.gestureEnd();
  setItemStyle(store, [id], patch);
  store.gestureEnd();
}

/** The tags of an item, as written. */
export function itemTagList(item: BoardItem): string[] {
  return readTags(item.d);
}

/**
 * Adds a tag to an item (trimmed, cut to 24 characters; a repeat in another case is ignored, at
 * most 10 are kept) as one undo step. False when nothing changed.
 */
export function addTag(store: BoardStore, item: BoardItem, text: string): boolean {
  const current = readTags(item.d);
  const next = normalizeTags([...current, text]);
  if (next.length === current.length) return false;
  return setTags(store, [item.id], next).length > 0;
}

/** Takes a tag off an item as one undo step. */
export function removeTag(store: BoardStore, item: BoardItem, tag: string): boolean {
  const current = readTags(item.d);
  const next = current.filter((entry) => entry !== tag);
  if (next.length === current.length) return false;
  return setTags(store, [item.id], next).length > 0;
}
