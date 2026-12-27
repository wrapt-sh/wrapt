import type { GroupedPage, GroupKey, TaskPage, TaskSummary } from '../types';
import { priorityRank } from '../model/priority';
import { field } from './fields';
import { safeSortForOrder } from './order';
import { DUE_BUCKETS, dueBucket } from '../model/dates';

export interface Bucket {
  key: GroupKey;
  count: number;
  items: TaskSummary[];
}
interface Snapshot {
  row: TaskSummary;
  origin: GroupKey;
}
export interface BucketInput {
  /** Server snapshots retain their page order; rows supplies authoritative current membership. */
  pages: readonly TaskPage[];
  rows?: readonly TaskSummary[];
  group: string;
  order: string;
  /** Expanded groups replace their original page rather than appending it again. */
  chains?: ReadonlyMap<GroupKey, readonly GroupedPage[]>;
  now?: Date;
  zone?: string;
}

export function groupValue(
  row: TaskSummary,
  group: string,
  now = new Date(),
  zone = 'UTC',
): GroupKey {
  switch (group) {
    case 'status':
      return row.status;
    case 'assignee':
      return row.assignee_id ?? null;
    case 'priority':
      return row.priority;
    case 'type':
      return row.type;
    case 'due':
      return dueBucket(row.due_date, row.status, now, zone);
    case 'parent':
      return row.parent ?? null;
    default:
      return null;
  }
}
export function groupValues(
  row: TaskSummary,
  group: string,
  now = new Date(),
  zone = 'UTC',
): GroupKey[] {
  return group === 'labels' || group === 'label'
    ? row.labels.length
      ? [...new Set(row.labels.map((label) => label.name))]
      : [null]
    : [groupValue(row, group, now, zone)];
}
const compare = (a: string | number, b: string | number): number => (a < b ? -1 : a > b ? 1 : 0);
/** Compare RFC 3339 instants in UTC, retaining the server's sub-millisecond precision. */
function instantKey(value: string): string {
  const utc = new Date(value).toISOString();
  const fraction = /\.\d{3}(\d*)/.exec(value)?.[1] ?? '';
  return `${utc.slice(0, -1)}${fraction.slice(0, 6).padEnd(6, '0')}Z`;
}
function sortValue(row: TaskSummary, name: string): string | number | null {
  switch (name) {
    case 'priority_rank':
      return priorityRank(row.priority);
    case 'rank':
      return row.rank;
    case 'due':
      return row.due_date ?? null;
    case 'updated_at':
      return instantKey(row.updated_at);
    case 'title':
      return row.title;
    default:
      return null;
  }
}
function compareRows(a: TaskSummary, b: TaskSummary, order: string): number {
  for (const key of safeSortForOrder(order)) {
    const av = sortValue(a, key.field);
    const bv = sortValue(b, key.field);
    const comparison = av === bv ? 0 : av === null ? 1 : bv === null ? -1 : compare(av, bv);
    if (comparison !== 0) return key.dir === 'desc' ? -comparison : comparison;
  }
  return compare(a.id, b.id);
}

