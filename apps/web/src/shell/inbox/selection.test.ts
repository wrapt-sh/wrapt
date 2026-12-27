import { describe, expect, it } from 'vitest';
import type { InboxItem } from './api';
import { rowsForTab } from './rows';
import { toggle, selectRange, selectAll, dropMissing, checkCap, doneBlocked } from './selection';

describe('Inbox selection @SHL-FR-53', () => {
  const rows = rowsForTab(
    ['a', 'b', 'c', 'd'].map((id) => ({ id, group_count: 1, done_allowed: true }) as InboxItem),
    'all',
  );
  it('toggles immutably, selects ranges in either direction and all given rows', () => {
    const original = new Set<string>();
    const selected = toggle(original, 'i:a');
    expect([...original]).toEqual([]);
    expect([...selected]).toEqual(['i:a']);
    expect([...toggle(selected, 'i:a')]).toEqual([]);
    expect([...selectRange(selected, 'i:d', 'i:b', rows)]).toEqual(['i:a', 'i:b', 'i:c', 'i:d']);
    expect([...selectRange(original, undefined, 'i:c', rows)]).toEqual(['i:c']);
    expect([...selectAll(rows.slice(1, 3))]).toEqual(['i:b', 'i:c']);
  });
  it('drops vanished keys while preserving group selection for a new representative', () => {
    const selected = new Set(['g:thread', 'i:old']);
    expect([
      ...dropMissing(
        selected,
        rowsForTab([{ id: 'new', group_key: 'thread' } as InboxItem], 'all'),
      ),
    ]).toEqual(['g:thread']);
  });
  it('counts group members for the 200 cap and blocks Done except for overflow', () => {
    const group = rowsForTab(
      [{ id: 'a', group_key: 'thread', group_count: 200, done_allowed: false } as InboxItem],
      'all',
    );
    expect(checkCap(group)).toEqual({ ok: true });
    expect(checkCap([...group, required(rows[0])])).toEqual({
      ok: false,
      message: 'Select at most 200 items',
    });
    expect(doneBlocked(group)).toContain('ends');
    expect(
      doneBlocked([
        { ...required(group[0]), item: { ...required(group[0]).item, overflow: true } },
      ]),
    ).toBeUndefined();
  });
});

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
