import { spendTotalOf } from './currency-model';
import { formatDay, formatMoney } from './model';
import type {
  AdAccount,
  AdConnector,
  AdObject,
  AdUnattributed,
  CampaignImport,
  ImportOverlap,
  ImportReach,
  ImportSource,
  Money,
  SpendSummary,
} from './types';

/*
 * Pure helpers of the Ad import screens (CM6d, ADR-0108; the mockup's `CP_ADST`, `cpAdCard`,
 * `cpAdQueue`, `cpSpendPanel` and `cpFunnelSrc`): connector cards, the worst-status order, token
 * expiry, the mapping queue filters, and the text of the campaign page's by-source and reach rows.
 * No React and no requests. No platform name or list is written here: a card's title is the name
 * the connector catalog gives, else the raw platform string, so a new platform needs no change.
 */

// ---- copy --------------------------------------------------------------------------------

export const NO_CONNECTOR_TITLE = 'No ad connector is connected';
export const NO_CONNECTOR_TEXT =
  'An admin installs an ad connector plugin under Admin, Plugins and connects it under Admin, Integrations. Its ad accounts then appear here, switched off until an admin turns them on.';
export const CONNECT_TEXT = 'Connect in Admin, Integrations';
export const ALL_OFF_TITLE = 'No ad account is switched on';
export const RECONNECT_TEXT = 'Put a new token in Admin, Integrations, then resync.';
/**
 * How often the import reads are read again while the import page is open, and the campaign's ad
 * sources while "Show ad sources" is on (CM6d: bounded polling; a change frame from the server is
 * a follow-up). A hidden tab reads nothing.
 */
export const IMPORT_REFRESH_MS = 60_000;

/** The server resyncs only an account that is on; an account that needs a token reconnects first. */
export const canResync = (status: string): boolean => status === 'active';

// ---- status ------------------------------------------------------------------------------

export type PillVariant = 'run' | 'draft' | 'reauth' | 'bad';
export interface StatusPill {
  label: string;
  variant: PillVariant;
}

const PILL: Readonly<Record<string, StatusPill>> = {
  active: { label: 'On', variant: 'run' },
  off: { label: 'Off', variant: 'draft' },
  needs_reauth: { label: 'Reconnect needed', variant: 'reauth' },
  unavailable: { label: 'Unavailable', variant: 'bad' },
  blocked_currency: { label: 'Other currency', variant: 'bad' },
  needs_setup: { label: 'Needs setup', variant: 'reauth' },
};

/** The pill of an account status; an unknown status shows its own words. */
export const statusPill = (status: string): StatusPill =>
  PILL[status] ?? { label: status, variant: 'draft' };

/** Worst first: what needs a person comes before what is fine. */
const WORST_FIRST: readonly string[] = [
  'needs_reauth',
  'unavailable',
  'needs_setup',
  'blocked_currency',
  'active',
  'off',
];

/** The worst status of the accounts, or `undefined` without accounts. Unknown ones rank last. */
export function worstStatus(accounts: readonly { status: string }[]): string | undefined {
  const rank = (status: string): number => {
    const at = WORST_FIRST.indexOf(status);
    return at === -1 ? WORST_FIRST.length : at;
  };
  let worst: string | undefined;
  for (const { status } of accounts) {
    if (worst === undefined || rank(status) < rank(worst)) worst = status;
  }
  return worst;
}

// ---- dates -------------------------------------------------------------------------------

const DAY_MS = 86_400_000;
const utcDay = (iso: string): number => Date.parse(`${iso.slice(0, 10)}T00:00:00Z`);
/** Whole calendar days from `from` to `to` (UTC dates; each may be a day or an instant). */
const daysBetween = (from: string, to: string): number =>
  Math.round((utcDay(to) - utcDay(from)) / DAY_MS);
const todayOf = (now: Date): string =>
  Number.isNaN(now.getTime()) ? '' : now.toISOString().slice(0, 10);

// ---- token expiry ------------------------------------------------------------------------

/** Within this many days of expiry a card warns (ADR-0108 section 2). */
export const TOKEN_WARN_DAYS = 14;
/** Within this many days the warning is `bad`, else `warn`. */
export const TOKEN_URGENT_DAYS = 3;

export interface TokenExpiry {
  kind: 'expired' | 'soon';
  tone: 'bad' | 'warn';
  /** Calendar days from today to the expiry date; negative once expired. */
  days: number;
  expiresAt: string;
  text: string;
}

