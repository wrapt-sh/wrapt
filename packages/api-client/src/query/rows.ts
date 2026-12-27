/**
 * List-shape helpers (ADR-0021 §1): lists return full row snapshots, either `{ items }` or the
 * grouped `{ groups: [{ items }] }` pages, or infinite `{ pages: [...] }` queries.
 * Rows are matched by `ref` (or `key`).
 */

/** What every entity payload carries. */
export interface EntityPayload {
  /** The canonical ref (`T-205`); some collections name it `key`. */
  ref?: string;
  key?: string;
  id: string;
  version: number;
  updated_at: string;
}

/** The ref of a row, from `ref` or `key`. */
export function rowRef(row: unknown): string | undefined {
  if (typeof row !== 'object' || row === null) return undefined;
  const r = row as { ref?: unknown; key?: unknown };
  if (typeof r.ref === 'string') return r.ref;
  if (typeof r.key === 'string') return r.key;
  return undefined;
}

interface Page {
  items: unknown[];
}

function isPage(x: unknown): x is Page {
  return typeof x === 'object' && x !== null && Array.isArray((x as { items?: unknown }).items);
}

function isInfinite(x: unknown): x is { pages: unknown[] } {
  return typeof x === 'object' && x !== null && Array.isArray((x as { pages?: unknown }).pages);
}

function isGrouped(x: unknown): x is { groups: unknown[] } {
  return typeof x === 'object' && x !== null && Array.isArray((x as { groups?: unknown }).groups);
}

function mapItems<T extends Page>(page: T, f: (items: unknown[]) => unknown[] | undefined): T {
  const next = f(page.items);
  return next === undefined ? page : { ...page, items: next };
}

function mapData<D>(data: D, f: (items: unknown[]) => unknown[] | undefined): D {
  if (isPage(data)) return mapItems(data, f);
  if (isGrouped(data)) {
    const groups = data.groups.map((g) => (isPage(g) ? mapItems(g, f) : g));
    return groups.some((g, i) => g !== data.groups[i]) ? { ...data, groups } : data;
  }
  if (isInfinite(data)) {
    const pages = data.pages.map((p) => mapData(p, f));
    return pages.some((p, i) => p !== data.pages[i]) ? { ...data, pages } : data;
  }
  return data;
}

/**
 * Replaces the row of `ref` with `next` (a row, or a function of the current row). Returns the
 * same object when nothing matches or the data has neither list shape; never mutates.
 */
export function replaceRow<D, R = unknown>(data: D, ref: string, next: R | ((row: R) => R)): D {
  return mapData(data, (items) => {
    const i = items.findIndex((r) => rowRef(r) === ref);
    if (i < 0) return undefined;
    const current = items[i] as R;
    const value = typeof next === 'function' ? (next as (row: R) => R)(current) : next;
    const copy = items.slice();
    copy[i] = value;
    return copy;
  });
}

/** Removes the row of `ref`. Returns the same object when nothing matches. */
export function removeRow<D>(data: D, ref: string): D {
  return mapData(data, (items) => {
    const kept = items.filter((r) => rowRef(r) !== ref);
    return kept.length === items.length ? undefined : kept;
  });
}

/** Every row of a flat, grouped or infinite list (empty for anything else). */
export function listRows(data: unknown): unknown[] {
  if (isPage(data)) return data.items;
  if (isGrouped(data)) return data.groups.flatMap((g) => (isPage(g) ? g.items : []));
  if (isInfinite(data)) return data.pages.flatMap(listRows);
  return [];
}
