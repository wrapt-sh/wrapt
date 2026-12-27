import * as Y from 'yjs';
import { LOCAL_ORIGIN, getItems } from './doc.ts';
import { resolveConnectorItem } from '../router/connector.ts';
import type { WorldRect } from './items.ts';
import { indexById, readAllItems, resolveWorldRect } from './items.ts';
import type { BoardItem, Side } from './types.ts';
import { isAttachedEndpoint, parseEndpoint } from './types.ts';

export { anchorPoint } from './anchor-point.ts';
export type { Point } from './anchor-point.ts';

export interface DeleteOptions {
  /** What happens to the children of a deleted frame. */
  frameChildren: 'keep' | 'delete';
}

function worldRectOrThrow(items: ReadonlyMap<string, BoardItem>, id: string): WorldRect {
  const rect = resolveWorldRect(items, id);
  if (!rect) throw new Error(`Missing item ${id}`);
  return rect;
}

/**
 * Deletes items in ONE transaction. Every connector end attached to a deleted item becomes a free
 * `{x, y}` at the point it occupied, keeping the old attachment as `was: {i, s, o}`, so undo
 * restores the item and its attachments together. Children of a deleted frame are kept (their
 * coordinates become world coordinates, `p = null`) or deleted with it, per `opts.frameChildren`.
 * Returns the ids that were removed.
 */
export function deleteItems(
  doc: Y.Doc,
  ids: readonly string[],
  opts: DeleteOptions,
  origin: unknown = LOCAL_ORIGIN,
): string[] {
  const all = readAllItems(doc);
  const byId = indexById(all);
  const doomed = new Set<string>();
  for (const id of ids) if (byId.has(id)) doomed.add(id);
  const keptChildren: BoardItem[] = [];
  for (const id of [...doomed]) {
    if (byId.get(id)?.t !== 'frame') continue;
    for (const child of all) {
      if (child.g[5] !== id || doomed.has(child.id)) continue;
      if (opts.frameChildren === 'delete') doomed.add(child.id);
      else keptChildren.push(child);
    }
  }
  if (doomed.size === 0) return [];
  const itemsMap = getItems(doc);
  // Resolve every world rect before anything is written (frame rects must be the old ones).
  const keptWorld = keptChildren
    .filter((child) => !doomed.has(child.id))
    .map((child) => ({ id: child.id, rect: worldRectOrThrow(byId, child.id) }));
  // Capture the points the router draws now (old geometry), before anything is written.
  const captured = new Map<string, NonNullable<ReturnType<typeof resolveConnectorItem>>>();
  for (const connector of all) {
    if (connector.t !== 'connector' || doomed.has(connector.id)) continue;
    const resolved = resolveConnectorItem(connector, byId);
    if (resolved) captured.set(connector.id, resolved);
  }
  doc.transact(() => {
    for (const connector of all) {
      if (connector.t !== 'connector' || doomed.has(connector.id) || !connector.c) continue;
      const cMap = itemsMap.get(connector.id)?.get('c');
      if (!(cMap instanceof Y.Map)) continue;
      const a = parseEndpoint(connector.c['a']);
      const b = parseEndpoint(connector.c['b']);
      const resolved = captured.get(connector.id);
      for (const [key, end, point] of [
        ['a', a, resolved?.start.point],
        ['b', b, resolved?.end.point],
      ] as const) {
        if (!end || !isAttachedEndpoint(end) || !point || !doomed.has(end.i)) continue;
        cMap.set(key, { x: point.x, y: point.y, was: { i: end.i, s: end.s, o: end.o } });
      }
    }
    for (const { id, rect } of keptWorld) {
      itemsMap.get(id)?.set('g', [rect.x, rect.y, rect.w, rect.h, rect.r, null]);
    }
    for (const id of doomed) itemsMap.delete(id);
  }, origin);
  return [...doomed];
}

export interface WasRepair {
  cMap: Y.Map<unknown>;
  key: 'a' | 'b';
  value: { i: string; s: Side; o: number; pt: [number, number] };
}

/** Free connector ends whose `was` item exists again, in a deterministic (id, a, b) order. */
export function findWasRepairs(doc: Y.Doc): WasRepair[] {
  const itemsMap = getItems(doc);
  const repairs: WasRepair[] = [];
  for (const id of [...itemsMap.keys()].sort()) {
    const cMap = itemsMap.get(id)?.get('c');
    if (!(cMap instanceof Y.Map)) continue;
    for (const key of ['a', 'b'] as const) {
      const end = parseEndpoint(cMap.get(key));
      if (!end || isAttachedEndpoint(end) || !end.was || !itemsMap.has(end.was.i)) continue;
      repairs.push({
        cMap: cMap as Y.Map<unknown>,
        key,
        value: { i: end.was.i, s: end.was.s, o: end.was.o, pt: [end.x, end.y] },
      });
    }
  }
  return repairs;
}

/** Writes the repairs found by `findWasRepairs`; the captured point becomes the `pt` hint. */
export function applyWasRepairs(repairs: readonly WasRepair[]): void {
  for (const repair of repairs) repair.cMap.set(repair.key, repair.value);
}

/**
 * Re-attaches every free connector end whose `was` item exists again. Returns true when something
 * was written; writes nothing, not even an empty transaction, when there is nothing to restore.
 */
export function restoreWasEndpoints(doc: Y.Doc, origin: unknown = LOCAL_ORIGIN): boolean {
  const repairs = findWasRepairs(doc);
  if (repairs.length === 0) return false;
  doc.transact(() => {
    applyWasRepairs(repairs);
  }, origin);
  return true;
}
