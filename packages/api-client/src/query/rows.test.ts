import { describe, expect, it } from 'vitest';
import { listRows, removeRow, replaceRow, rowRef, type EntityPayload } from './rows.ts';

const row = (ref: string, version: number, title = ref): EntityPayload & { title: string } => ({
  ref,
  id: `id-${ref}`,
  version,
  updated_at: '2026-10-23T10:00:00Z',
  title,
});

describe('rowRef', () => {
  it('reads ref, then key', () => {
    expect(rowRef({ ref: 'T-1' })).toBe('T-1');
    expect(rowRef({ key: 'T-2' })).toBe('T-2');
    expect(rowRef({ id: 'x' })).toBeUndefined();
    expect(rowRef(null)).toBeUndefined();
    expect(rowRef('T-1')).toBeUndefined();
  });
});

describe('replaceRow', () => {
  it('replaces in { items } by ref', () => {
    const data = { items: [row('T-1', 1), row('T-2', 1)], next_cursor: null };
    const next = replaceRow(data, 'T-2', row('T-2', 2, 'new'));
    expect(next.items[1]).toMatchObject({ version: 2, title: 'new' });
    expect(next.items[0]).toBe(data.items[0]);
    expect(next.next_cursor).toBeNull();
    expect(data.items[1]?.version).toBe(1);
  });

  it('replaces by key', () => {
    const data = { items: [{ key: 'T-1', n: 1 }] };
    expect(replaceRow(data, 'T-1', { key: 'T-1', n: 2 }).items[0]).toEqual({ key: 'T-1', n: 2 });
  });

  it('accepts an updater', () => {
    const data = { items: [row('T-1', 1)] };
    const next = replaceRow<typeof data, ReturnType<typeof row>>(data, 'T-1', (r) => ({
      ...r,
      title: 'x',
    }));
    expect(next.items[0]?.title).toBe('x');
  });

  it('replaces in infinite pages', () => {
    const data = {
      pages: [{ items: [row('T-1', 1)] }, { items: [row('T-2', 1)] }],
      pageParams: [0, 1],
    };
    const next = replaceRow(data, 'T-2', row('T-2', 5));
    expect(next.pages[1]?.items[0]?.version).toBe(5);
    expect(next.pages[0]).toBe(data.pages[0]);
    expect(next.pageParams).toEqual([0, 1]);
  });

  it('returns the same object when the ref is absent or the data has another shape', () => {
    const data = { items: [row('T-1', 1)] };
    expect(replaceRow(data, 'T-9', row('T-9', 1))).toBe(data);
    const none: unknown = replaceRow<unknown>(undefined, 'T-1', row('T-1', 1));
    expect(none).toBeUndefined();
    const odd = { foo: 1 };
    expect(replaceRow(odd, 'T-1', row('T-1', 1))).toBe(odd);
  });
});

describe('removeRow', () => {
  it('removes from { items }', () => {
    const data = { items: [row('T-1', 1), row('T-2', 1)] };
    expect(removeRow(data, 'T-1').items.map(rowRef)).toEqual(['T-2']);
  });
  it('removes from infinite pages', () => {
    const data = { pages: [{ items: [row('T-1', 1)] }, { items: [row('T-2', 1)] }] };
    const next = removeRow(data, 'T-1');
    expect(next.pages[0]?.items).toEqual([]);
    expect(next.pages[1]).toBe(data.pages[1]);
  });
  it('returns the same object when nothing matches', () => {
    const data = { items: [row('T-1', 1)] };
    expect(removeRow(data, 'T-9')).toBe(data);
  });
});

describe('listRows', () => {
  it('flattens both shapes', () => {
    expect(listRows({ items: [1, 2] })).toEqual([1, 2]);
    expect(listRows({ pages: [{ items: [1] }, { items: [2] }] })).toEqual([1, 2]);
    expect(listRows(undefined)).toEqual([]);
    expect(listRows({ x: 1 })).toEqual([]);
  });
});

describe('grouped pages (WK1 A2)', () => {
  const grouped = () => ({
    groups: [
      { key: 'todo', count: 4, items: [row('T-1', 1)], next_cursor: 'next' },
      { key: 'done', count: 1, items: [row('T-2', 1)], next_cursor: null },
    ],
  });

  it('lists, replaces and removes rows in groups without changing counts or cursors', () => {
    const data = grouped();
    expect(listRows(data).map(rowRef)).toEqual(['T-1', 'T-2']);
    const next = replaceRow(data, 'T-1', row('T-1', 2));
    expect(next.groups[0]).toMatchObject({
      count: 4,
      next_cursor: 'next',
      items: [{ version: 2 }],
    });
    expect(next.groups[1]).toBe(data.groups[1]);
    expect(data.groups[0]?.items[0]?.version).toBe(1);
    const removed = removeRow(data, 'T-2');
    expect(removed.groups[0]).toBe(data.groups[0]);
    expect(removed.groups[1]).toMatchObject({ count: 1, items: [] });
  });

  it('handles grouped infinite pages and preserves untouched shapes and pages', () => {
    const data = { pages: [grouped(), grouped()], pageParams: [null, 'next'] };
    expect(listRows(data)).toHaveLength(4);
    expect(
      listRows(replaceRow(data, 'T-2', row('T-2', 3))).filter((r) => rowRef(r) === 'T-2'),
    ).toEqual([row('T-2', 3), row('T-2', 3)]);
    expect(listRows(removeRow(data, 'T-1')).map(rowRef)).toEqual(['T-2', 'T-2']);
    expect(replaceRow(data, 'T-9', row('T-9', 1))).toBe(data);
    expect(removeRow(data, 'T-9')).toBe(data);
    const unknown = { groups: [{ count: 2 }] };
    expect(removeRow(unknown, 'T-1')).toBe(unknown);
    expect(listRows(unknown)).toEqual([]);
  });
});
