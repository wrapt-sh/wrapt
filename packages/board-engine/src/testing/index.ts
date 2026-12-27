import * as Y from 'yjs';
import type { AddItemSpec } from '../model/items.ts';
import { getItems } from '../model/doc.ts';
import type { Rng } from '../model/ids.ts';

/** A seeded PRNG (mulberry32): the same seed always gives the same sequence in [0, 1). */
export function createRng(seed: number): Rng {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function stateKey(doc: Y.Doc): string {
  return Y.encodeStateVector(doc).join(',');
}

/**
 * Syncs the documents by exchanging updates (each pair, both directions, with the full delete set)
 * until no document changes. Updates are applied with the origin `'sync'`.
 */
export function connectPeers(...docs: Y.Doc[]): void {
  for (let round = 0; round < 10; round += 1) {
    const before = docs.map(stateKey).join('|');
    for (const target of docs) {
      for (const source of docs) {
        if (source === target) continue;
        Y.applyUpdate(target, Y.encodeStateAsUpdate(source, Y.encodeStateVector(target)), 'sync');
      }
    }
    // Two rounds always suffice for every pair to see everything; stop once a round was quiet.
    if (round >= 1 && docs.map(stateKey).join('|') === before) return;
  }
}

/** Deep JSON of the items map (nested maps and fragments included), for comparing replicas. */
export function itemsJSON(doc: Y.Doc): unknown {
  return getItems(doc).toJSON();
}

let fixtureCounter = 0;

/** A board item spec with defaults: a 100 x 100 sticky at the origin, rank `a0`. */
export function makeItem(overrides: Partial<AddItemSpec> = {}): AddItemSpec {
  fixtureCounter += 1;
  return {
    id: `fx${fixtureCounter.toString().padStart(10, '0')}`,
    t: 'sticky',
    g: [0, 0, 100, 100, 0, null],
    z: 'a0',
    by: 'user:00000000-0000-7000-8000-000000000001',
    ts: 1_700_000_000_000,
    ...overrides,
  };
}

export * from './recording-context.ts';
