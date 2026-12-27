import { isValidConnectorStyle, type ConnectorStyle } from '@wrapt/board-engine';

/*
 * The connector styles a person saved from the Styles menu (mockup `.bd-stylepop`). They belong to
 * the viewer and live in the browser only: every storage read and write is guarded, and when the
 * storage is blocked the menu shows the built-in presets alone.
 */

export const CONNECTOR_STYLES_KEY = 'wrapt.boards.connectorStyles.v1';
export const MAX_SAVED_STYLES = 12;
export const MAX_STYLE_NAME = 24;

export interface SavedConnectorStyle {
  id: string;
  name: string;
  /** Every key is present, so applying it is complete. */
  style: ConnectorStyle;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function parseEntry(value: unknown): SavedConnectorStyle | undefined {
  if (!isRecord(value)) return undefined;
  const { id, name, style } = value;
  if (typeof id !== 'string' || id === '') return undefined;
  if (typeof name !== 'string' || name.trim() === '' || name.length > MAX_STYLE_NAME) {
    return undefined;
  }
  if (!isRecord(style)) return undefined;
  const complete = ['stroke', 'sw', 'dash', 'ah', 'bh', 'shape'].every(
    (key) => style[key] !== undefined,
  );
  if (!complete || !isValidConnectorStyle(style)) return undefined;
  return { id, name, style: style as unknown as ConnectorStyle };
}

/** The saved styles, or [] when there are none or the storage cannot be read. */
export function loadSavedStyles(): SavedConnectorStyle[] {
  try {
    const raw = window.localStorage.getItem(CONNECTOR_STYLES_KEY);
    if (raw === null) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const list: SavedConnectorStyle[] = [];
    for (const entry of parsed) {
      const next = parseEntry(entry);
      if (next) list.push(next);
      if (list.length >= MAX_SAVED_STYLES) break;
    }
    return list;
  } catch {
    return [];
  }
}

/** Writes the list; false when the storage refused (the list still works for this session). */
export function persistSavedStyles(list: readonly SavedConnectorStyle[]): boolean {
  try {
    window.localStorage.setItem(CONNECTOR_STYLES_KEY, JSON.stringify(list));
    return true;
  } catch {
    return false;
  }
}

/** The list with one more style, or null for an empty name or a full list. */
export function addSavedStyle(
  list: readonly SavedConnectorStyle[],
  name: string,
  style: ConnectorStyle,
): SavedConnectorStyle[] | null {
  const clean = name.trim().slice(0, MAX_STYLE_NAME);
  if (clean === '' || list.length >= MAX_SAVED_STYLES) return null;
  const id = `s${Date.now().toString(36)}${Math.random().toString(36).slice(2, 7)}`;
  return [...list, { id, name: clean, style: { ...style } }];
}
