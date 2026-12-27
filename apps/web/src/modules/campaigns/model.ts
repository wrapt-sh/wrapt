import {
  CAMPAIGN_STATUSES,
  CAMPAIGN_TYPES,
  LIFECYCLE_ACTIONS,
  STOP_REASONS,
  type AllowedAction,
  type Campaign,
  type CampaignStatus,
  type CampaignType,
  type Guard,
  type LifecycleAction,
  type Money,
  type QueryFilter,
  type StopReason,
} from './types';

/*
 * Pure helpers of the Campaigns screens: labels and colours (the mockup's `CP_ST` and `CP_TYPES`),
 * the board columns, the filter to the `q` language (ADR-0004), guard messages, money and dates,
 * slug rules and action availability. No React and no requests, so each rule has a unit test.
 */

// ---- labels and colours ------------------------------------------------------------------

export const STATUS_LABEL: Readonly<Record<CampaignStatus, string>> = {
  draft: 'Draft',
  planned: 'Planned',
  live: 'Live',
  paused: 'Paused',
  stopped: 'Stopped',
  completed: 'Completed',
  measuring: 'Measuring',
  closed: 'Closed',
};

/** The mockup's pill tone per status (`CP_ST[status][1]`); an empty tone is the plain pill. */
export const STATUS_TONE: Readonly<Record<CampaignStatus, string>> = {
  draft: 'draft',
  planned: 'sched',
  live: 'run',
  paused: 'idle',
  stopped: '',
  completed: 'done',
  measuring: 'accent',
  closed: 'done',
};

export const TYPE_LABEL: Readonly<Record<CampaignType, string>> = {
  thought_leadership: 'Thought leadership',
  paid_ads: 'Paid ads',
  webinar: 'Webinar',
  event: 'Event',
  outreach: 'Outreach',
  content: 'Content',
  partnership: 'Partnership',
  pr: 'PR',
  launch: 'Launch',
  referral: 'Referral',
  other: 'Other',
};

/** The mockup's type colours (`CP_TYPES[type].c`), as CSS values over the design tokens. */
export const TYPE_COLOR: Readonly<Record<CampaignType, string>> = {
  thought_leadership: 'var(--s1)',
  paid_ads: 'var(--s2)',
  webinar: 'var(--s3)',
  event: 'var(--s4)',
  outreach: 'var(--s5)',
  content: 'var(--s6)',
  // The mockup's four extra hues, mixed from the series tokens so no colour value leaves tokens.css.
  partnership: 'color-mix(in oklab, var(--s1) 50%, var(--s3))',
  pr: 'color-mix(in oklab, var(--s1) 50%, var(--s5))',
  launch: 'color-mix(in oklab, var(--s2) 50%, var(--s5))',
  referral: 'color-mix(in oklab, var(--s3) 50%, var(--s4))',
  other: 'var(--fg-3)',
};

export const STOP_REASON_LABEL: Readonly<Record<StopReason, string>> = {
  goal_met_early: 'Goal met early',
  not_performing: 'Not performing',
  budget: 'Budget',
  out_of_capacity: 'Out of capacity',
  strategy_change: 'Strategy change',
  other: 'Other',
};

export const statusLabel = (status: CampaignStatus): string => STATUS_LABEL[status];
export const typeLabel = (type: CampaignType): string => TYPE_LABEL[type];
export const stopReasonLabel = (reason: StopReason): string => STOP_REASON_LABEL[reason];

export const STATUS_OPTIONS: readonly { value: CampaignStatus; label: string }[] =
  CAMPAIGN_STATUSES.map((value) => ({ value, label: STATUS_LABEL[value] }));
export const TYPE_OPTIONS: readonly { value: CampaignType; label: string }[] = CAMPAIGN_TYPES.map(
  (value) => ({ value, label: TYPE_LABEL[value] }),
);
export const STOP_REASON_OPTIONS: readonly { value: StopReason; label: string }[] =
  STOP_REASONS.map((value) => ({ value, label: STOP_REASON_LABEL[value] }));

// ---- board -------------------------------------------------------------------------------

export type BoardColumnKey = 'planning' | 'live' | 'paused' | 'measuring' | 'closed';

