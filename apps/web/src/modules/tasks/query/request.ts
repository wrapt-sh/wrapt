import type {
  BuiltInView,
  CompletedWindow,
  Filter,
  QueryRequest,
  SavedTaskView,
  SortKey,
  TaskQueryRequest,
  TaskViewLayout,
} from '../types';
import { parse, print } from './dsl';
import { field } from './fields';
import { ORDERS_BY_NAME as orders, safeSortForOrder, sortForOrder } from './order';
import { resolveRelative } from './relative';
import { groupField, groupUrl } from '../model/groups';

export { sortForOrder };

/** Parsed URL values; routes encode props as a comma-separated list and suggested as 1. */
export interface TaskUrlState {
  view?: 'board' | 'list';
  builtin?: string | null;
  type?: string;
  /** `me`, `none` or a person's user id. */
  owner?: string;
  q?: string;
  group?: string;
  order?: string;
  done?: CompletedWindow;
  suggested?: boolean;
  props?: string[];
  saved?: string;
}
export interface ViewState {
  url: TaskUrlState;
  savedCondition?: Filter | null;
}
export interface ViewerClock {
  now: Date;
  zone: string;
}

function orderForSort(sort: readonly SortKey[] = []): string {
  if (sort.length === 0) return 'priority';
  const normalized = sort.map((s) => ({ field: s.field, dir: s.dir ?? 'asc' }));
  const named = Object.entries(orders).find(
    ([, keys]) => JSON.stringify(keys) === JSON.stringify(normalized),
  );
  return named?.[0] ?? normalized.map((s) => `${s.dir === 'desc' ? '-' : ''}${s.field}`).join(',');
}

/** The task field the removed Project property used; saved views from before PJ8d may name it. */
const REMOVED_FIELD = 'project';

/**
 * A saved filter without conditions on the removed `project` field, like the server does: they
 * are pruned at every level, the surviving branches stay (a group left with one term collapses
 * to it) and a group left empty is removed.
 */
export function dropRemovedFields(filter: Filter | null): Filter | null {
  if (!filter) return null;
  if ('and' in filter) {
    const terms = filter.and.map(dropRemovedFields).filter((term): term is Filter => term !== null);
    return terms.length > 1 ? { and: terms } : (terms[0] ?? null);
  }
  if ('or' in filter) {
    const terms = filter.or.map(dropRemovedFields).filter((term): term is Filter => term !== null);
    return terms.length > 1 ? { or: terms } : (terms[0] ?? null);
  }
  return filter.field === REMOVED_FIELD ? null : filter;
}

const mentionsRemoved = (filter: Filter): boolean =>
  'and' in filter
    ? filter.and.some(mentionsRemoved)
    : 'or' in filter
      ? filter.or.some(mentionsRemoved)
      : filter.field === REMOVED_FIELD;

/** The shapes the old project selection lifted out of a saved filter into its own parameter. */
function isLiftedProject(filter: Filter): boolean {
  if ('and' in filter || 'or' in filter) {
    return 'or' in filter && filter.or.length === 2 && filter.or.every(isProjectCondition);
  }
  return isProjectCondition(filter);
}
const isProjectCondition = (filter: Filter): boolean =>
  'field' in filter &&
  filter.field === REMOVED_FIELD &&
  (filter.op === 'eq' || filter.op === 'in' || filter.op === 'is_null');

/**
 * Before PJ8d the project term was lifted out and the rest became the editable query when the
 * DSL could print it; any other mention of the project made the whole filter a saved condition.
 * That decision is kept on the original filter, with the project terms pruned afterwards.
 */
function printedInQuery(original: Filter | null): boolean {
  if (!original || !mentionsRemoved(original)) return true;
  if (isLiftedProject(original)) return true;
  if (!('and' in original)) return false;
  const named = original.and.filter(mentionsRemoved);
  const only = named.length === 1 ? named[0] : undefined;
  return only !== undefined && isLiftedProject(only);
}

function andFilters(filters: readonly (Filter | null | undefined)[]): Filter | null {
  const terms = filters.flatMap((filter) =>
    !filter ? [] : 'and' in filter ? filter.and : [filter],
  );
  return terms.length > 1 ? { and: terms } : (terms[0] ?? null);
}
function queryFromState({ url, savedCondition }: ViewState) {
  const parsed = parse(url.q ?? '');
  if ('error' in parsed) throw new Error(`${parsed.error} at position ${String(parsed.position)}`);
  return {
    filter: andFilters([
      savedCondition,
      url.type ? { field: 'type', op: 'eq', value: url.type } : null,
      url.owner === 'me'
        ? { field: 'assignee', op: 'eq', value: '@me' }
        : url.owner === 'none'
          ? { field: 'assignee', op: 'is_null' }
          : url.owner
            ? { field: 'assignee', op: 'eq', value: url.owner }
            : null,
      parsed.filter,
    ]),
    text: parsed.text,
  };
}

