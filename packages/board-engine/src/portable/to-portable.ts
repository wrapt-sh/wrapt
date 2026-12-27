import * as Y from 'yjs';
import { getItems } from '../model/doc.ts';
import { indexById, readAllItems, resolveWorldRect } from '../model/items.ts';
import type { BoardItem } from '../model/types.ts';
import { isAttachedEndpoint, parseEndpoint } from '../model/types.ts';
import { resolveConnectorItem } from '../router/connector.ts';
import { fragmentToMarkdown } from './markdown.ts';
import { PORTABLE_FORMAT, PORTABLE_VERSION } from './types.ts';
import type { PortableBoard, PortableItem } from './types.ts';

/**
 * - `export`: the whole board (or exactly `ids`), ids kept: "Export as JSON" and board copies.
 * - `copy`: like `export`; the source of a board copy or a template.
 * - `paste-source`: a clipboard selection; a selected frame brings its children.
 */
export type PortableMode = 'copy' | 'export' | 'paste-source';

export interface ToPortableOptions {
  ids?: readonly string[];
  mode: PortableMode;
}

// The keys of an item's Y.Map that the converter maps itself; anything else is carried through.
const KNOWN_KEYS = new Set(['t', 'g', 'z', 'lock', 's', 'd', 'tx', 'c', 'by', 'ts', 'up', 'pr']);

function selectedIds(
  all: readonly BoardItem[],
  ids: readonly string[] | undefined,
  mode: PortableMode,
): Set<string> {
  if (ids === undefined) return new Set(all.map((item) => item.id));
  const known = new Set(all.map((item) => item.id));
  const chosen = new Set(ids.filter((id) => known.has(id)));
  if (mode === 'paste-source') {
    for (const item of all) {
      const parent = item.g[5];
      if (parent !== null && chosen.has(parent) && !chosen.has(item.id)) chosen.add(item.id);
    }
  }
  return chosen;
}

function connectorForPayload(
  connector: BoardItem,
  label: string,
  chosen: ReadonlySet<string>,
  byId: ReadonlyMap<string, BoardItem>,
): Record<string, unknown> {
  const c = connector.c ?? {};
  const next: Record<string, unknown> = { ...c };
  // The label travels as Markdown in `lb`; a legacy scalar `label` becomes `lb` too.
  const legacy = typeof c['label'] === 'string' ? c['label'] : '';
  Reflect.deleteProperty(next, 'label');
  Reflect.deleteProperty(next, 'lb');
  if (label !== '') next['lb'] = label;
  else if (legacy !== '') next['lb'] = legacy;
  const a = parseEndpoint(c['a']);
  const b = parseEndpoint(c['b']);
  // The same resolution as the router, so the copied free end is where the connector was drawn.
  const resolved = resolveConnectorItem(connector, byId);
  for (const [key, end, point] of [
    ['a', a, resolved?.start.point],
    ['b', b, resolved?.end.point],
  ] as const) {
    if (!end) continue;
    if (isAttachedEndpoint(end)) {
      if (chosen.has(end.i)) continue;
      const fallback = end.pt ? { x: end.pt[0], y: end.pt[1] } : { x: 0, y: 0 };
      const free = point ?? fallback;
      next[key] = { x: free.x, y: free.y };
    } else if (end.was && !chosen.has(end.was.i)) {
      next[key] = { x: end.x, y: end.y };
    }
  }
  return next;
}

function extraKeys(map: Y.Map<unknown> | undefined): Record<string, unknown> {
  const extras: Record<string, unknown> = {};
  if (!map) return extras;
  map.forEach((value, key) => {
    if (KNOWN_KEYS.has(key) || value instanceof Y.AbstractType) return;
    extras[key] = value;
  });
  return extras;
}

/**
 * Converts items of the document to the portable board JSON, in `(z, id)` order. A child whose
 * frame is not included is written with world coordinates and no `p`; a connector end attached to
 * an item that is not included is written as a free end at its current world point. `by`, `ts`
 * and `up` are not part of the format.
 */
export function toPortable(doc: Y.Doc, options: ToPortableOptions): PortableBoard {
  const all = readAllItems(doc);
  const byId = indexById(all);
  const chosen = selectedIds(all, options.ids, options.mode);
  const itemsMap = getItems(doc);
  const items: PortableItem[] = [];
  for (const item of all) {
    if (!chosen.has(item.id)) continue;
    const [gx, gy, w, h, r, parent] = item.g;
    let x = gx;
    let y = gy;
    let p: string | null = parent;
    if (parent !== null && !chosen.has(parent)) {
      const world = resolveWorldRect(byId, item.id);
      if (world) {
        x = world.x;
        y = world.y;
      }
      p = null;
    }
    const map = itemsMap.get(item.id);
    const tx = map?.get('tx');
    const out: PortableItem = {
      ...extraKeys(map),
      id: item.id,
      t: item.t,
      x,
      y,
      w,
      h,
      r,
      z: item.z,
      s: item.s,
      d: item.d,
      text: tx instanceof Y.XmlFragment ? fragmentToMarkdown(tx) : '',
    };
    if (p !== null) out.p = p;
    if (item.lock) out.lock = true;
    if (item.pr !== null) out.pr = item.pr;
    if (item.c) {
      if (item.t === 'connector') {
        const cMap = map?.get('c');
        const lb: unknown = cMap instanceof Y.Map ? cMap.get('lb') : undefined;
        const label = lb instanceof Y.XmlFragment ? fragmentToMarkdown(lb) : '';
        out.c = connectorForPayload(item, label, chosen, byId);
      } else {
        out.c = item.c;
      }
    }
    items.push(out);
  }
  return { format: PORTABLE_FORMAT, version: PORTABLE_VERSION, items };
}