/**
 * The earliest token expiry of the accounts, when it has passed (an expired token) or falls within
 * `TOKEN_WARN_DAYS`; `null` otherwise. The day of the expiry is not yet expired.
 */
export function tokenExpiry(
  accounts: readonly Pick<AdAccount, 'token_expires_at'>[],
  now: Date = new Date(),
): TokenExpiry | null {
  let earliest: string | null = null;
  for (const { token_expires_at: at } of accounts) {
    if (at !== null && (earliest === null || Date.parse(at) < Date.parse(earliest))) earliest = at;
  }
  if (earliest === null) return null;
  const days = daysBetween(todayOf(now), earliest);
  const date = formatDay(earliest);
  if (days < 0) {
    return {
      kind: 'expired',
      tone: 'bad',
      days,
      expiresAt: earliest,
      text: `Token expired ${date}. Streams are paused and imported rows are marked stale.`,
    };
  }
  if (days > TOKEN_WARN_DAYS) return null;
  const when =
    days === 0 ? `today, ${date}` : `${date}, in ${String(days)} ${days === 1 ? 'day' : 'days'}`;
  return {
    kind: 'soon',
    tone: days <= TOKEN_URGENT_DAYS ? 'bad' : 'warn',
    days,
    expiresAt: earliest,
    text: `Token expires ${when}. Put a new token in Admin, Integrations before then.`,
  };
}

// ---- platform names ----------------------------------------------------------------------

/** The display name of a platform: the connector catalog's name, else the raw platform string. */
export function platformNamer(
  connectors: readonly Pick<AdConnector, 'platform' | 'name'>[],
): (platform: string) => string {
  const names = new Map<string, string>();
  for (const c of connectors) if (!names.has(c.platform)) names.set(c.platform, c.name);
  return (platform) => names.get(platform) ?? platform;
}

const MONTH_NAMES = [
  'January',
  'February',
  'March',
  'April',
  'May',
  'June',
  'July',
  'August',
  'September',
  'October',
  'November',
  'December',
];

/** "October" from `YYYY-MM`; anything else is given back as it is. */
export function monthName(month: string): string {
  const m = /^\d{4}-(\d{2})$/.exec(month)?.[1];
  return (m === undefined ? undefined : MONTH_NAMES[Number(m) - 1]) ?? month;
}

// ---- unattributed ------------------------------------------------------------------------

/**
 * The latest month of unattributed spend of each platform, in the order the platforms first
 * appear (the read lists the newest month first). Rows of one platform and month in another
 * currency are not summed: the first row is the figure.
 */
export function platformUnattributed(rows: readonly AdUnattributed[]): AdUnattributed[] {
  const latest = new Map<string, AdUnattributed>();
  for (const row of rows) {
    const held = latest.get(row.platform);
    if (held === undefined || row.month > held.month) latest.set(row.platform, row);
  }
  return [...latest.values()];
}

// ---- connector cards ---------------------------------------------------------------------

export interface ConnectorCard {
  platform: string;
  title: string;
  /** `account`: accounts (or a connection) exist; `connect`: installed, not connected, no accounts. */
  state: 'account' | 'connect';
  worst: string | null;
  pill: StatusPill | null;
  accounts: AdAccount[];
  /** Accounts that are on. */
  on: number;
  total: number;
  /** The newest `last_success_at`, or `null` when nothing was imported yet. */
  lastImport: string | null;
  tokenExpiry: TokenExpiry | null;
  /** The status detail of the worst account, when it has one. */
  detail: string | null;
  /** The day of the last import when the platform needs attention (stale, never zero). */
  staleSince: string | null;
  /** A reconnect is needed: the card points an admin to Admin, Integrations. */
  reconnect: boolean;
  unattributed: AdUnattributed | null;
}

/** The earliest last success of the accounts that have one: how long the oldest gap has been. */
const earliest = (accounts: readonly AdAccount[]): string | null => {
  let best: string | null = null;
  for (const { last_success_at: at } of accounts) {
    if (at !== null && (best === null || Date.parse(at) < Date.parse(best))) best = at;
  }
  return best;
};

const newest = (accounts: readonly AdAccount[]): string | null => {
  let best: string | null = null;
  for (const { last_success_at: at } of accounts) {
    if (at !== null && (best === null || Date.parse(at) > Date.parse(best))) best = at;
  }
  return best;
};

/**
 * One card per platform of the union of the connector catalog and the accounts, the connectors
 * first. A platform with no account is drawn only when its connector is installed: as `connect`
 * while it has no connection, else as an empty `account` card. A connector that is not installed
 * and has no accounts has no card.
 */
