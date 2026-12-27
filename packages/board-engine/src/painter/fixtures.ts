import type { BoardItem, Geometry, ItemType } from '../model/types.ts';

/** A plain board item snapshot for painter tests. */
export function paintFixture(
  id: string,
  t: ItemType,
  g: Geometry,
  extra: Partial<Pick<BoardItem, 'z' | 's' | 'd' | 'c' | 'text'>> = {},
): BoardItem {
  return {
    id,
    t,
    g,
    z: 'a0',
    lock: false,
    s: {},
    d: {},
    c: null,
    by: 'user:x',
    ts: 0,
    up: 0,
    pr: null,
    text: '',
    ...extra,
  };
}
