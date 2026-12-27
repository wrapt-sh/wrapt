import { z } from 'zod';
import type { ActionItemFilters, MeetingFilters } from './types';

/**
 * The URL state of the Meetings routes (CC2b D22, ADR-0026). Every field is `.catch()`-safe:
 * a value the screens do not know is dropped. `peek` and the other shell keys belong to the root
 * route.
 */

export const MEETING_TABS = ['summary', 'recording', 'transcript', 'actions'] as const;
export type MeetingTab = (typeof MEETING_TABS)[number];

/** The Calls filter chips (mockup): All, Customer, Internal, Zoom, Google Meet. */
export const CALL_FILTERS = ['customer', 'internal', 'zoom', 'meet'] as const;
export type CallFilter = (typeof CALL_FILTERS)[number];

/**
 * The Filters menu of the Calls list (CC3b S5), one URL param each, every one `.catch()`-safe: a
 * value the API would refuse is dropped. `open` is "with an open action item" (only ever `true`).
 */
const listFilterShape = {
  company: z
    .string()
    .regex(/^C-\d+$/)
    .optional()
    .catch(undefined),
  participant: z.string().min(1).optional().catch(undefined),
  topic: z.string().min(1).optional().catch(undefined),
  series: z.string().min(1).optional().catch(undefined),
  from: z
    .string()
    .regex(/^\d{4}-\d{2}-\d{2}$/)
    .optional()
    .catch(undefined),
  to: z
    .string()
    .regex(/^\d{4}-\d{2}-\d{2}$/)
    .optional()
    .catch(undefined),
  language: z.string().min(1).max(12).optional().catch(undefined),
  open: z
    .preprocess((v) => (v === 'true' ? true : v), z.literal(true))
    .optional()
    .catch(undefined),
};
export type ListFilterSearch = {
  [K in keyof typeof listFilterShape]?: z.infer<(typeof listFilterShape)[K]>;
};

/** The filter params, in the order the Filters menu shows them. */
export const LIST_FILTER_KEYS = [
  'company',
  'participant',
  'topic',
  'series',
  'from',
  'to',
  'language',
  'open',
] as const satisfies readonly (keyof ListFilterSearch)[];

/** How many of the Filters menu's filters are on (the chip is not counted). */
export const activeFilterCount = (search: ListFilterSearch): number =>
  LIST_FILTER_KEYS.filter((key) => search[key] !== undefined).length;

/** The list's search text, chip and filters: what a link into a meeting keeps so the list stays as it was. */
export type ListKeep = {
  q?: string | undefined;
  filter?: CallFilter | undefined;
} & ListFilterSearch;

/** The defined ones of `ListKeep`, as search params (an empty `q` is none). */
export function listKeep(search: ListKeep): ListKeep {
  const keep: ListKeep = {};
  if (search.q) keep.q = search.q;
  if (search.filter) keep.filter = search.filter;
  const out: Record<string, unknown> = keep;
  for (const key of LIST_FILTER_KEYS) if (search[key] !== undefined) out[key] = search[key];
  return keep;
}

/** `/meetings/$key?tab=&t=&capture=&q=&filter=`: `t` is whole seconds into the call. */
export const meetingSearchSchema = z.object({
  ...listFilterShape,
  /** The Calls list's search and chip, kept while a row is open (the list stays as it was). */
  q: z.string().optional().catch(undefined),
  filter: z.enum(CALL_FILTERS).optional().catch(undefined),
  tab: z.enum(MEETING_TABS).optional().catch(undefined),
  t: z.coerce.number().int().min(0).optional().catch(undefined),
  capture: z.string().min(1).optional().catch(undefined),
});
export type MeetingSearch = z.infer<typeof meetingSearchSchema>;

/** The tabs a meeting has: the Recording tab only when a recording is stored (mockup `MEET_PANES`). */
export const tabsOf = (hasRecording: boolean): readonly MeetingTab[] =>
  MEETING_TABS.filter((tab) => tab !== 'recording' || hasRecording);

/**
 * The tab to show: the one asked for if the meeting has it, else, when a moment (`?t=`, which the
 * shell adds to a `M-n@time` ref) is given, the Recording tab or, without a recording, the
 * Transcript; else the Summary (mockup `open-moment`).
 */
export const effectiveTab = (
  search: Pick<MeetingSearch, 'tab' | 't'>,
  hasRecording = false,
): MeetingTab => {
  if (search.tab !== undefined && tabsOf(hasRecording).includes(search.tab)) return search.tab;
  if (search.t !== undefined && search.tab === undefined)
    return hasRecording ? 'recording' : 'transcript';
  return 'summary';
};

/** `/meetings?q=&filter=`: the search box of the list and the chip; none is "All". */
export const callsSearchSchema = z.object({
  ...listFilterShape,
  q: z.string().optional().catch(undefined),
  filter: z.enum(CALL_FILTERS).optional().catch(undefined),
});
export type CallsSearch = z.infer<typeof callsSearchSchema>;

/** What a Calls chip asks of `GET /meetings`. */
export function filtersOfChip(filter: CallFilter | undefined): MeetingFilters {
  switch (filter) {
    case 'customer':
      return { kind: 'external' };
    case 'internal':
      return { kind: 'internal' };
    case 'zoom':
      return { platform: 'zoom' };
    case 'meet':
      return { platform: 'meet' };
    default:
      return {};
  }
}

/** What the chip and the Filters menu together ask of `GET /meetings`. */
export function filtersOfSearch(
  search: Pick<CallsSearch, 'filter'> & ListFilterSearch,
): MeetingFilters {
  const filters: MeetingFilters = { ...filtersOfChip(search.filter) };
  for (const key of [
    'company',
    'participant',
    'topic',
    'series',
    'from',
    'to',
    'language',
  ] as const) {
    const value = search[key];
    if (value !== undefined) filters[key] = value;
  }
  if (search.open) filters.has_open_action_items = true;
  return filters;
}

/** `/meetings/actions?owner=&state=`: "Mine" is the default owner. */
export const actionsSearchSchema = z.object({
  owner: z.enum(['me', 'all']).optional().catch(undefined),
  state: z
    .enum(['suggested', 'accepted', 'dismissed', 'superseded', 'external'])
    .optional()
    .catch(undefined),
});
export type ActionsSearch = z.infer<typeof actionsSearchSchema>;

/** What the Action items table asks of `GET /meetings/action-items`. */
export const filtersOfActions = (search: ActionsSearch): ActionItemFilters => ({
  owner: (search.owner ?? 'me') === 'me' ? 'me' : undefined,
  state: search.state,
});

/** The Recorder and the other sub-pages have no URL state of their own. */
export const emptySearchSchema = z.object({});