export interface BoardColumnDef {
  key: BoardColumnKey;
  label: string;
  /** The statuses the column holds, which is also the server-side filter of its query. */
  statuses: readonly CampaignStatus[];
}

/** Draft and planned, Live, Paused, Measuring (also stopped and completed), Closed. */
export const BOARD_COLUMNS: readonly BoardColumnDef[] = [
  { key: 'planning', label: 'Draft and planned', statuses: ['draft', 'planned'] },
  { key: 'live', label: 'Live', statuses: ['live'] },
  { key: 'paused', label: 'Paused', statuses: ['paused'] },
  { key: 'measuring', label: 'Measuring', statuses: ['stopped', 'completed', 'measuring'] },
  { key: 'closed', label: 'Closed', statuses: ['closed'] },
];

export function boardColumnOf(status: CampaignStatus): BoardColumnKey {
  const column = BOARD_COLUMNS.find((c) => c.statuses.includes(status));
  if (!column) throw new Error(`No board column for status ${status}`);
  return column.key;
}

// ---- filters to the q language -----------------------------------------------------------

export interface CampaignFilters {
  status?: readonly CampaignStatus[] | undefined;
  type?: readonly CampaignType[] | undefined;
  /** A user id; the select's "Everyone" is `undefined`. */
  owner?: string | undefined;
  channels?: readonly string[] | undefined;
  /** Words matched against key and name. */
  text?: string | undefined;
}

/** A value of the DSL: bare when it is plain, quoted (with `\"` and `\\` escaped) otherwise. */
export function dslValue(value: string): string {
  return /^[A-Za-z0-9_@.\-:]+$/.test(value) ? value : `"${value.replace(/["\\]/g, '\\$&')}"`;
}

/**
 * The `q` text of a filter (ADR-0004): `status:live,paused type:paid_ads owner:<id>
 * channels:LinkedIn "free text"`. A comma is OR within a field; fields are ANDed. `undefined`
 * means no filter, so the request carries no `q`.
 */
export function filtersToQuery(filters: CampaignFilters): string | undefined {
  const parts: string[] = [];
  const list = (field: string, values: readonly string[] | undefined) => {
    const clean = (values ?? []).filter((v) => v.trim() !== '');
    if (clean.length > 0) parts.push(`${field}:${clean.map(dslValue).join(',')}`);
  };
  list('status', filters.status);
  list('type', filters.type);
  if (filters.owner !== undefined && filters.owner !== '') {
    parts.push(`owner:${dslValue(filters.owner)}`);
  }
  list('channels', filters.channels);
  const text = filters.text?.trim();
  if (text) parts.push(...text.split(/\s+/).map(dslValue));
  return parts.length === 0 ? undefined : parts.join(' ');
}

/**
 * The same filters as the structured query's `text` and `filter` (`POST /campaigns:query`): the
 * conditions are ANDed, a list is an `in` (OR within the field).
 */
export function filtersToQueryParts(filters: CampaignFilters): {
  text?: string;
  filter?: QueryFilter;
} {
  const all: QueryFilter[] = [];
  const list = (
    field: string,
    op: 'in' | 'contains_any',
    values: readonly string[] | undefined,
  ) => {
    const clean = (values ?? []).filter((v) => v.trim() !== '');
    if (clean.length > 0) all.push({ field, op, value: clean });
  };
  list('status', 'in', filters.status);
  list('type', 'in', filters.type);
  if (filters.owner !== undefined && filters.owner !== '')
    all.push({ field: 'owner', op: 'eq', value: filters.owner });
  list('channels', 'contains_any', filters.channels);
  const text = filters.text?.trim();
  return {
    ...(text ? { text } : {}),
    ...(all.length > 0 ? { filter: { and: all } } : {}),
  };
}

// ---- guards and errors -------------------------------------------------------------------

/** One readable line per guard of `campaigns.guard_failed` (CM1 section 4). */
export const GUARD_MESSAGE: Readonly<Record<Guard, string>> = {
  owner: 'Choose an owner first.',
  dates: 'Set a start date, and an end date after it.',
  channels: 'Add at least one channel, or the campaign cannot be planned.',
  goal: 'Set a primary goal before launching.',
  slug: 'Give the campaign a slug of 3 to 40 letters, digits or dashes.',
  tracking: 'Add a tracked link, or explain why no tracked link applies.',
  reason: 'A reason is required.',
  verdict: 'A verdict is required to close the campaign.',
  readouts: 'Every readout window must be taken or waived first.',
};

