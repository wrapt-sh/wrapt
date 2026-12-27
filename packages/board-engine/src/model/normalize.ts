import * as Y from 'yjs';
import { NORMALIZER_ORIGIN, getItems } from './doc.ts';
import { applyWasRepairs, findWasRepairs } from './delete.ts';
import { isAttachedEndpoint, parseEndpoint, parseGeometry } from './types.ts';

/**
 * The deterministic repairs of ADR-0101 section 2, computed from the merged document only and
 * written with the system origin in one transaction. Idempotent: a repaired board is left alone.
 *
 * 1. A connector end attached to a missing item becomes a free end at its `pt` hint (or at 0,0
 *    without one); the old attachment is kept as `was`.
 * 2. A child whose parent frame is missing becomes a root item: `g[5] = null`, numbers kept.
 * 3. A free end whose `was` item exists again is attached again.
 *
 * Returns true when anything was written.
 */
export function normalizeBoard(doc: Y.Doc): boolean {
  const itemsMap = getItems(doc);
  const wasRepairs = findWasRepairs(doc);
  const orphans: { item: Y.Map<unknown>; g: [number, number, number, number, number, null] }[] = [];
  const danglers: { cMap: Y.Map<unknown>; key: 'a' | 'b'; value: Record<string, unknown> }[] = [];
  for (const id of [...itemsMap.keys()].sort()) {
    const item = itemsMap.get(id);
    if (!item) continue;
    const g = parseGeometry(item.get('g'));
    if (g && g[5] !== null && !itemsMap.has(g[5])) {
      orphans.push({ item, g: [g[0], g[1], g[2], g[3], g[4], null] });
    }
    const cMap = item.get('c');
    if (!(cMap instanceof Y.Map)) continue;
    for (const key of ['a', 'b'] as const) {
      const end = parseEndpoint(cMap.get(key));
      if (!end || !isAttachedEndpoint(end) || itemsMap.has(end.i)) continue;
      const [x, y] = end.pt ?? [0, 0];
      danglers.push({
        cMap: cMap as Y.Map<unknown>,
        key,
        value: { x, y, was: { i: end.i, s: end.s, o: end.o } },
      });
    }
  }
  if (wasRepairs.length > 0 || orphans.length > 0 || danglers.length > 0) {
    doc.transact(() => {
      applyWasRepairs(wasRepairs);
      for (const dangler of danglers) dangler.cMap.set(dangler.key, dangler.value);
      for (const orphan of orphans) orphan.item.set('g', orphan.g);
    }, NORMALIZER_ORIGIN);
    return true;
  }
  return false;
}
