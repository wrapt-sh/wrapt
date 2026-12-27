import { z } from 'zod';
import type { CampaignFilters } from './model';
import {
  CAMPAIGN_STATUSES,
  CAMPAIGN_TYPES,
  GROUP_FIELDS,
  LEAD_MODELS,
  SORT_FIELDS,
  type CampaignStatus,
  type CampaignType,
  type GroupField,
  type LeadModel,
  type SortField,
} from './types';

/**
 * The URL state of the Campaigns routes (ADR-0026, plan R3 and R6). Every field is
 * `.catch()`-safe: a bad value is dropped, never thrown. `peek` and the other shell keys belong
 * to the root route.
 *
 * - `view`: the list route's tab (`/campaigns?view=board`), shown by the shell's `ViewBarSlot`;
 *   absent or unknown reads as `list`. `import` is the Ad import screen (CM6d), not a tab.
 * - `status`, `type`, `channel`: comma-separated filters (OR within a field).
 * - `owner`: a user id, or `@me`; absent means Everyone.
 * - `q`: the text filter (key and name).
 * - `sort`: a field of `SORT_FIELDS`, `-` for descending. `group`: `status` or `type`.
 * - `new`: opens the New campaign dialog.
 * - `from`, `to`: the date range of the portfolio view (`YYYY-MM-DD`, a real calendar day); an
 *   invalid value is dropped, and a range that ends before it starts is dropped as a whole.
 */
export const CAMPAIGN_VIEWS = ['list', 'board', 'calendar', 'portfolio'] as const;
export type CampaignView = (typeof CAMPAIGN_VIEWS)[number];

/**
 * The list route also shows the Ad import screen at `?view=import` (CM6d). It is not a tab of the
 * view bar, so it is not in `CAMPAIGN_VIEWS`; `viewOf` reads it as the list and the route asks
 * `isImportView` first.
 */
export const IMPORT_VIEW = 'import';
const SEARCH_VIEWS = [...CAMPAIGN_VIEWS, IMPORT_VIEW] as const;

/** The campaign page's tabs. */
export const PAGE_TABS = ['overview', 'leads', 'work', 'partners', 'readout', 'activity'] as const;
export type PageTab = (typeof PAGE_TABS)[number];

/** A comma-separated list that keeps the known values, once each, or is dropped. */
const csv = (values: readonly string[]) =>
  z
    .string()
    .transform((text) => {
      const kept = [...new Set(text.split(',').filter((part) => values.includes(part)))];
      return kept.length === 0 ? undefined : kept.join(',');
    })
    .optional()
    .catch(undefined);

const text = z
  .string()
  .transform((value) => (value.trim() === '' ? undefined : value))
  .optional()
  .catch(undefined);

const flag = z
  .union([z.literal(1), z.literal('1'), z.literal(true), z.literal('true')])
  .transform(() => 1 as const)
  .optional()
  .catch(undefined);

/** `YYYY-MM-DD` and a day that exists (`2026-02-30` is not). */
export function isIsoDay(value: string): boolean {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return false;
  const parsed = new Date(`${value}T00:00:00Z`);
  return !Number.isNaN(parsed.getTime()) && parsed.toISOString().slice(0, 10) === value;
}

const day = z.string().refine(isIsoDay).optional().catch(undefined);

export const campaignsSearchSchema = z.object({
  view: z.enum(SEARCH_VIEWS).optional().catch(undefined),
  status: csv(CAMPAIGN_STATUSES),
  type: csv(CAMPAIGN_TYPES),
  owner: text,
  channel: text,
  q: text,
  sort: z
    .string()
    .refine((value) => (SORT_FIELDS as readonly string[]).includes(value.replace(/^-/, '')))
    .optional()
    .catch(undefined),
  group: z.enum(GROUP_FIELDS).optional().catch(undefined),
  new: flag,
  from: day,
  to: day,
});

export type CampaignsSearch = z.infer<typeof campaignsSearchSchema>;

/** What a link into the page can ask it to open on arrival (the board's Stop). */
export const PAGE_ACTIONS = ['stop'] as const;
export type PageAction = (typeof PAGE_ACTIONS)[number];

/**
 * The search of the campaign page: `tab`, `action=stop` opens the stop dialog, and `model` is the
 * attribution model of the Leads tab (absent reads as `sourced`; see `leadModelOf`). `partner` is
 * the selected partner of the Partners tab.
 */
export const campaignSearchSchema = z.object({
  tab: z.enum(PAGE_TABS).optional().catch(undefined),
  action: z.enum(PAGE_ACTIONS).optional().catch(undefined),
  model: z.enum(LEAD_MODELS).optional().catch(undefined),
  /** The selected partner of the Partners tab (its id); kept across the Google sign-in of Send email. */
  partner: text,
});

export type CampaignSearch = z.infer<typeof campaignSearchSchema>;

/** The Leads tab's model: `sourced` unless the URL names another known one. */
export const leadModelOf = (search: Pick<CampaignSearch, 'model'>): LeadModel =>
  search.model ?? 'sourced';

export const viewOf = (search: Pick<CampaignsSearch, 'view'>): CampaignView =>
  search.view === undefined || search.view === IMPORT_VIEW ? 'list' : search.view;

/** Whether the URL asks for the Ad import screen (`/campaigns?view=import`). */
export const isImportView = (search: Pick<CampaignsSearch, 'view'>): boolean =>
  search.view === IMPORT_VIEW;

/**
 * The portfolio's date range of the URL. Either end may be absent (an open range); an end before
 * the start is not a range, so both are dropped.
 */
export function rangeOf(search: Pick<CampaignsSearch, 'from' | 'to'>): {
  from?: string;
  to?: string;
} {
  const { from, to } = search;
  if (from !== undefined && to !== undefined && to < from) return {};
  return { ...(from === undefined ? {} : { from }), ...(to === undefined ? {} : { to }) };
}

const split = (value: string | undefined): string[] | undefined =>
  value === undefined || value === '' ? undefined : value.split(',');

/** The filters the URL stands for, as `filtersToQuery` takes them. */
export function filtersOf(search: CampaignsSearch): CampaignFilters {
  return {
    status: split(search.status) as CampaignStatus[] | undefined,
    type: split(search.type) as CampaignType[] | undefined,
    owner: search.owner,
    channels: split(search.channel),
    text: search.q,
  };
}

/** The sort of the URL: the field and its direction (`-name` is name, descending). */
export interface SortState {
  field: SortField;
  desc: boolean;
}

export function sortOf(search: Pick<CampaignsSearch, 'sort'>): SortState | undefined {
  if (search.sort === undefined) return undefined;
  const desc = search.sort.startsWith('-');
  return { field: search.sort.replace(/^-/, '') as SortField, desc };
}

export const groupOf = (search: Pick<CampaignsSearch, 'group'>): GroupField | undefined =>
  search.group;
