import { getItems } from '../model/doc.ts';
import { setStyle, setUpdatedAt } from '../model/items.ts';
import { validateItemData } from '../model/item-data.ts';
import type { BoardItem } from '../model/types.ts';
import type { BoardStore } from '../store/store.ts';
import * as Y from 'yjs';

/** Arrowhead names a connector end takes (`c.ah` at end a, `c.bh` at end b). */
export const CONNECTOR_HEADS = ['none', 'arrow', 'triangle', 'dot', 'diamond'] as const;
export type ConnectorHead = (typeof CONNECTOR_HEADS)[number];

export const CONNECTOR_SHAPES = ['straight', 'elbow', 'curved'] as const;
export type ConnectorShapeName = (typeof CONNECTOR_SHAPES)[number];

/** `solid` is stored as no `s.dash` key; a number list is a custom dash pattern. */
export type ConnectorDash = 'solid' | 'dashed' | 'dotted' | readonly number[];

/** The look of a connector: line style in `item.s`, heads and shape in `item.c`. */
export interface ConnectorStyle {
  stroke: string;
  sw: number;
  dash: ConnectorDash;
  ah: ConnectorHead;
  bh: ConnectorHead;
  shape: ConnectorShapeName;
}

export const MIN_CONNECTOR_WIDTH = 1;
export const MAX_CONNECTOR_WIDTH = 24;
const MAX_DASH_ENTRIES = 8;
const MAX_STROKE_CHARS = 64;

/** What the painter shows for a connector with no style keys. */
export const DEFAULT_CONNECTOR_STYLE: Readonly<ConnectorStyle> = {
  stroke: 'muted',
  sw: 2,
  dash: 'solid',
  ah: 'none',
  bh: 'arrow',
  shape: 'elbow',
};

function isHead(value: unknown): value is ConnectorHead {
  return typeof value === 'string' && (CONNECTOR_HEADS as readonly string[]).includes(value);
}

function isShape(value: unknown): value is ConnectorShapeName {
  return typeof value === 'string' && (CONNECTOR_SHAPES as readonly string[]).includes(value);
}

function isDashList(value: unknown): value is number[] {
  return (
    Array.isArray(value) &&
    value.length > 0 &&
    value.length <= MAX_DASH_ENTRIES &&
    value.every((n) => typeof n === 'number' && Number.isFinite(n) && n >= 0)
  );
}

function isWidth(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isFinite(value) &&
    value >= MIN_CONNECTOR_WIDTH &&
    value <= MAX_CONNECTOR_WIDTH
  );
}

/** The style of a connector item, with the defaults for missing or invalid keys. */
export function styleOf(item: BoardItem): ConnectorStyle {
  const s = item.s;
  const c = item.c ?? {};
  const stroke = s['stroke'];
  const dash = s['dash'];
  const d = DEFAULT_CONNECTOR_STYLE;
  return {
    stroke: typeof stroke === 'string' && stroke !== '' ? stroke : d.stroke,
    sw: isWidth(s['sw']) ? s['sw'] : d.sw,
    dash: dash === 'dashed' || dash === 'dotted' || isDashList(dash) ? dash : d.dash,
    ah: isHead(c['ah']) ? c['ah'] : d.ah,
    bh: isHead(c['bh']) ? c['bh'] : d.bh,
    shape: isShape(c['shape']) ? c['shape'] : d.shape,
  };
}

/** Whether every key present in `style` holds a value a connector accepts. */
export function isValidConnectorStyle(style: Partial<ConnectorStyle>): boolean {
  if (style.stroke !== undefined) {
    if (typeof style.stroke !== 'string' || style.stroke === '') return false;
    if (style.stroke.length > MAX_STROKE_CHARS) return false;
  }
  if (style.sw !== undefined && !isWidth(style.sw)) return false;
  if (style.dash !== undefined) {
    const dash: unknown = style.dash;
    if (dash !== 'solid' && dash !== 'dashed' && dash !== 'dotted' && !isDashList(dash)) {
      return false;
    }
  }
  if (style.ah !== undefined && !isHead(style.ah)) return false;
  if (style.bh !== undefined && !isHead(style.bh)) return false;
  if (style.shape !== undefined && !isShape(style.shape)) return false;
  return true;
}

function styleKeys(style: Partial<ConnectorStyle>): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  if (style.stroke !== undefined) patch['stroke'] = style.stroke;
  if (style.sw !== undefined) patch['sw'] = style.sw;
  if (style.dash !== undefined) {
    patch['dash'] = style.dash === 'solid' ? undefined : style.dash;
  }
  return patch;
}

/**
 * Applies the given style keys to every connector in `ids` in ONE transaction (one undo step).
 * Keys not given stay as they are, and so do the ends, waypoints and label. Ids that are not
 * connectors are skipped; an invalid value changes nothing and returns []. Returns the ids
 * changed, in order, without repeats.
 */
export function applyConnectorStyle(
  store: BoardStore,
  ids: readonly string[],
  style: Partial<ConnectorStyle>,
): string[] {
  if (!isValidConnectorStyle(style)) return [];
  const sPatch = styleKeys(style);
  const cPatch: Record<string, string> = {};
  if (style.ah !== undefined) cPatch['ah'] = style.ah;
  if (style.bh !== undefined) cPatch['bh'] = style.bh;
  if (style.shape !== undefined) cPatch['shape'] = style.shape;
  if (Object.keys(sPatch).length === 0 && Object.keys(cPatch).length === 0) return [];
  const targets: string[] = [];
  for (const id of new Set(ids)) {
    const item = store.item(id);
    if (item?.t !== 'connector') continue;
    const merged = { ...item.s };
    for (const [key, value] of Object.entries(sPatch)) {
      if (value === undefined) Reflect.deleteProperty(merged, key);
      else merged[key] = value;
    }
    if (validateItemData('connector', merged, item.d).length > 0) continue;
    if (!(getItems(store.doc).get(id)?.get('c') instanceof Y.Map)) continue;
    targets.push(id);
  }
  if (targets.length === 0) return [];
  store.transact(() => {
    for (const id of targets) {
      if (Object.keys(sPatch).length > 0) setStyle(store.doc, id, sPatch);
      const cMap = getItems(store.doc).get(id)?.get('c');
      if (cMap instanceof Y.Map) {
        for (const [key, value] of Object.entries(cPatch)) cMap.set(key, value);
      }
      setUpdatedAt(store.doc, id, store.now());
    }
  });
  return targets;
}
