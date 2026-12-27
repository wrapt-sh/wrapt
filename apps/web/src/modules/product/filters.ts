import type { QueryFilter } from './types';

/*
 * The Metrics tab's filters in the URL (DT6b I5b, PA-FR-26): each is one `field:op:value` text in
 * the `filter` list, so a view is shareable by link. A value with colons keeps them (only the first
 * two colons split), `in` and `not_in` take a comma list, `is_set` and `is_not_set` take no value.
 */

export const MAX_FILTERS = 5;

export const FILTER_OPS: { value: QueryFilter['op']; label: string }[] = [
  { value: 'eq', label: 'is' },
  { value: 'neq', label: 'is not' },
  { value: 'in', label: 'is one of' },
  { value: 'not_in', label: 'is none of' },
  { value: 'contains', label: 'contains' },
  { value: 'not_contains', label: 'does not contain' },
  { value: 'starts_with', label: 'starts with' },
  { value: 'gt', label: 'is above' },
  { value: 'lt', label: 'is below' },
  { value: 'is_set', label: 'is set' },
  { value: 'is_not_set', label: 'is not set' },
];

const OPS = new Set<string>([...FILTER_OPS.map((o) => o.value), 'gte', 'lte']);
export const takesNoValue = (op: string): boolean => op === 'is_set' || op === 'is_not_set';
export const takesList = (op: string): boolean => op === 'in' || op === 'not_in';

const textOf = (value: unknown): string =>
  Array.isArray(value)
    ? value.join(',')
    : typeof value === 'string' || typeof value === 'number' || typeof value === 'boolean'
      ? String(value)
      : '';

export function toFilterText(f: QueryFilter): string {
  if (takesNoValue(f.op)) return `${f.field}:${f.op}`;
  return `${f.field}:${f.op}:${textOf(f.value)}`;
}

/** The filter a URL text stands for; `undefined` when it is not one. */
export function parseFilter(text: string): QueryFilter | undefined {
  const a = text.indexOf(':');
  if (a < 1) return undefined;
  const b = text.indexOf(':', a + 1);
  const field = text.slice(0, a);
  const op = text.slice(a + 1, b === -1 ? undefined : b);
  if (!OPS.has(op)) return undefined;
  const rawValue = b === -1 ? undefined : text.slice(b + 1);
  if (takesNoValue(op)) return b === -1 ? { field, op: op as QueryFilter['op'] } : undefined;
  if (rawValue === undefined || rawValue === '') return undefined;
  return {
    field,
    op: op as QueryFilter['op'],
    value: takesList(op) ? rawValue.split(',').filter((v) => v !== '') : rawValue,
  };
}

/** The valid filters of the URL, at most `MAX_FILTERS`. */
export function filtersOf(values: readonly string[] | undefined): QueryFilter[] {
  return (values ?? [])
    .flatMap((t) => {
      const f = parseFilter(t);
      return f ? [f] : [];
    })
    .slice(0, MAX_FILTERS);
}

/** "account.plan is team", "country is one of DE, FR". */
export function filterLabel(f: QueryFilter): string {
  const op = FILTER_OPS.find((o) => o.value === f.op)?.label ?? f.op;
  if (takesNoValue(f.op)) return `${f.field} ${op}`;
  const value = Array.isArray(f.value) ? f.value.join(', ') : textOf(f.value);
  return `${f.field} ${op} ${value}`;
}
