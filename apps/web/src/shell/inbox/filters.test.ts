import { describe, expect, it } from 'vitest';
import type { InboxItem } from './api';
import {
  applyFilters,
  defaultFilters,
  filtersFromQuery,
  filtersFromSearch,
  filtersToQuery,
  filtersToSearch,
} from './filters';

describe('Inbox filters @SHL-FR-57', () => {
  it('round trips URL and QueryRequest with defaults stripped and invalid values dropped', () => {
    const model = filtersFromSearch(
      new URLSearchParams(
        'unread=1&class=mention,bogus,assignment,mention&severity=bad,warn,no&module=comments,tasks,Bad',
      ),
    );
    expect(model).toEqual({
      unread: true,
      classes: ['mention', 'assignment'],
      severities: ['bad', 'warn'],
      modules: ['comments', 'tasks'],
    });
    expect(filtersFromSearch(filtersToSearch(model))).toEqual(model);
    expect(filtersFromSearch({ unread: 1 }).unread).toBe(true);
    expect(filtersToSearch(defaultFilters())).toEqual({});
    expect(filtersToQuery(defaultFilters())).toEqual({});
    expect(filtersToQuery(model)).toEqual({
      filter: {
        and: [
          { field: 'seen_at', op: 'is_null' },
          { field: 'class', op: 'in', value: ['mention', 'assignment'] },
          { field: 'severity', op: 'in', value: ['bad', 'warn'] },
          { field: 'module', op: 'in', value: ['comments', 'tasks'] },
        ],
      },
    });
    expect(filtersFromQuery(filtersToQuery(model))).toEqual({ model, unknown: false });
    expect(
      filtersFromSearch({ unread: true, class: 7, severity: 'bad,no', module: '../x' }),
    ).toEqual({ unread: false, classes: [], severities: ['bad'], modules: [] });
  });

  it('reports unknown or lossy conditions without treating OR as AND', () => {
    const parsed = filtersFromQuery({
      text: 'search',
      filter: {
        and: [
          { field: 'class', op: 'in', value: ['mention'] },
          { or: [{ field: 'severity', op: 'eq', value: 'bad' }] },
          { field: 'unrecognised', op: 'eq', value: 1 },
        ],
      },
    });
    expect(parsed).toEqual({ model: { ...defaultFilters(), classes: ['mention'] }, unknown: true });
    expect(
      filtersFromQuery({ filter: { field: 'class', op: 'in', value: ['mention', 'bogus'] } })
        .unknown,
    ).toBe(true);
    expect(filtersFromQuery({ sort: [{ field: 'created_at' }] }).unknown).toBe(true);
  });

  it('matches loaded rows by unread, class, severity and the type id module prefix', () => {
    const rows = [
      { id: 'a', seen_at: null, class: 'mention', severity: 'bad', type_id: 'comments.mention' },
      {
        id: 'b',
        seen_at: '2026-10-24T09:00:00Z',
        class: 'mention',
        severity: 'bad',
        type_id: 'comments.reply',
      },
      {
        id: 'c',
        seen_at: null,
        class: 'assignment',
        severity: 'warn',
        type_id: 'tasks.assigned',
      },
    ] as InboxItem[];
    expect(
      applyFilters(rows, {
        unread: true,
        classes: ['mention'],
        severities: ['bad'],
        modules: ['comments'],
      }).map((i) => i.id),
    ).toEqual(['a']);
    expect(applyFilters(rows, defaultFilters())).toEqual(rows);
  });
});
