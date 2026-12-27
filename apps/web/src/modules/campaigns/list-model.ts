import type { PillVariant } from '@wrapt/ui';
import { singleMoney } from './currency-model';
import {
  filtersToQuery,
  filtersToQueryParts,
  formatMoney,
  STATUS_LABEL,
  STATUS_TONE,
  TYPE_LABEL,
  type BoardColumnDef,
  type CampaignFilters,
} from './model';
import { filtersOf, type CampaignsSearch } from './search-params';
import {
  CAMPAIGN_STATUSES,
  CAMPAIGN_TYPES,
  type Campaign,
  type CampaignStatus,
  type CampaignType,
  type GroupField,
  type Goal,
  type Money,
  type QueryBody,
  type SortField,
} from './types';

/*
 * Pure helpers of the list and board screens (CM2 W2): the request a URL state stands for, group
 * headings, the sub line and the goal cell. No React and no requests, so each has a unit test.
 */

/** The pill variant of a status (the mockup's `stPill` tone; the plain pill is `neutral`). */
export const statusVariant = (status: CampaignStatus): PillVariant => {
  const tone = STATUS_TONE[status];
  return tone === '' ? 'neutral' : (tone as PillVariant);
};

export interface ListRequest {
  q: string | undefined;
  sort: string | undefined;
  group: GroupField | undefined;
  /** The filters as read from the URL (with `@me` resolved); the grouped query sends these. */
  filters: CampaignFilters;
}

/** `@me` in the owner filter stands for the signed-in person. */
export function resolveFilters(search: CampaignsSearch, viewerId: string): CampaignFilters {
  const filters = filtersOf(search);
  return filters.owner === '@me' ? { ...filters, owner: viewerId } : filters;
}

/** The list request of the URL state: the `q` text, the sort and the group. */
export function listRequest(search: CampaignsSearch, viewerId: string): ListRequest {
  const filters = resolveFilters(search, viewerId);
  return { q: filtersToQuery(filters), sort: search.sort, group: search.group, filters };
}

/** The sort of the URL as the structured query's sort keys. */
export function sortKeys(sort: string | undefined): NonNullable<QueryBody['sort']> {
  if (sort === undefined || sort === '') return [];
  const field = sort.replace(/^-/, '') as SortField;
  return [{ field, dir: sort.startsWith('-') ? 'desc' : 'asc' }];
}

/**
 * The body of the grouped list (`POST /campaigns:query`). A grouped page lists each group whole
 * (up to the per-group maximum of 200), so the groups carry their counts.
 */
export function groupedBody(request: ListRequest, group: GroupField): QueryBody {
  return {
    ...filtersToQueryParts(request.filters),
    sort: sortKeys(request.sort),
    group_by: { field: group, per_group_limit: 200 },
  };
}

/** The statuses a board column loads: its own, narrowed by a status filter (maybe none). */
export function columnStatuses(
  column: BoardColumnDef,
  filter: readonly CampaignStatus[] | undefined,
): CampaignStatus[] {
  return column.statuses.filter((s) => filter === undefined || filter.includes(s));
}

/** The request of one board column: the URL's filters with the status narrowed to the column. */
export function columnRequest(
  column: BoardColumnDef,
  search: CampaignsSearch,
  viewerId: string,
): { q: string | undefined; sort: string | undefined; statuses: CampaignStatus[] } {
  const filters = resolveFilters(search, viewerId);
  const statuses = columnStatuses(column, filters.status);
  return {
    q: filtersToQuery({ ...filters, status: statuses }),
    sort: search.sort,
    statuses,
  };
}

export interface Group {
  key: string;
  label: string;
  /** The server's count of the group, when it sent one. */
  count?: number;
  items: Campaign[];
}

/** The heading of a group by its key. */
export const groupLabel = (by: GroupField, key: string): string =>
  by === 'status' ? STATUS_LABEL[key as CampaignStatus] : TYPE_LABEL[key as CampaignType];

/** Rows under headings by status or type, in the canonical order; empty groups are left out. */
export function groupRows(rows: readonly Campaign[], by: GroupField | undefined): Group[] {
  if (by === undefined) return [{ key: 'all', label: '', items: [...rows] }];
  const order: readonly string[] = by === 'status' ? CAMPAIGN_STATUSES : CAMPAIGN_TYPES;
  return order
    .map((key) => ({ key, label: groupLabel(by, key), items: rows.filter((c) => c[by] === key) }))
    .filter((g) => g.items.length > 0);
}

/**
 * Spend of all rows, one figure in the company currency. Rows are counted in one currency, so a
 * list that somehow holds two currencies shows no total (never a sum across them); no spend at
 * all is `undefined`, never zero.
 */
export function totalSpend(rows: readonly Campaign[]): Money | undefined {
  let total: Money | undefined;
  for (const row of rows) {
    const spent = singleMoney(row.spend_total);
    if (spent === undefined) continue;
    if (total === undefined) total = { ...spent };
    else if (total.currency !== spent.currency) return undefined;
    else total = { ...total, amount_minor: total.amount_minor + spent.amount_minor };
  }
  return total;
}

/**
 * The page sub line. Only what the loaded rows prove is shown: "N campaigns", and, once every
 * page is loaded, "N live" and the spend when any was entered. Never a made-up number.
 */
export function listSubline(
  rows: readonly Campaign[],
  total: number | undefined,
  complete: boolean,
): string {
  const count = total ?? rows.length;
  const base = `${String(count)} ${count === 1 ? 'campaign' : 'campaigns'}`;
  if (!complete) return base;
  const live = rows.filter((c) => c.status === 'live').length;
  const spend = totalSpend(rows);
  return [
    base,
    ...(live > 0 ? [`${String(live)} live`] : []),
    ...(spend === undefined ? [] : [`${formatMoney(spend)} spent`]),
  ].join(' · ');
}

/** "50 Signups" style target text of the goal cell: metric name and the target. */
export function goalTarget(goal: Pick<Goal, 'metric_name' | 'target'>): string {
  return `${goal.metric_name}: ${goal.target.toLocaleString('en-US')}`;
}
