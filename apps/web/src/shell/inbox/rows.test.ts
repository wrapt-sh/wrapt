import { describe, expect, it } from 'vitest';
import type { InboxItem } from './api';
import {
  itemCount,
  rowKey,
  rowsForTab,
  targetsFor,
  groupLabel,
  foldedLabel,
  overflowLabel,
} from './rows';

describe('Inbox rows @SHL-FR-50 @SHL-FR-53', () => {
  it('keeps group identity across representatives only in open tabs', () => {
    const item = { id: 'a', group_key: 'comments.reply:thread', group_count: 3 } as InboxItem;
    for (const tab of ['all', 'needs_action', 'mentions', 'review'] as const) {
      expect(rowKey(item, tab)).toBe('g:comments.reply:thread');
      expect(rowKey({ ...item, id: 'b' }, tab)).toBe(rowKey(item, tab));
    }
    for (const tab of ['done', 'snoozed'] as const) expect(rowKey(item, tab)).toBe('i:a');
    expect(rowKey({ ...item, group_key: null }, 'all')).toBe('i:a');
  });

  it('targets collapsed groups and individual snoozed members separately without duplicates', () => {
    const items = [
      { id: 'a', group_key: 'group', group_count: 3 },
      { id: 'b', group_key: null, group_count: 1 },
    ] as InboxItem[];
    const open = rowsForTab(items, 'all');
    expect(targetsFor([...open, ...open])).toEqual({ ids: ['b'], group_keys: ['group'] });
    expect(itemCount(open)).toBe(4);
    const snoozed = rowsForTab(
      [
        { ...required(items[0]), id: 'a' },
        { ...required(items[0]), id: 'c' },
      ],
      'snoozed',
    );
    expect(targetsFor(snoozed.slice(0, 1))).toEqual({ ids: ['a'], group_keys: [] });
    expect(itemCount(snoozed)).toBe(2);
  });

  it('labels groups, folded occurrences and overflow from its type', () => {
    const item = {
      group_count: 3,
      folded_count: 4,
      type_id: 'comments.mention',
      overflow: true,
    } as InboxItem;
    expect(groupLabel(item)).toBe('3 items');
    expect(foldedLabel(item)).toBe('+4 more');
    expect(overflowLabel(item)).toBe('4 more mentions');
    expect(overflowLabel({ ...item, type_id: 'comments.reply', folded_count: 1 })).toBe(
      '1 more reply',
    );
    expect(groupLabel({ ...item, group_count: 1 })).toBeUndefined();
    expect(foldedLabel({ ...item, folded_count: 0 })).toBeUndefined();
  });
});

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
