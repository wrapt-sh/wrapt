import type { Point } from '../geometry/rect.ts';
import { insertPortable, removeItems, selectionPayload } from './commands.ts';
import type { BoardStore } from './store.ts';

export interface PasteOptions {
  /** World point to centre the pasted items on. Without it the paste is offset by `offset`. */
  at?: Point;
  /** Shift of the pasted items; default 20, 20. Ignored when `at` is given. */
  offset?: Point;
}

const DEFAULT_OFFSET: Point = { x: 20, y: 20 };

/**
 * The selection as portable JSON text (`toPortable` mode `paste-source`), or '' when nothing is
 * selected. Closure rules (plan section 3a, M1): a selected frame brings its children; a child
 * copied without its frame is written with world coordinates and no parent; a connector end
 * attached to an item that is not copied becomes a free end at its current world point.
 */
export function copySelection(store: BoardStore): string {
  if (store.selection.length === 0) return '';
  return JSON.stringify(selectionPayload(store, store.selection));
}

/** Copies the selection and deletes it (frames take their children along). Returns the text. */
export function cutSelection(store: BoardStore): string {
  const text = copySelection(store);
  if (text === '') return '';
  store.gestureEnd();
  removeItems(store, store.selection, { frameChildren: 'delete' });
  store.gestureEnd();
  return text;
}

function parseJson(text: string): unknown {
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return undefined;
  }
}

function rootBounds(json: unknown): { x: number; y: number; w: number; h: number } | undefined {
  if (typeof json !== 'object' || json === null || !('items' in json)) return undefined;
  const items: unknown = json.items;
  if (!Array.isArray(items)) return undefined;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const raw of items as unknown[]) {
    if (typeof raw !== 'object' || raw === null) continue;
    const item = raw as Record<string, unknown>;
    const { x, y, w, h, p } = item;
    // Children of a copied frame are frame-relative; only world-space roots place the paste.
    if (p !== undefined && p !== null) continue;
    if (typeof x !== 'number' || typeof y !== 'number') continue;
    if (typeof w !== 'number' || typeof h !== 'number') continue;
    minX = Math.min(minX, x);
    minY = Math.min(minY, y);
    maxX = Math.max(maxX, x + w);
    maxY = Math.max(maxY, y + h);
  }
  if (!Number.isFinite(minX) || !Number.isFinite(minY)) return undefined;
  return { x: minX, y: minY, w: maxX - minX, h: maxY - minY };
}

/**
 * Pastes clipboard text produced by `copySelection`: new ids, references rewritten, ranks above
 * everything, offsets applied once to world-space roots, in ONE transaction; the pasted items
 * become the selection. Text that is not a valid board payload (or would break a board limit)
 * returns false and writes nothing.
 */
export function pasteClipboard(
  store: BoardStore,
  text: string,
  options: PasteOptions = {},
): boolean {
  const json = parseJson(text);
  if (json === undefined) return false;
  let offset = options.offset ?? DEFAULT_OFFSET;
  if (options.at) {
    const bounds = rootBounds(json);
    if (bounds) {
      offset = {
        x: options.at.x - (bounds.x + bounds.w / 2),
        y: options.at.y - (bounds.y + bounds.h / 2),
      };
    }
  }
  store.gestureEnd();
  let ids: string[];
  try {
    ids = insertPortable(store, json, offset);
  } catch {
    return false;
  }
  store.select(ids);
  store.gestureEnd();
  return ids.length > 0;
}
