import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { createBoardDoc, getItems } from '../model/doc.ts';
import { addItem, setGeometry, setStyle } from '../model/items.ts';
import { compareRank } from '../model/rank.ts';
import { getPlainText, setPlainText } from '../model/text.ts';
import type { BoardItem } from '../model/types.ts';
import { makeItem } from '../testing/index.ts';
import { PATCH_SORT_LIMIT, changedItemIds, patchSnapshot } from './snapshot.ts';
import type { Snapshot } from './snapshot.ts';

function item(id: string, z: string, extra: Partial<BoardItem> = {}): BoardItem {
  return {
    id,
    t: 'sticky',
    g: [0, 0, 100, 100, 0, null],
    z,
    lock: false,
    s: {},
    d: {},
    c: null,
    by: 'user:00000000-0000-7000-8000-000000000001',
    ts: 1,
    up: 1,
    pr: null,
    text: '',
    ...extra,
  };
}

function snapshotOf(items: readonly BoardItem[]): Snapshot {
  const list = [...items].sort(compareRank);
  return { list, byId: new Map(list.map((entry) => [entry.id, entry])) };
}

function expectConsistent(snapshot: Snapshot, expected: readonly BoardItem[]): void {
  const sorted = [...expected].sort(compareRank);
  expect(snapshot.list).toEqual(sorted);
  expect([...snapshot.byId]).toEqual(sorted.map((entry) => [entry.id, entry]));
}

function idsChangedBy(doc: Y.Doc, change: () => void): Set<string> {
  const itemsMap = getItems(doc);
  let result = new Set<string>();
  const handler = (events: Y.YEvent<Y.AbstractType<unknown>>[]): void => {
    result = changedItemIds(events, itemsMap);
  };
  itemsMap.observeDeep(handler);
  try {
    change();
  } finally {
    itemsMap.unobserveDeep(handler);
  }
  return result;
}

describe('changedItemIds', () => {
  it('names added, changed and deleted items', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'one000000001', text: 'a' }));
    addItem(doc, makeItem({ id: 'two000000002' }));
    expect(idsChangedBy(doc, () => addItem(doc, makeItem({ id: 'new000000003' })))).toEqual(
      new Set(['new000000003']),
    );
    expect(
      idsChangedBy(doc, () => setGeometry(doc, 'one000000001', [1, 2, 3, 4, 0, null])),
    ).toEqual(new Set(['one000000001']));
    expect(idsChangedBy(doc, () => setStyle(doc, 'two000000002', { fill: 'x' }))).toEqual(
      new Set(['two000000002']),
    );
    expect(
      idsChangedBy(doc, () => {
        getItems(doc).delete('two000000002');
      }),
    ).toEqual(new Set(['two000000002']));
  });

  it('counts a text fragment edit and a connector label edit', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'one000000001', text: 'a' }));
    addItem(
      doc,
      makeItem({
        id: 'link00000001',
        t: 'connector',
        c: { a: { x: 0, y: 0 }, b: { x: 5, y: 5 } },
      }),
    );
    const tx = getItems(doc).get('one000000001')?.get('tx');
    expect(tx instanceof Y.XmlFragment).toBe(true);
    if (!(tx instanceof Y.XmlFragment)) return;
    expect(
      idsChangedBy(doc, () => {
        setPlainText(tx, 'changed');
      }),
    ).toEqual(new Set(['one000000001']));
    expect(getPlainText(tx)).toBe('changed');
    const cMap = getItems(doc).get('link00000001')?.get('c');
    expect(cMap instanceof Y.Map).toBe(true);
    if (!(cMap instanceof Y.Map)) return;
    const label = new Y.XmlFragment();
    expect(
      idsChangedBy(doc, () => {
        doc.transact(() => {
          cMap.set('lb', label);
        });
      }),
    ).toEqual(new Set(['link00000001']));
    expect(
      idsChangedBy(doc, () => {
        setPlainText(label, 'label');
      }),
    ).toEqual(new Set(['link00000001']));
  });
});