export function connectorCards(
  connectors: readonly AdConnector[],
  accounts: readonly AdAccount[],
  unattributed: readonly AdUnattributed[],
  now: Date = new Date(),
): ConnectorCard[] {
  const name = platformNamer(connectors);
  const platforms: string[] = [];
  for (const p of [...connectors.map((c) => c.platform), ...accounts.map((a) => a.platform)]) {
    if (!platforms.includes(p)) platforms.push(p);
  }
  const latest = platformUnattributed(unattributed);
  const cards: ConnectorCard[] = [];
  for (const platform of platforms) {
    const own = accounts.filter((a) => a.platform === platform);
    const listed = connectors.filter((c) => c.platform === platform);
    const installed = listed.some((c) => c.installed);
    const connected = listed.some((c) => c.connected);
    if (own.length === 0 && !installed) continue;
    const state = own.length === 0 && !connected ? 'connect' : 'account';
    const worst = worstStatus(own) ?? null;
    const last = newest(own);
    // Stale since the earliest last success of the accounts that stopped, not of a healthy one.
    const stopped = own.filter((a) => a.status === 'needs_reauth' || a.status === 'unavailable');
    const stale = earliest(stopped);
    const detail = own.find((a) => a.status === worst && a.status_detail !== '')?.status_detail;
    cards.push({
      platform,
      title: name(platform),
      state,
      worst,
      pill: worst === null ? null : statusPill(worst),
      accounts: own,
      on: own.filter((a) => a.status === 'active').length,
      total: own.length,
      lastImport: last,
      tokenExpiry: tokenExpiry(own, now),
      detail: detail ?? null,
      staleSince: stale === null ? null : stale.slice(0, 10),
      reconnect: worst === 'needs_reauth',
      unattributed: latest.find((u) => u.platform === platform) ?? null,
    });
  }
  return cards;
}

export type ImportPageState = 'none' | 'connect' | 'all-off' | 'ready';

/**
 * The state of the whole page: `none` (no card at all: "No ad connector is connected"), `connect`
 * (cards, but no account yet), `all-off` (accounts, none on) or `ready`.
 */
export function importPageState(cards: readonly ConnectorCard[]): ImportPageState {
  if (cards.length === 0) return 'none';
  const accounts = cards.flatMap((c) => c.accounts);
  if (accounts.length === 0) return 'connect';
  return accounts.some((a) => a.status === 'active') ? 'ready' : 'all-off';
}

// ---- the mapping queue -------------------------------------------------------------------

export const OBJECT_FILTERS = ['queue', 'mapped', 'ignored', 'all'] as const;
export type ObjectFilter = (typeof OBJECT_FILTERS)[number];

export const OBJECT_FILTER_LABEL: Readonly<Record<ObjectFilter, string>> = {
  queue: 'Queue',
  mapped: 'Mapped',
  ignored: 'Ignored',
  all: 'All',
};

const IN_FILTER: Readonly<Record<ObjectFilter, (o: Pick<AdObject, 'state'>) => boolean>> = {
  queue: (o) => o.state === 'unmapped' || o.state === 'ambiguous',
  mapped: (o) => o.state === 'mapped',
  ignored: (o) => o.state === 'ignored',
  all: () => true,
};

export const filterObjects = (objects: readonly AdObject[], filter: ObjectFilter): AdObject[] =>
  objects.filter(IN_FILTER[filter]);

/** How many objects each filter shows (an ignored object is counted under Ignored and All). */
export function filterCounts(objects: readonly AdObject[]): Record<ObjectFilter, number> {
  return {
    queue: filterObjects(objects, 'queue').length,
    mapped: filterObjects(objects, 'mapped').length,
    ignored: filterObjects(objects, 'ignored').length,
    all: objects.length,
  };
}

export interface SuggestionChip {
  campaign: string;
  /** "Suggested MC-4": a suggestion only, never applied without a person. */
  text: string;
  reason: string;
}

export function suggestionChip(object: Pick<AdObject, 'suggestion'>): SuggestionChip | null {
  const { suggestion } = object;
  if (suggestion === undefined || suggestion === null) return null;
  return {
    campaign: suggestion.campaign,
    text: `Suggested ${suggestion.campaign}`,
    reason: suggestion.reason,
  };
}

const NUMBER_WORD: Readonly<Record<number, string>> = { 2: 'two' };