export const guardMessage = (guard: Guard): string => GUARD_MESSAGE[guard];

/** Titles of the other `campaigns.*` errors a form shows next to the field (never raw codes). */
export const ERROR_MESSAGE: Readonly<Record<string, string>> = {
  'campaigns.closed': 'This campaign is closed and read-only.',
  'campaigns.slug_taken': 'That slug is already used by another campaign.',
  'campaigns.slug_locked':
    'The slug is locked once the campaign has a tracked link or has started.',
  'campaigns.goal_reason_required':
    'Changing the goal after launch needs a reason. The previous goal stays visible on the page.',
  'campaigns.invalid_transition': 'This action is not available in the current status.',
  'campaigns.unknown_metric': 'That metric is not in the catalog.',
  'campaigns.unknown_person': 'That person was not found.',
  'campaigns.link_code_taken': 'That link code is already taken.',
  'campaigns.not_admin': 'Only an admin can do this.',
  'campaigns.agent_unsupported': 'Agents cannot do this yet. Ask a person.',
  'campaigns.window_not_ready': 'This readout window is not ready yet.',
  'campaigns.partner_exists': 'This person is already a partner in this campaign.',
  'campaigns.partner_stage_needs_access':
    'Record the access first: Access granted needs a trial or plan on record.',
  'campaigns.partner_link_exists': 'This partner already has a tracked link.',
  'campaigns.feedback_space_missing':
    'The product feedback space does not exist yet. Ask an admin to create it.',
  'campaigns.lead_exists': 'This person already has an active manual link to this campaign.',
  'campaigns.evidence_required': 'A manual link needs evidence: what you saw, a quote or a link.',
  'campaigns.person_erased': 'This person was erased and cannot be linked.',
  'campaigns.alias_conflict': 'That answer already belongs to another campaign.',
  'campaigns.override_reason_required': 'Overriding the computed result needs a reason.',
  'campaigns.unmeasured_metric':
    'That metric cannot be measured per person, so it needs the observational model.',
  'campaigns.lookback_out_of_range': 'The lookback must be between 1 and 180 days.',
  'campaigns.currency_mismatch':
    'This amount is not in the company currency. Use the currency shown next to the field.',
  'campaigns.unknown_experiment': 'That A/B test was not found, or you cannot read it.',
  'campaigns.currency_rows_differ':
    'Some budgets or spend rows are in another currency. Correct them first; they are listed below.',
};

// ---- money and dates ---------------------------------------------------------------------

const SYMBOL: Readonly<Record<string, string>> = { USD: '$', EUR: '€', GBP: '£' };

/** `$1,500` for whole amounts, `$1,500.50` with minor units; other currencies get their code. */
export function formatMoney(money: Money): string {
  const major = money.amount_minor / 100;
  const text = major.toLocaleString('en-US', {
    minimumFractionDigits: Number.isInteger(major) ? 0 : 2,
    maximumFractionDigits: 2,
  });
  const symbol = SYMBOL[money.currency];
  return symbol === undefined ? `${text} ${money.currency}` : `${symbol}${text}`;
}

/** The amount in minor units for a typed number of major units (`12.5` is `1250`). */
export const toMinor = (major: number): number => Math.round(major * 100);