describe('patchSnapshot', () => {
  const base = (): BoardItem[] => [
    item('aaa000000001', 'a1'),
    item('bbb000000002', 'a2'),
    item('ccc000000003', 'a3'),
    item('ddd000000004', 'a4'),
  ];

  it('replaces content in place and keeps every other item the same object', () => {
    const prev = snapshotOf(base());
    const edited = item('bbb000000002', 'a2', { lock: true });
    const { snapshot, orderChanged } = patchSnapshot(prev, new Map([[edited.id, edited]]));
    expect(orderChanged).toBe(false);
    expect(snapshot).not.toBe(prev);
    expect(snapshot.list).not.toBe(prev.list);
    expect(snapshot.byId).not.toBe(prev.byId);
    expect(snapshot.byId.get('bbb000000002')).toBe(edited);
    expect(snapshot.list[1]).toBe(edited);
    for (const index of [0, 2, 3]) expect(snapshot.list[index]).toBe(prev.list[index]);
    expect([...snapshot.byId.keys()]).toEqual(prev.list.map((entry) => entry.id));
    // The previous snapshot is not mutated.
    expect(prev.list[1]?.lock).toBe(false);
  });

  it('inserts an added item and removes a deleted one at their rank positions', () => {
    const prev = snapshotOf(base());
    const added = item('eee000000005', 'a25');
    const inserted = patchSnapshot(prev, new Map([[added.id, added]]));
    expect(inserted.orderChanged).toBe(true);
    expectConsistent(inserted.snapshot, [...base(), added]);
    expect(inserted.snapshot.list[0]).toBe(prev.list[0]);

    const removed = patchSnapshot(prev, new Map([['aaa000000001', undefined]]));
    expect(removed.orderChanged).toBe(true);
    expectConsistent(removed.snapshot, base().slice(1));
    expect(removed.snapshot.byId.has('aaa000000001')).toBe(false);
  });

  it('moves an item whose rank changed', () => {
    const prev = snapshotOf(base());
    const front = item('aaa000000001', 'b0');
    const { snapshot, orderChanged } = patchSnapshot(prev, new Map([[front.id, front]]));
    expect(orderChanged).toBe(true);
    expect(snapshot.list.map((entry) => entry.id)).toEqual([
      'bbb000000002',
      'ccc000000003',
      'ddd000000004',
      'aaa000000001',
    ]);
    expect([...snapshot.byId.keys()]).toEqual(snapshot.list.map((entry) => entry.id));
  });

  it('breaks rank ties by id', () => {
    const prev = snapshotOf([item('bbb000000002', 'a1'), item('ddd000000004', 'a1')]);
    const added = item('ccc000000003', 'a1');
    const { snapshot } = patchSnapshot(prev, new Map([[added.id, added]]));
    expect(snapshot.list.map((entry) => entry.id)).toEqual([
      'bbb000000002',
      'ccc000000003',
      'ddd000000004',
    ]);
  });

  it('ignores an id that is missing before and after', () => {
    const prev = snapshotOf(base());
    const { snapshot, orderChanged } = patchSnapshot(prev, new Map([['ghost0000000', undefined]]));
    expect(orderChanged).toBe(false);
    expectConsistent(snapshot, base());
    for (const entry of prev.list) expect(snapshot.byId.get(entry.id)).toBe(entry);
  });

  it('handles a mixed patch with content, rank, add and delete changes', () => {
    const prev = snapshotOf(base());
    const edited = item('ccc000000003', 'a3', { lock: true });
    const moved = item('aaa000000001', 'a5');
    const added = item('eee000000005', 'a0');
    const { snapshot, orderChanged } = patchSnapshot(
      prev,
      new Map<string, BoardItem | undefined>([
        [edited.id, edited],
        [moved.id, moved],
        [added.id, added],
        ['ddd000000004', undefined],
      ]),
    );
    expect(orderChanged).toBe(true);
    expectConsistent(snapshot, [added, item('bbb000000002', 'a2'), edited, moved]);
    expect(snapshot.byId.get('bbb000000002')).toBe(prev.byId.get('bbb000000002'));
  });

  it('sorts instead of searching above the sort limit and still keeps untouched objects', () => {
    const many: BoardItem[] = [];
    for (let index = 0; index < 200; index += 1) {
      many.push(item(`m${String(index).padStart(11, '0')}`, `a${String(index).padStart(4, '0')}`));
    }
    const prev = snapshotOf(many);
    const next = new Map<string, BoardItem | undefined>();
    const expected = new Map(many.map((entry) => [entry.id, entry]));
    for (let index = 0; index < PATCH_SORT_LIMIT + 6; index += 1) {
      const source = many[index * 2];
      if (!source) throw new Error('fixture');
      if (index % 3 === 0) {
        next.set(source.id, undefined);
        expected.delete(source.id);
      } else {
        const moved = { ...source, z: `b${String(200 - index).padStart(4, '0')}` };
        next.set(source.id, moved);
        expected.set(source.id, moved);
      }
    }
    for (let index = 0; index < 10; index += 1) {
      const added = item(
        `n${String(index).padStart(11, '0')}`,
        `a${String(index * 7).padStart(4, '0')}x`,
      );
      next.set(added.id, added);
      expected.set(added.id, added);
    }
    const { snapshot, orderChanged } = patchSnapshot(prev, next);
    expect(orderChanged).toBe(true);
    expectConsistent(snapshot, [...expected.values()]);
    for (const [id, value] of prev.byId) {
      if (!next.has(id)) expect(snapshot.byId.get(id)).toBe(value);
    }
  });
});