/** A saved view that groups by the removed `project` field shows no grouping. */
const savedGroup = (group: string | undefined): string =>
  group === undefined || group === REMOVED_FIELD ? 'none' : group;

/** Apply once on navigation to saved=<id>, and again for Reset. */
export function restoreSavedView(saved: SavedTaskView): ViewState {
  const original = saved.query.filter ?? null;
  const filter = dropRemovedFields(original);
  const text = saved.query.text ?? null;
  const printed = print({ filter, text });
  const dsl = printedInQuery(original) ? printed : null;
  return {
    url: {
      saved: saved.id,
      q: dsl ?? print({ filter: null, text }) ?? '',
      view: saved.layout.view === 'list' ? 'list' : 'board',
      group: groupUrl(savedGroup(saved.query.group_by?.field)),
      order: orderForSort(saved.query.sort),
      done: saved.layout.completed_window ?? '14d',
      suggested: saved.layout.include_suggested ?? false,
      builtin: saved.layout.base_view ?? null,
      props: (saved.layout.properties ?? []).filter((p) => p !== REMOVED_FIELD),
    },
    savedCondition: dsl === null ? filter : null,
  };
}

/** The saved-view store accepts only plain QueryRequest; options belong in layout. */
export function serializeView(state: ViewState): { query: QueryRequest; layout: TaskViewLayout } {
  const { filter, text } = queryFromState(state);
  const { url } = state;
  const group = url.view === 'board' ? 'status' : groupField(url.group ?? 'status');
  return {
    query: {
      ...(filter === null ? {} : { filter }),
      ...(text === null ? {} : { text }),
      sort: safeSortForOrder(url.order),
      ...(group === 'none' ? {} : { group_by: { field: group, per_group_limit: 100 } }),
    },
    layout: {
      view: url.view ?? 'board',
      completed_window: url.done ?? '14d',
      include_suggested: url.suggested ?? false,
      base_view: url.builtin ?? null,
      properties: [...(url.props ?? [])],
    },
  };
}
export function isSavedViewModified(saved: SavedTaskView, state: ViewState): boolean {
  return (
    JSON.stringify(serializeView(restoreSavedView(saved))) !== JSON.stringify(serializeView(state))
  );
}

/** Keep the server's base view outside the user's filter budget. */
export function buildRequest({
  builtin,
  saved,
  url,
  viewer,
}: {
  builtin: BuiltInView;
  saved?: SavedTaskView;
  url: TaskUrlState;
  viewer: ViewerClock;
}): TaskQueryRequest {
  const restored = saved && url.saved === saved.id ? restoreSavedView(saved) : undefined;
  const state = { ...restored?.url, ...url };
  const extra = queryFromState({ url: state, savedCondition: restored?.savedCondition ?? null });
  const view =
    builtin.id === 'suggested'
      ? 'list'
      : (state.view ?? (builtin.layout.view === 'list' ? 'list' : 'board'));
  const filter = extra.filter;
  const text = [builtin.query.text, extra.text]
    .filter((s): s is string => typeof s === 'string' && s !== '')
    .join(' ');
  const group =
    builtin.id === 'suggested'
      ? 'none'
      : view === 'board'
        ? 'status'
        : groupField(state.group ?? builtin.query.group_by?.field ?? 'status');
  if (group !== 'none' && !field(group)?.groupable) throw new Error('Invalid task grouping');
  return {
    ...(state.builtin === null ? {} : { view: state.builtin ?? builtin.id }),
    ...(filter ? { filter: resolveRelative(filter, viewer.now, viewer.zone) } : {}),
    ...(text ? { text } : {}),
    sort: safeSortForOrder(state.order ?? orderForSort(builtin.query.sort)),
    ...(group === 'none'
      ? { limit: builtin.id === 'suggested' ? 25 : 100 }
      : { group_by: { field: group, per_group_limit: 100 } }),
    completed_window: state.done ?? builtin.layout.completed_window ?? '14d',
    include_suggested:
      view === 'list' && (state.suggested ?? builtin.layout.include_suggested ?? false),
  };
}