/** The budget meter: spent against planned (same currency), or `undefined` when there is none. */
export function burnRatio(spent: Money | undefined, planned: Money | null): number | undefined {
  if (!planned || planned.amount_minor <= 0) return undefined;
  return spent !== undefined && spent.currency === planned.currency
    ? spent.amount_minor / planned.amount_minor
    : undefined;
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

/** "Oct 21" from `YYYY-MM-DD` or an ISO instant (read in UTC). */
export function formatDay(iso: string): string {
  const [, , m, d] = /^(\d{4})-(\d{2})-(\d{2})/.exec(iso) ?? [];
  if (!m || !d) return iso;
  return `${MONTHS[Number(m) - 1] ?? ''} ${String(Number(d))}`;
}

/** "Oct 6 – Nov 20"; an open end reads "Oct 6 – open", a draft without dates "No dates". */
export function formatRange(start: string | null, end: string | null): string {
  if (!start) return end ? `Until ${formatDay(end)}` : 'No dates';
  return `${formatDay(start)} – ${end ? formatDay(end) : 'open'}`;
}

/** "Oct 21, 2026" for dates in another year than `now`, otherwise "Oct 21". */
export function formatDayYear(iso: string, now: Date = new Date()): string {
  const year = Number(iso.slice(0, 4));
  return year === now.getUTCFullYear() ? formatDay(iso) : `${formatDay(iso)}, ${String(year)}`;
}

// ---- slug --------------------------------------------------------------------------------

export const SLUG_MIN = 3;
export const SLUG_MAX = 40;

/** The slug of a name: lower case, runs of other characters become one dash, trimmed to 40. */
export function slugify(text: string, max: number = SLUG_MAX): string {
  return text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, max)
    .replace(/-+$/, '');
}

export const isValidSlug = (slug: string): boolean =>
  slug.length >= SLUG_MIN && slug.length <= SLUG_MAX && /^[a-z0-9-]+$/.test(slug);

/** The form's message for a typed slug, or `undefined` when it is acceptable. */
export function slugError(slug: string): string | undefined {
  if (slug === '') return undefined;
  if (!/^[a-z0-9-]+$/.test(slug)) return 'Use lower case letters, digits and dashes only.';
  if (slug.length < SLUG_MIN) return `Use at least ${String(SLUG_MIN)} characters.`;
  if (slug.length > SLUG_MAX) return `Use at most ${String(SLUG_MAX)} characters.`;
  return undefined;
}

/**
 * The slug is locked once a tracked link exists or the campaign has left draft and planned
 * (CMP-FR-01); the UI cannot see links here, so the caller passes whether any exist.
 */
export function slugLocked(campaign: Pick<Campaign, 'status'>, hasLinks: boolean): boolean {
  return hasLinks || (campaign.status !== 'draft' && campaign.status !== 'planned');
}

// ---- actions -----------------------------------------------------------------------------

export const ACTION_LABEL: Readonly<Record<LifecycleAction, string>> = {
  plan: 'Plan',
  launch: 'Launch',
  pause: 'Pause',
  resume: 'Resume',
  stop: 'Stop',
  complete: 'Mark completed',
  measure: 'Measure',
  reopen: 'Reopen',
};

const isLifecycle = (action: AllowedAction): action is LifecycleAction =>
  (LIFECYCLE_ACTIONS as readonly string[]).includes(action);

/** The lifecycle buttons of a campaign, in display order; other packages' actions are left out. */
export function lifecycleActions(campaign: Pick<Campaign, 'allowed_actions'>): LifecycleAction[] {
  const allowed = campaign.allowed_actions.filter(isLifecycle);
  return LIFECYCLE_ACTIONS.filter((a) => allowed.includes(a));
}

export const isClosed = (campaign: Pick<Campaign, 'status'>): boolean =>
  campaign.status === 'closed';

export interface Viewer {
  id: string;
  role: 'admin' | 'member' | 'guest';
}

/**
 * R5: who may edit on the client: an admin, the owner or a team member, and never a closed
 * campaign. The server stays the authority (a 403 is shown as a read-only toast).
 */
export function canEdit(
  campaign: Pick<Campaign, 'status' | 'owner' | 'team'>,
  viewer: Viewer,
): boolean {
  if (isClosed(campaign) || viewer.role === 'guest') return false;
  if (viewer.role === 'admin') return true;
  return campaign.owner.id === viewer.id || campaign.team.some((p) => p.id === viewer.id);
}

/**
 * The mockup's budget bar turns warn above 85 % and bad above 100 % (`cpPage`), where the shared
 * Meter uses 60 % and 90 %. These classes override the fill colour to match the mockup.
 */
export const budgetMeterClass = (ratio: number | undefined): string =>
  ratio === undefined
    ? ''
    : ratio > 1
      ? '[&>i]:bg-bad'
      : ratio > 0.85
        ? '[&>i]:bg-warn'
        : '[&>i]:bg-s1';