/** Why an ambiguous object is not mapped: the campaign slugs its ads carry. */
export function ambiguousText(object: Pick<AdObject, 'utm_values'>): string {
  const values = object.utm_values ?? [];
  if (values.length === 0) return 'The ad carries more than one campaign slug';
  const count = NUMBER_WORD[values.length] ?? String(values.length);
  return `The ad carries ${count} campaign slugs: ${values.join(', ')}`;
}

/** "Campaign", or "Ad set of <ad campaign>" using the parent's name. */
export function objectKindLabel(object: Pick<AdObject, 'kind' | 'parent_name'>): string {
  if (object.kind !== 'adset') return 'Campaign';
  const parent = object.parent_name ?? null;
  return parent === null || parent === '' ? 'Ad set' : `Ad set of ${parent}`;
}

const HOW: Readonly<Record<string, string>> = {
  manual: 'by a person',
  utm: 'by utm_campaign',
  naming: 'by name',
};

/** Who decided a mapping; an unknown value shows as it is, none as nothing. */
export const mappingHow = (how: string | null): string => (how === null ? '' : (HOW[how] ?? how));

// ---- the campaign page: spend by source --------------------------------------------------

/** An entry the import wrote (not `manual`): read-only on the screen, as the server refuses edits. */
export const isImportedEntry = (entry: { source: string }): boolean => entry.source !== 'manual';

/**
 * The hand entries' sum, in the company currency (the currency of the spend total, else of the
 * first manual entry); entries in another currency are left out. `undefined` when there are none.
 */
export function manualSpend(summary: SpendSummary): Money | undefined {
  const manual = summary.items.filter((e) => !isImportedEntry(e));
  const first = manual[0];
  if (first === undefined) return undefined;
  const currency = spendTotalOf(summary)?.currency ?? first.amount.currency;
  const own = manual.filter((e) => e.amount.currency === currency);
  if (own.length === 0) return undefined;
  return { amount_minor: own.reduce((sum, e) => sum + e.amount.amount_minor, 0), currency };
}

/** "Imported through Oct 19": the last day read for the platform. */
export const importedThroughText = (
  source: Pick<ImportSource, 'imported_through'>,
): string | null =>
  source.imported_through === null
    ? null
    : `Imported through ${formatDay(source.imported_through)}`;

const STALE_WHY: Readonly<Record<string, string>> = {
  needs_reauth: 'the token needs to be renewed',
  unavailable: 'the platform did not answer',
};
const NOT_IMPORTED: Readonly<Record<string, string>> = {
  blocked_currency:
    'Nothing is imported: the account is billed in another currency than the company',
  needs_setup: 'Nothing is imported: the account needs setup in Admin, Integrations',
};

/**
 * What needs a person on a platform's row, whatever its stale date: "Stale since Oct 11: the token
 * needs to be renewed" (or without the date when nothing was ever imported), "Nothing is imported"
 * for another currency or a missing setup; `null` when the data is current or the account is off.
 */
export function staleNote(source: Pick<ImportSource, 'stale_since' | 'status'>): string | null {
  const notImported = NOT_IMPORTED[source.status];
  if (notImported !== undefined) return notImported;
  const why = STALE_WHY[source.status];
  if (source.stale_since === null) {
    return why === undefined ? null : `${why.charAt(0).toUpperCase()}${why.slice(1)}`;
  }
  return `Stale since ${formatDay(source.stale_since)}${why === undefined ? '' : `: ${why}`}`;
}

/** ADR-0108 section 5: restated days of a closed campaign wait for a person. */
export function restatementNotice(
  source: Pick<ImportSource, 'pending_restatements'>,
): string | null {
  const n = source.pending_restatements;
  if (n <= 0) return null;
  return n === 1
    ? '1 restated day waits for a person to apply it'
    : `${String(n)} restated days wait for a person to apply them`;
}

export interface SourceRow {
  key: string;
  label: string;
  manual: boolean;
  spend: Money | undefined;
  impressions: number | null;
  clicks: number | null;
  objects: number | null;
  through: string | null;
  stale: string | null;
  restatements: string | null;
  status: string | null;
}

