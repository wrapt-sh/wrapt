import { describe, expect, it } from 'vitest';
import { pruneSnapshots, rebucket } from './buckets';
import type { GroupedPage, TaskSummary } from '../types';
const row = (
  n: number,
  status: TaskSummary['status'] = 'todo',
  fields: Partial<TaskSummary> = {},
): TaskSummary => ({
  id: `id-${String(n)}`,
  key: `T-${String(n)}`,
  version: 1,
  title: `Task ${String(n)}`,
  status,
  priority: 'none',
  visibility: 'org',
  assignee_id: null,
  type: 'dev',
  labels: [],
  due_date: null,
  parent: null,
  rank: `a${String(n)}`,
  children: { total: 0, done: 0 },
  blocked: false,
  updated_at: '2026-10-24T12:00:00Z',
  ...fields,
});
const group = (key: string, items: TaskSummary[], count = items.length) => ({
  key,
  items,
  count,
  next_cursor: null,
});
describe('re-bucketing derived rows (A5, D9)', () => {
  it('adjusts label counts when a task is loaded through only one of its groups', () => {
    const alpha = { id: 'alpha', name: 'alpha', color: '' };
    const beta = { id: 'beta', name: 'Beta', color: '' };
    const a = row(1, 'todo', { labels: [alpha, beta] });
    const b = row(2, 'todo', { labels: [alpha] });
    const pages = [{ groups: [group('alpha', [b], 10), group('Beta', [a], 20)] }];
    expect(
      rebucket({ pages, group: 'labels', order: 'manual' }).map((bucket) => bucket.count),
    ).toEqual([10, 20]);
    const changed = { ...a, labels: [beta] };
    expect(
      rebucket({ pages, rows: [changed, b], group: 'labels', order: 'manual' }).map(
        (bucket) => bucket.count,
      ),
    ).toEqual([9, 20]);
    expect(
      rebucket({ pages, rows: [b], group: 'labels', order: 'manual' }).map(
        (bucket) => bucket.count,
      ),
    ).toEqual([9, 19]);
    const pruned = pruneSnapshots(pages, new Set([b.key]), 'labels') as GroupedPage[];
    expect(pruned[0]?.groups.map((g) => g.count)).toEqual([9, 19]);
  });
  it('retains each label occurrence across page chains and adjusts membership counts once', () => {
    const [alpha, beta, zulu] = ['alpha', 'Beta', 'Zulu'].map((name) => ({
      id: name,
      name,
      color: '',
    }));
    if (!alpha || !beta || !zulu) throw new Error('Missing label fixtures');
    const a = row(1, 'todo', { labels: [alpha, beta] });
    const b = row(2, 'todo', { labels: [beta] });
    const pages = [{ groups: [group('alpha', [a], 10), group('Beta', [b, a], 20)] }];
    const chains = new Map([
      ['Beta', [{ groups: [group('Beta', [b, a], 20)] }, { groups: [group('Beta', [a], 20)] }]],
    ]);
    const result = rebucket({ pages, chains, group: 'labels', order: 'created_at' });
    expect(result.map((b) => [b.key, b.count, b.items.map((r) => r.key)])).toEqual([
      ['alpha', 10, ['T-1']],
      ['Beta', 20, ['T-2', 'T-1']],
    ]);
    const moved = { ...a, labels: [beta, zulu] };
    expect(
      rebucket({ pages, chains, rows: [moved, b], group: 'labels', order: 'manual' }).map((b) => [
        b.key,
        b.count,
        b.items.map((r) => r.key),
      ]),
    ).toEqual([
      ['alpha', 9, []],
      ['Beta', 20, ['T-2', 'T-1']],
      ['Zulu', 1, ['T-1']],
    ]);
    expect(
      rebucket({ pages, rows: [b], group: 'labels', order: 'manual' }).map((b) => b.count),
    ).toEqual([9, 19]);
  });
  it('orders due buckets, parent numbers and unlabelled rows with null last', () => {
    const a = row(1, 'todo', { parent: 'T-10', due_date: '2026-10-23' });
    const b = row(2, 'done', { parent: 'T-2', due_date: '2026-10-23' });
    const c = row(3);
    const pages = [{ items: [a, b, c], next_cursor: null }];
    expect(rebucket({ pages, group: 'parent', order: 'manual' }).map((b) => b.key)).toEqual([
      'T-2',
      'T-10',
      null,
    ]);
    expect(rebucket({ pages, group: 'labels', order: 'manual' })).toMatchObject([
      { key: null, count: 3 },
    ]);
    expect(
      rebucket({
        pages,
        group: 'due',
        order: 'manual',
        now: new Date('2026-10-24T12:00:00Z'),
        zone: 'UTC',
      }).map((b) => b.key),
    ).toEqual(['overdue', 'earlier', null]);
  });
  it('drops snapshot rows missing from the current cache and decrements their origin count', () => {
    const a = row(1);
    const b = row(2);
    expect(
      rebucket({
        pages: [{ groups: [group('todo', [a, b], 10)] }],
        rows: [b],
        group: 'status',
        order: 'manual',
      }),
    ).toEqual([{ key: 'todo', count: 9, items: [b] }]);
  });

  it('purges a removed row once across chain snapshots and retains the adjusted count', () => {
    const a = row(1);
    const b = row(2);
    const c = row(3);
    const first = { groups: [group('todo', [b, a], 10)] };
    const pages = [first, { groups: [group('todo', [c, a], 10)] }];
    const current = new Set([b.key, c.key]);
    const kept = pruneSnapshots(pages, current) as GroupedPage[];
    expect(kept.map((page) => page.groups[0])).toEqual([
      group('todo', [b], 9),
      group('todo', [c], 9),
    ]);
    expect(pruneSnapshots(kept, current)).toBe(kept);
    expect(
      rebucket({
        pages: [first],
        chains: new Map([['todo', kept]]),
        rows: [a, b, c],
        group: 'status',
        order: 'created_at',
      }),
    ).toEqual([{ key: 'todo', count: 9, items: [b, c] }]);
    expect(pages[0]?.groups[0]?.items).toEqual([b, a]);
  });

  it('orders instants with different fractional precision and equivalent offsets', () => {
    const a = row(1, 'todo', { updated_at: '2026-10-24T12:00:00.000001Z' });
    const b = row(2, 'in_progress', { updated_at: '2026-10-24T14:00:00+02:00' });
    const c = row(3, 'in_progress', { updated_at: '2026-10-24T12:00:00.000002Z' });
    const result = rebucket({
      pages: [{ groups: [group('todo', [a]), group('in_progress', [c, b])] }],
      rows: [{ ...a, status: 'in_progress' }, c, b],
      group: 'status',
      order: 'updated_at',
    });
    expect(result[1]?.items.map((r) => r.key)).toEqual(['T-3', 'T-1', 'T-2']);
  });
  it('normalizes a cleared nullable field from an RFC 7386 overlay to the null group', () => {
    const a = row(1, 'todo', { assignee_id: 'maya' });
    const cleared = { ...a };
    Reflect.deleteProperty(cleared, 'assignee_id');
    const result = rebucket({
      pages: [{ groups: [group('maya', [a])] }],
      rows: [cleared],
      group: 'assignee',
      order: 'manual',
    });
    expect(result.find((bucket) => bucket.key === null)).toMatchObject({
      count: 1,
      items: [cleared],
    });
  });
  it('moves a patched row immediately, adjusts counts and agrees with the later refetch', () => {
    const a = row(1);
    const b = row(2, 'in_progress');
    const moved = { ...a, status: 'in_progress' } as TaskSummary;
    const before: GroupedPage = { groups: [group('todo', [a], 10), group('in_progress', [b], 20)] };
    const result = rebucket({
      pages: [before],
      rows: [moved, b],
      group: 'status',
      order: 'manual',
    });
    expect(result.map((b) => [b.key, b.count, b.items.map((r) => r.key)])).toEqual([
      ['todo', 9, []],
      ['in_progress', 21, ['T-1', 'T-2']],
    ]);
    const refetched = { groups: [group('todo', [], 9), group('in_progress', [moved, b], 21)] };
    expect(rebucket({ pages: [refetched], group: 'status', order: 'manual' })).toEqual(result);
  });
  it('preserves server page order for summary-only created_at and inserts moved rows at the top', () => {
    const a = row(8);
    const b = row(2);
    const c = row(5, 'in_progress');
    const pages = [
      { groups: [group('todo', [a], 2), group('in_progress', [c])] },
      { groups: [group('todo', [b], 2)] },
    ];
    expect(
      rebucket({ pages, group: 'status', order: 'created_at' })[0]?.items.map((r) => r.key),
    ).toEqual(['T-8', 'T-2']);
    const result = rebucket({
      pages,
      rows: [a, { ...b, status: 'in_progress' }, c],
      group: 'status',
      order: 'created_at',
    });
    expect(result[1]?.items.map((r) => r.key)).toEqual(['T-2', 'T-5']);
  });
  it('places moved rows by urgency then rank, and changed sort fields by their current keys', () => {
    const a = row(1, 'todo', { priority: 'high' });
    const urgent = row(2, 'in_progress', { priority: 'urgent' });
    const low = row(3, 'in_progress', { priority: 'low' });
    const pages = [{ groups: [group('todo', [a]), group('in_progress', [urgent, low])] }];
    expect(
      rebucket({
        pages,
        rows: [{ ...a, status: 'in_progress' }, urgent, low],
        group: 'status',
        order: 'priority',
      })[1]?.items.map((r) => r.key),
    ).toEqual(['T-2', 'T-1', 'T-3']);
    expect(
      rebucket({
        pages,
        rows: [a, urgent, { ...low, priority: 'urgent', rank: 'a0' }],
        group: 'status',
        order: 'priority',
      })[1]?.items.map((r) => r.key),
    ).toEqual(['T-3', 'T-2']);
  });
  it('uses only an expanded group’s page chain and de-duplicates rows by key', () => {
    const a = row(1);
    const b = row(2);
    const c = row(3);
    const pages = [{ groups: [group('todo', [a, b], 3)] }];
    const chains = new Map([
      ['todo', [{ groups: [group('todo', [c, a], 3)] }, { groups: [group('todo', [b, a], 3)] }]],
    ]);
    expect(
      rebucket({ pages, chains, group: 'status', order: 'created_at' })[0]?.items.map((r) => r.key),
    ).toEqual(['T-3', 'T-1', 'T-2']);
  });
  it.each(['manual', 'due', 'updated_at', 'title'])(
    'orders moved rows for %s without sorting unchanged server rows',
    (order) => {
      const a = row(1, 'todo', {
        title: 'B',
        due_date: '2026-10-25',
        updated_at: '2026-10-25T00:00:00Z',
      });
      const b = row(2, 'in_progress', {
        title: 'A',
        due_date: '2026-10-24',
        updated_at: '2026-10-26T00:00:00Z',
      });
      const c = row(3, 'in_progress', {
        title: 'C',
        due_date: null,
        updated_at: '2026-10-24T00:00:00Z',
      });
      const result = rebucket({
        pages: [{ groups: [group('todo', [a]), group('in_progress', [b, c])] }],
        rows: [{ ...a, status: 'in_progress' }, b, c],
        group: 'status',
        order,
      });
      expect(result[1]?.items.map((r) => r.key)).toEqual(
        order === 'manual' ? ['T-1', 'T-2', 'T-3'] : ['T-2', 'T-1', 'T-3'],
      );
    },
  );
  it('groups by assignee, priority, type and none from current values', () => {
    const a = row(1);
    const b = row(2, 'todo', { assignee_id: 'maya', type: 'ab', priority: 'high' });
    for (const name of ['assignee', 'priority', 'type', 'none']) {
      const result = rebucket({
        pages: [{ items: [a, b], next_cursor: null }],
        group: name,
        order: 'created_at',
      });
      expect(result.flatMap((b) => b.items)).toHaveLength(2);
      expect(result).toHaveLength(name === 'none' ? 1 : 2);
    }
  });
});