/** Preserves server order and places only rows whose bucket or ordered fields changed. */
export function rebucket({
  pages,
  rows,
  chains,
  group,
  order,
  now = new Date(),
  zone = 'UTC',
}: BucketInput): Bucket[] {
  const snapshots = new Map<string, Snapshot>();
  const occurrence = (key: GroupKey, ref: string) => JSON.stringify([key, ref]);
  const buckets = new Map<GroupKey, Bucket>();
  const bucket = (key: GroupKey): Bucket => {
    let result = buckets.get(key);
    if (!result) {
      result = { key, count: 0, items: [] };
      buckets.set(key, result);
    }
    return result;
  };
  const add = (row: TaskSummary, origin: GroupKey): void => {
    const id = occurrence(origin, row.key);
    const old = snapshots.get(id);
    if (!old || row.version > old.row.version) snapshots.set(id, { row, origin });
  };
  const expanded = new Set<GroupKey>();
  for (const page of pages) {
    if ('groups' in page) {
      for (const server of page.groups) {
        const original = bucket(server.key);
        original.count = server.count;
        const chain = chains?.get(server.key);
        if (chain) {
          original.count =
            chain[0]?.groups.find((g) => g.key === server.key)?.count ?? server.count;
          if (!expanded.has(server.key)) {
            expanded.add(server.key);
            for (const part of chain)
              for (const g of part.groups) for (const row of g.items) add(row, server.key);
          }
        } else for (const row of server.items) add(row, server.key);
      }
    } else {
      for (const row of page.items) {
        for (const key of groupValues(row, group, now, zone)) {
          if (!snapshots.has(occurrence(key, row.key))) bucket(key).count++;
          add(row, key);
        }
      }
    }
  }
  const current = new Map<string, TaskSummary>();
  for (const row of rows ?? [...snapshots.values()].map(({ row }) => row)) {
    const previous = current.get(row.key);
    if (!previous || row.version >= previous.version) current.set(row.key, row);
  }
  const moved: { row: TaskSummary; key: GroupKey }[] = [];
  const serverGroups = new Set(buckets.keys());
  const origins = new Map<string, Set<GroupKey>>();
  for (const snapshot of snapshots.values()) {
    const keys = origins.get(snapshot.row.key) ?? new Set<GroupKey>();
    keys.add(snapshot.origin);
    origins.set(snapshot.row.key, keys);
  }
  const keys = safeSortForOrder(order);
  for (const snapshot of snapshots.values()) {
    const row = current.get(snapshot.row.key);
    if (!row || !groupValues(row, group, now, zone).includes(snapshot.origin)) {
      continue;
    }
    const key = snapshot.origin;
    if (keys.some((s) => sortValue(row, s.field) !== sortValue(snapshot.row, s.field)))
      moved.push({ row, key });
    else bucket(key).items.push(row);
  }
  // The row's old labels also describe memberships on pages we have not loaded in that group.
  // Use them for count deltas; occurrence snapshots remain the authority for visible order.
  const visited = new Set<string>();
  for (const { row: original } of snapshots.values()) {
    if (visited.has(original.key)) continue;
    visited.add(original.key);
    const row = current.get(original.key);
    const previousKeys = new Set(
      group === 'labels' || group === 'label'
        ? groupValues(original, group, now, zone)
        : origins.get(original.key),
    );
    const nextKeys = new Set(row ? groupValues(row, group, now, zone) : []);
    for (const key of previousKeys) {
      if (!nextKeys.has(key) && serverGroups.has(key)) bucket(key).count--;
    }
    for (const key of nextKeys) {
      if (!previousKeys.has(key) || !serverGroups.has(key)) bucket(key).count++;
      if (row && !snapshots.has(occurrence(key, row.key))) moved.push({ row, key });
    }
  }
  // Insert in reverse for created_at, so multiple moved rows retain the source sequence.
  for (const { row, key } of order === 'created_at' ? moved.toReversed() : moved) {
    const target = bucket(key);
    const index =
      order === 'created_at'
        ? 0
        : target.items.findIndex((other) => compareRows(row, other, order) < 0);
    target.items.splice(index < 0 ? target.items.length : index, 0, row);
  }
  const values = field(group)?.values;
  return [...buckets.values()].sort((a, b) => {
    if (a.key === b.key) return 0;
    if (a.key === null) return 1;
    if (b.key === null) return -1;
    if (group === 'due')
      return (
        DUE_BUCKETS.indexOf(a.key as (typeof DUE_BUCKETS)[number]) -
        DUE_BUCKETS.indexOf(b.key as (typeof DUE_BUCKETS)[number])
      );
    if (group === 'labels' || group === 'label')
      return compare(String(a.key).toLowerCase(), String(b.key).toLowerCase());
    if (group === 'parent') return Number(String(a.key).slice(2)) - Number(String(b.key).slice(2));
    if (values && typeof a.key === 'string' && typeof b.key === 'string')
      return values.indexOf(a.key) - values.indexOf(b.key);
    return compare(String(a.key), String(b.key));
  });
}

/** Purge removed rows, carrying their count adjustment forward after the snapshot is pruned. */
export function pruneSnapshots(
  pages: readonly TaskPage[],
  current: ReadonlySet<string>,
  field?: string,
): readonly TaskPage[] {
  const removed = new Map<GroupKey, Set<string>>();
  for (const page of pages) {
    const groups = 'groups' in page ? page.groups : [{ key: null, items: page.items }];
    for (const group of groups) {
      for (const row of group.items) {
        if (current.has(row.key)) continue;
        for (const key of field === 'labels' || field === 'label'
          ? groupValues(row, field)
          : [group.key]) {
          const refs = removed.get(key) ?? new Set<string>();
          refs.add(row.key);
          removed.set(key, refs);
        }
      }
    }
  }
  if (!removed.size) return pages;
  return pages.map((page) =>
    'groups' in page
      ? {
          ...page,
          groups: page.groups.map((group) => ({
            ...group,
            count: Math.max(0, group.count - (removed.get(group.key)?.size ?? 0)),
            items: group.items.filter((row) => current.has(row.key)),
          })),
        }
      : {
          ...page,
          ...(page.total === undefined
            ? {}
            : { total: Math.max(0, page.total - (removed.get(null)?.size ?? 0)) }),
          items: page.items.filter((row) => current.has(row.key)),
        },
  );
}