/** The "By source" rows: manual entries first, then one row per imported platform. */
export function spendSourceRows(
  summary: SpendSummary,
  imported: Pick<CampaignImport, 'sources'>,
  name: (platform: string) => string,
): SourceRow[] {
  return [
    {
      key: 'manual',
      label: 'Manual entries',
      manual: true,
      spend: manualSpend(summary),
      impressions: null,
      clicks: null,
      objects: null,
      through: null,
      stale: null,
      restatements: null,
      status: null,
    },
    ...imported.sources.map((s): SourceRow => ({
      key: s.platform,
      label: name(s.platform),
      manual: false,
      spend: s.spend,
      impressions: s.impressions,
      clicks: s.clicks,
      objects: s.objects,
      through: importedThroughText(s),
      stale: staleNote(s),
      restatements: restatementNotice(s),
      status: s.status,
    })),
  ];
}

/** The notice for a hand entry on a day that was also imported. */
export function overlapNotice(
  overlap: Pick<ImportOverlap, 'amount' | 'date' | 'platform'>,
  name: (platform: string) => string,
): string {
  const platform = name(overlap.platform);
  return `A hand entry of ${formatMoney(overlap.amount)} on ${formatDay(overlap.date)} (${platform}) overlaps ${platform} spend imported for the same dates. Counting both would double the cost.`;
}

// ---- the campaign page: funnel rows ------------------------------------------------------

const count = (n: number): string => n.toLocaleString('en-US');

/** The window the platform reports reach over, in days, counting both ends. */
const windowDays = (r: Pick<ImportReach, 'window_from' | 'window_to'>): number =>
  daysBetween(r.window_from, r.window_to) + 1;

/** The longest window a platform reports reach for (LinkedIn's "latest 92 days"). */
const LATEST_WINDOW_DAYS = 92;

/**
 * The note under a reach figure: "<object> · platform-reported, <bounds>". The words "latest 92
 * days" are added only when the window is exactly 92 days long and the campaign runs longer; else
 * the actual bounds are shown.
 */
export function reachNote(
  reach: ImportReach,
  campaign: { start: string | null; end: string | null },
  now: Date = new Date(),
): string {
  const bounds = `${formatDay(reach.window_from)} to ${formatDay(reach.window_to)}`;
  const approximate = reach.approximate ? ', approximate' : '';
  const base = `${reach.object} · platform-reported${approximate}`;
  const runs =
    campaign.start === null ? 0 : daysBetween(campaign.start, campaign.end ?? todayOf(now)) + 1;
  if (windowDays(reach) === LATEST_WINDOW_DAYS && runs > LATEST_WINDOW_DAYS) {
    return `${base}, latest ${String(LATEST_WINDOW_DAYS)} days (${bounds})`;
  }
  return `${base}, ${bounds}`;
}

export interface FunnelSourceRow {
  key: string;
  label: string;
  value: number | null;
  valueText: string;
  note: string;
}
export interface ReachRow extends FunnelSourceRow {
  available: boolean;
}

/** One row per mapped object, never summed; an unavailable figure reads "Unavailable". */
export function reachRows(
  reach: readonly ImportReach[],
  campaign: { start: string | null; end: string | null },
  name: (platform: string) => string,
  now: Date = new Date(),
): ReachRow[] {
  return reach.map((r) => {
    const key = `${r.platform}:${r.object}:${r.window_from}:${r.window_to}`;
    if (!r.available) {
      return {
        key,
        label: `${name(r.platform)} reach, rest of the ad campaign: unavailable`,
        value: null,
        valueText: 'Unavailable',
        note:
          r.reason === 'ad_set_override'
            ? `${r.object} · an ad set of this ad campaign feeds another campaign, so the rest has no reach figure`
            : `${r.object} · no reach figure for this campaign`,
        available: false,
      };
    }
    return {
      key,
      label: `${name(r.platform)} reach`,
      value: r.reach,
      valueText: count(r.reach),
      note: reachNote(r, campaign, now),
      available: true,
    };
  });
}

/**
 * Impressions per platform. The note never says a platform "reports impressions only": a platform
 * with no reach row just has no reach figure here; one whose only reach row is unavailable (an ad
 * set feeds another campaign) says the rest has none.
 */
export function impressionRows(
  imported: Pick<CampaignImport, 'sources' | 'reach'>,
  name: (platform: string) => string,
): FunnelSourceRow[] {
  return imported.sources.map((s) => {
    const own = imported.reach.filter((r) => r.platform === s.platform);
    const note = own.some((r) => r.available)
      ? 'Platform-reported'
      : own.length > 0
        ? 'Platform-reported; no reach figure for the rest of the ad campaign'
        : 'Platform-reported; no reach figure';
    return {
      key: s.platform,
      label: `${name(s.platform)} impressions`,
      value: s.impressions,
      valueText: count(s.impressions),
      note,
    };
  });
}
