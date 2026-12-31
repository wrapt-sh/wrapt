import type { InboxClass, InboxItem, Severity } from './api';
import { classLabels, severityLabels } from './labels';

export interface InboxFilters {
  unread: boolean;
  classes: InboxClass[];
  severities: Severity[];
  modules: string[];
}
/** ADR-0004's saved-view shape; opaque JSON fields have no exported generated QueryRequest type. */
export interface QueryRequest {
  filter?: unknown;
  text?: string;
  sort?: unknown[];
  group_by?: unknown;
  limit?: number;
  cursor?: string;
  include_total?: boolean;
}
export const defaultFilters = (): InboxFilters => ({
  unread: false,
  classes: [],
  severities: [],
  modules: [],
});
const moduleValid = (value: string) => /^[a-z][a-z0-9_-]*$/.test(value);
const unique = (values: string[]) => [...new Set(values)];
const classes = (values: string[]) =>
  unique(values).filter((v): v is InboxClass => Object.hasOwn(classLabels, v));
const severities = (values: string[]) =>
  unique(values).filter((v): v is Severity => Object.hasOwn(severityLabels, v));
export function filtersFromSearch(search: Record<string, unknown> | URLSearchParams): InboxFilters {
  const read = (key: string): unknown =>
    search instanceof URLSearchParams ? search.get(key) : search[key];
  const csv = (key: string) =>
    typeof read(key) === 'string' ? (read(key) as string).split(',') : [];
  return {
    unread: read('unread') === '1' || read('unread') === 1,
    classes: classes(csv('class')),
    severities: severities(csv('severity')),
    modules: unique(csv('module')).filter(moduleValid),
  };
}
export function filtersToSearch(model: InboxFilters): Record<string, string> {
  const result: Record<string, string> = {};
  if (model.unread) result.unread = '1';
  if (model.classes.length) result.class = model.classes.join(',');
  if (model.severities.length) result.severity = model.severities.join(',');
  if (model.modules.length) result.module = model.modules.join(',');
  return result;
}
export function filtersToQuery(model: InboxFilters): QueryRequest {
  const and: { field: string; op: string; value?: string[] }[] = [];
  if (model.unread) and.push({ field: 'seen_at', op: 'is_null' });
  for (const [field, value] of [
    ['class', model.classes],
    ['severity', model.severities],
    ['module', model.modules],
  ] as const)
    if (value.length) and.push({ field, op: 'in', value: [...value] });
  return and.length ? { filter: { and } } : {};
}
function object(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
export function filtersFromQuery(query: unknown): { model: InboxFilters; unknown: boolean } {
  const model = defaultFilters();
  let unknown = false;
  if (!object(query)) return { model, unknown: true };
  for (const [key, value] of Object.entries(query))
    if (
      key !== 'filter' &&
      value != null &&
      value !== false &&
      !(Array.isArray(value) && value.length === 0)
    )
      unknown = true;
  const fields = new Set<string>();
  function visit(node: unknown, depth = 0): void {
    if (!object(node) || depth > 64) {
      unknown = true;
      return;
    }
    if (Array.isArray(node.and) && Object.keys(node).length === 1) {
      for (const child of node.and) visit(child, depth + 1);
      return;
    }
    if (
      node.field === 'seen_at' &&
      node.op === 'is_null' &&
      node.value == null &&
      Object.keys(node).every((k) => ['field', 'op', 'value'].includes(k))
    ) {
      model.unread = true;
      return;
    }
    if (
      node.op !== 'in' ||
      !Array.isArray(node.value) ||
      !node.value.every((v) => typeof v === 'string') ||
      Object.keys(node).some((k) => !['field', 'op', 'value'].includes(k))
    ) {
      unknown = true;
      return;
    }
    const values = node.value;
    const field = String(node.field);
    const known =
      field === 'class'
        ? classes(values)
        : field === 'severity'
          ? severities(values)
          : field === 'module'
            ? unique(values).filter(moduleValid)
            : undefined;
    if (
      known === undefined ||
      known.length === 0 ||
      known.length !== unique(values).length ||
      fields.has(field)
    ) {
      unknown = true;
      if (known === undefined || fields.has(field) || known.length === 0) return;
    }
    fields.add(field);
    if (field === 'class') model.classes = known as InboxClass[];
    if (field === 'severity') model.severities = known as Severity[];
    if (field === 'module') model.modules = known;
  }
  if (query.filter != null) visit(query.filter);
  return { model, unknown };
}
export function applyFilters<T extends InboxItem>(rows: readonly T[], model: InboxFilters): T[] {
  return rows.filter(
    (row) =>
      (!model.unread || row.seen_at == null) &&
      (!model.classes.length || model.classes.includes(row.class)) &&
      (!model.severities.length || model.severities.includes(row.severity)) &&
      (!model.modules.length || model.modules.includes(row.type_id.split('.')[0] ?? '')),
  );
}
