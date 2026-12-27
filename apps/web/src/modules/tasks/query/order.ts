import type { SortKey } from '../types';
import { field } from './fields';

/**
 * Named orders (PRD-01 §6.1) and the `order` URL value parser. Kept apart from the request
 * builder so the route's `validateSearch`, which ships in the initial bundle, stays small.
 */
export const ORDERS_BY_NAME: Record<string, SortKey[]> = {
  priority: [
    { field: 'priority_rank', dir: 'asc' },
    { field: 'rank', dir: 'asc' },
  ],
  manual: [{ field: 'rank', dir: 'asc' }],
  due: [{ field: 'due', dir: 'asc' }],
  created_at: [{ field: 'created_at', dir: 'desc' }],
  updated_at: [{ field: 'updated_at', dir: 'desc' }],
  title: [{ field: 'title', dir: 'asc' }],
};
export function sortForOrder(order = 'priority'): SortKey[] {
  const named = Object.hasOwn(ORDERS_BY_NAME, order) ? ORDERS_BY_NAME[order] : undefined;
  if (named) return named.map((key) => ({ ...key }));
  const keys = order.split(',').map((key): SortKey => ({
    field: key.replace(/^-/, ''),
    dir: key.startsWith('-') ? 'desc' : 'asc',
  }));
  if (
    keys.length > 4 ||
    keys.some((key) => !field(key.field)?.sortable) ||
    new Set(keys.map((key) => key.field)).size !== keys.length
  )
    throw new Error('Invalid task ordering');
  return keys;
}

/** `sortForOrder`, falling back to the default order for an unknown or invalid value. */
export function safeSortForOrder(order?: string): SortKey[] {
  try {
    return sortForOrder(order);
  } catch {
    return sortForOrder();
  }
}
