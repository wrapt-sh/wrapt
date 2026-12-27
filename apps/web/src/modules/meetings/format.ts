import type {
  DecisionReason,
  ImportInfo,
  InsightsState,
  MeetingCategory,
  MeetingKind,
  MeetingPlatform,
} from './types';

/*
 * The words for the machine values of Meetings (CC2b G8): pure functions, no React. Durations,
 * platforms, categories, the reasons a meeting is private or not imported, insight states, dates
 * in the mockup's style and the offsets of transcript lines.
 */

// ---------------------------------------------------------------- dates

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

export interface DateOptions {
  /** The reference "now", for Today and Yesterday. Defaults to the clock. */
  now?: Date;
  /** The IANA zone the date is shown in. Defaults to the viewer's. */
  timeZone?: string;
}

const viewerZone = (): string => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    return 'UTC';
  }
};

interface Parts {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  weekday: number;
}

function partsOf(date: Date, timeZone: string): Parts {
  const f = new Intl.DateTimeFormat('en-US', {
    timeZone,
    hourCycle: 'h23',
    year: 'numeric',
    month: 'numeric',
    day: 'numeric',
    hour: 'numeric',
    minute: 'numeric',
    weekday: 'short',
  });
  const get: Record<string, string> = {};
  for (const p of f.formatToParts(date)) get[p.type] = p.value;
  return {
    year: Number(get['year']),
    month: Number(get['month']),
    day: Number(get['day']),
    hour: Number(get['hour']),
    minute: Number(get['minute']),
    weekday: WEEKDAYS.indexOf(get['weekday'] ?? ''),
  };
}

const pad2 = (n: number): string => String(n).padStart(2, '0');
const dayNumber = (p: Parts): number => Math.round(Date.UTC(p.year, p.month - 1, p.day) / 864e5);
const dateText = (p: Parts): string => `${MONTHS[p.month - 1] ?? ''} ${String(p.day)}`;

/** Whole days from today to `iso` in the zone: 0 today, -1 yesterday, 1 tomorrow. */
export function dayDiff(iso: string, options: DateOptions = {}): number {
  const zone = options.timeZone ?? viewerZone();
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return 0;
  return dayNumber(partsOf(at, zone)) - dayNumber(partsOf(options.now ?? new Date(), zone));
}

/** The mockup's `fmtDay`: "Today", "Yesterday", "Tomorrow", "Fri, Oct 23", "Oct 20". */
export function fmtDay(iso: string, options: DateOptions = {}): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  const zone = options.timeZone ?? viewerZone();
  const diff = dayDiff(iso, options);
  if (diff === 0) return 'Today';
  if (diff === -1) return 'Yesterday';
  if (diff === 1) return 'Tomorrow';
  const p = partsOf(at, zone);
  if (Math.abs(diff) < 7) return `${WEEKDAYS[p.weekday] ?? ''}, ${dateText(p)}`;
  return dateText(p);
}

/** "10:05": the clock alone. */
export function fmtClock(iso: string, options: DateOptions = {}): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  const p = partsOf(at, options.timeZone ?? viewerZone());
  return `${pad2(p.hour)}:${pad2(p.minute)}`;
}

/** The mockup's `fmtWhen`: the day, then the clock ("Today 09:14", "Oct 20 10:05"). */
export function fmtWhen(iso: string, options: DateOptions = {}): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  return `${fmtDay(iso, options)} ${fmtClock(iso, options)}`;
}

// ---------------------------------------------------------------- transcript offsets

/** "01:40", or "1:02:05" from an hour on: a line's offset into the call. */
export function fmtOffset(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor(total / 60) % 60;
  const s = total % 60;
  return h > 0 ? `${String(h)}:${pad2(m)}:${pad2(s)}` : `${pad2(m)}:${pad2(s)}`;
}

/**
 * The seconds a search hit's anchor points at: `M-41@00:02:10` is 130. `undefined` for a bare ref,
 * a block anchor or anything else.
 */
export function anchorSeconds(anchor: string | undefined | null): number | undefined {
  const m = /@(?:(\d+):)?(\d{1,2}):(\d{2})$/.exec(anchor ?? '');
  if (!m) return undefined;
  return Number(m[1] ?? 0) * 3600 + Number(m[2]) * 60 + Number(m[3]);
}

// ---------------------------------------------------------------- words

/** "34 min" (whole minutes, at least one); nothing when the length is unknown. */
export function formatDuration(seconds: number | null | undefined): string | undefined {
  if (seconds === null || seconds === undefined) return undefined;
  return `${String(Math.max(1, Math.round(seconds / 60)))} min`;
}

const PLATFORMS: Record<MeetingPlatform, string | undefined> = {
  meet: 'Google Meet',
  zoom: 'Zoom',
  other: 'Other',
  unknown: undefined,
};

/** "Google Meet", "Zoom"; nothing for a platform that is not known. */
export const platformLabel = (platform: MeetingPlatform): string | undefined => PLATFORMS[platform];

const CATEGORIES: Record<MeetingCategory, string | undefined> = {
  company_wide: 'Company-wide',
  one_on_one: '1:1',
  team: 'Team meeting',
  candidate: 'Candidate interview',
  // The CRM relationship of an external meeting's companies (CC3, ADR-0046).
  customer: 'Customer',
  prospect: 'Prospect',
  partner: 'Partner',
  vendor: 'Vendor',
  investor: 'Investor',
  other: undefined,
  unknown: undefined,
};

export const categoryLabel = (category: MeetingCategory): string | undefined =>
  CATEGORIES[category];

const EXTERNAL_CALLS: Partial<Record<MeetingCategory, string>> = {
  prospect: 'Prospect call',
  partner: 'Partner call',
  vendor: 'Vendor call',
  investor: 'Investor call',
};

/**
 * A call with people outside: "Customer call", or "Prospect call" and so on from the CRM
 * relationship the API sets as the category; else the internal category, else "Internal".
 */
export function meetingTypeLabel(m: { kind: MeetingKind; category: MeetingCategory }): string {
  if (m.kind === 'external') return EXTERNAL_CALLS[m.category] ?? 'Customer call';
  return categoryLabel(m.category) ?? 'Internal';
}

const REASONS: Record<DecisionReason, string> = {
  private_event: 'Private calendar event',
  opt_out_marker: 'Marked as not to be recorded',
  one_on_one: 'One-on-one',
  manual_skip: 'Skipped by a participant',
  declined: 'The owner declined the invitation',
  objection: 'A participant objected',
  hosted_by_others: 'Hosted outside the company',
  keyword_rule: 'Matched a private keyword',
  series_rule: 'Set for the whole series',
};

export const reasonLabel = (reason: DecisionReason | null | undefined): string | undefined =>
  reason ? REASONS[reason] : undefined;

/**
 * The pill and the reason of a meeting that is private or was not imported (PRD-03 section 6):
 * nothing for an ordinary import.
 */
export function importNote(
  info: ImportInfo,
): { pill: string; reason: string | undefined } | undefined {
  if (info.decision === 'import') return undefined;
  return {
    pill: info.decision === 'skip' ? 'Not imported' : 'Private',
    reason: reasonLabel(info.reason),
  };
}

/** What a meeting says while its insights are not there; nothing when they are done or absent. */
export function insightsNote(state: InsightsState): string | undefined {
  switch (state) {
    case 'queued':
    case 'running':
    case 'awaiting_classification':
      return 'Processing';
    case 'failed':
      return 'Insights could not be generated';
    case 'waiting_eu_route':
      return 'Insights are not generated for private meetings yet';
    default:
      return undefined;
  }
}

// ---------------------------------------------------------------- grouping

export interface MeetingGroup<T> {
  label: 'Today' | 'This week' | 'Earlier';
  items: T[];
}

/** When a list row happened: it started, else it was scheduled. */
export const meetingTime = (m: {
  started_at?: string | null | undefined;
  scheduled_start?: string | null | undefined;
}): string => m.started_at ?? m.scheduled_start ?? '';

/**
 * The mockup's Today / This week / Earlier groups (this week is the last six days), in the order
 * given; empty groups are left out.
 */
export function groupMeetings<
  T extends {
    started_at?: string | null | undefined;
    scheduled_start?: string | null | undefined;
  },
>(items: readonly T[], options: DateOptions = {}): MeetingGroup<T>[] {
  const groups: MeetingGroup<T>[] = [
    { label: 'Today', items: [] },
    { label: 'This week', items: [] },
    { label: 'Earlier', items: [] },
  ];
  for (const item of items) {
    const when = meetingTime(item);
    const diff = when === '' ? -99 : dayDiff(when, options);
    const bucket = diff >= 0 ? groups[0] : diff >= -6 ? groups[1] : groups[2];
    bucket?.items.push(item);
  }
  return groups.filter((g) => g.items.length > 0);
}

// ---------------------------------------------------------------- text

/**
 * The plain beginning of a Markdown text: headings, list marks and emphasis dropped, cut at a word
 * with an ellipsis when it is longer than `max`.
 */
export function plainExcerpt(markdown: string | null | undefined, max = 180): string {
  const text = (markdown ?? '')
    .replace(/^#{1,6}\s+/gm, '')
    .replace(/^\s*(?:[-*+]|\d+\.)\s+/gm, '')
    .replace(/[*_`>]/g, '')
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\s+/g, ' ')
    .trim();
  if (text.length <= max) return text;
  const cut = text.slice(0, max);
  const space = cut.lastIndexOf(' ');
  return `${(space > max / 2 ? cut.slice(0, space) : cut).trimEnd()}…`;
}

// ---------------------------------------------------------------- sub lines

const PROVIDERS: Record<string, string> = { granola: 'Granola', google: 'Google Calendar' };
const providerName = (provider: string): string => PROVIDERS[provider] ?? provider;

/** "Granola", "Google Calendar"; an unknown provider is shown as it came. */
export const providerLabel = providerName;

const PURPOSES: Record<string, string> = {
  granola: 'The meeting notes your team shares to the Wrapt folder',
  google: 'Calendar events: who was invited, when, and which meetings are private',
};

/** What a connection is for, in one quiet line. */
export const providerPurpose = (provider: string): string => PURPOSES[provider] ?? '';

const CONNECTION_STATES: Record<string, string> = {
  connected: 'Connected',
  not_connected: 'Not connected',
  attention: 'Needs attention',
};

/** The one reading of a connection's state: the Recorder's panel, the sub lines and the header pill use it. */
export const isConnected = (status: string): boolean => status === 'connected';

/** Is Granola, the M0 source of the meetings, connected? */
export const granolaConnected = (
  connections: readonly { provider: string; status: string }[] | undefined,
): boolean => (connections ?? []).some((c) => c.provider === 'granola' && isConnected(c.status));

export const connectionStatusLabel = (status: string): string =>
  CONNECTION_STATES[status] ?? status;

/** What the rules decided for an upcoming meeting, in plain words, with the reason when there is one. */
export function importDecision(info: ImportInfo): { label: string; reason: string | undefined } {
  const label =
    info.decision === 'skip'
      ? 'Not imported'
      : info.decision === 'import'
        ? 'Will import'
        : 'Private';
  return { label, reason: reasonLabel(info.reason) };
}
const joinNames = (names: string[]): string => names.join(' and ');

/**
 * The Recorder's sub line (mockup: "Zoom and Google Meet connected"), for M0's sources: "Granola
 * and Google Calendar connected", with the ones that need attention after a dot. Empty until the
 * status has loaded.
 */
export function recorderSubtitle(
  connections: readonly { provider: string; status: string }[] | undefined,
): string {
  if (connections === undefined) return '';
  const named = (status: string): string[] =>
    connections.filter((c) => c.status === status).map((c) => providerName(c.provider));
  const connected = named('connected');
  const attention = named('attention');
  const head = connected.length > 0 ? `${joinNames(connected)} connected` : 'Nothing connected yet';
  if (attention.length === 0) return head;
  const tail = `${joinNames(attention)} ${attention.length > 1 ? 'need' : 'needs'} attention`;
  return connected.length > 0 ? `${head} · ${tail}` : tail;
}

/** The Calls sub line (mockup: "9 recorded · Zoom and Google Meet connected"). */
export function callsSubtitle(
  recorded: number,
  more: boolean,
  connections: readonly { provider: string; status: string }[] | undefined,
): string {
  const count = `${String(recorded)}${more ? '+' : ''} recorded`;
  return connections === undefined ? count : `${count} · ${recorderSubtitle(connections)}`;
}

// ---------------------------------------------------------------- search words

/** The mockup's search terms: the text lower-cased and split on spaces. */
export const searchTerms = (q: string | undefined): string[] =>
  (q ?? '').toLowerCase().split(/\s+/).filter(Boolean);

export interface TextPart {
  text: string;
  hit: boolean;
}

/**
 * The mockup's `hlText`: `text` cut into the parts that match a term (case-insensitive; a term of
 * one letter marks nothing) and the rest.
 */
export function highlightParts(text: string, terms: readonly string[]): TextPart[] {
  const usable = terms.filter((t) => t.length > 1);
  if (usable.length === 0 || text === '') return [{ text, hit: false }];
  const pattern = new RegExp(
    `(${usable.map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')})`,
    'ig',
  );
  const parts: TextPart[] = [];
  let at = 0;
  for (const m of text.matchAll(pattern)) {
    const index = m.index;
    if (index > at) parts.push({ text: text.slice(at, index), hit: false });
    parts.push({ text: m[0], hit: true });
    at = index + m[0].length;
  }
  if (at < text.length) parts.push({ text: text.slice(at), hit: false });
  return parts.length > 0 ? parts : [{ text, hit: false }];
}

// ---------------------------------------------------------------- the details rail

/** The rail's date: "Tue, Oct 20, 2026", and whether it is today (the rail adds "· today"). */
export function railDate(iso: string, options: DateOptions = {}): { text: string; today: boolean } {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return { text: iso, today: false };
  const p = partsOf(at, options.timeZone ?? viewerZone());
  return {
    text: `${WEEKDAYS[p.weekday] ?? ''}, ${dateText(p)}, ${String(p.year)}`,
    today: dayDiff(iso, options) === 0,
  };
}

/** "10:00–10:42": the start and, when the length is known, the end. */
export function timeRange(
  iso: string,
  durationSeconds: number | null | undefined,
  options: DateOptions = {},
): string {
  const start = fmtClock(iso, options);
  if (durationSeconds === null || durationSeconds === undefined) return start;
  const end = fmtClock(
    new Date(new Date(iso).getTime() + durationSeconds * 1000).toISOString(),
    options,
  );
  return `${start}–${end}`;
}

/**
 * An action item's due date, quietly: "Due Oct 23" (the words as said go in `title`), or the
 * phrase alone when the date is not known. Nothing when neither is.
 */
export function fmtDue(
  date: string | null | undefined,
  phrase: string | null | undefined,
): { text: string; title?: string } | undefined {
  const m = /^\d{4}-(\d{2})-(\d{2})$/.exec(date ?? '');
  const month = m ? MONTHS[Number(m[1]) - 1] : undefined;
  const said = phrase?.trim();
  if (m && month) {
    return {
      text: `Due ${month} ${String(Number(m[2]))}`,
      ...(said ? { title: said } : {}),
    };
  }
  return said ? { text: `Due ${said}` } : undefined;
}

const ACTION_STATES: Record<string, string> = {
  suggested: 'Suggested',
  accepted: 'Accepted',
  dismissed: 'Dismissed',
  external: 'Outside the team',
  superseded: 'Replaced',
};

/** The state of an action item in plain words. */
export const actionStateLabel = (state: string): string => ACTION_STATES[state] ?? state;

const TASK_STATUSES: Record<string, string> = {
  suggested: 'Suggested',
  backlog: 'Backlog',
  todo: 'To do',
  in_progress: 'In progress',
  in_review: 'In review',
  done: 'Done',
  canceled: 'Canceled',
};

/** A task's status in Tasks' words; an unknown value is shown as it came. */
/** Where last time's item stands, from the insights' reading of this meeting (M2). */
export const followUpLabel = (status: string | null | undefined): string | undefined =>
  status === 'done'
    ? 'Done'
    : status === 'still_open'
      ? 'Still open'
      : status === 'dropped'
        ? 'Dropped'
        : undefined;

export const taskStatusLabel = (status: string): string => TASK_STATUSES[status] ?? status;

/** A CRM relationship as the rail's faint "stage" label ("Customer", "Prospect"). */
export const relationshipLabel = (relationship: MeetingCategory | null | undefined): string =>
  (relationship ? categoryLabel(relationship) : undefined) ?? 'Company';

const squash = (text: string): string => text.toLowerCase().replace(/[^a-z0-9]/g, '');

/**
 * The organisation of an outside participant: the CRM company of the meeting whose name is the
 * one of the email's domain ("northwind.example" is Northwind), else the domain itself. The API's
 * participant carries no company, so the match is by name.
 */
export function organisationOf(
  email: string | null | undefined,
  companies: readonly { name: string }[],
): string | undefined {
  const domain = orgOf(email);
  if (!domain) return undefined;
  const label = squash(domain.split('.')[0] ?? '');
  if (label.length > 1) {
    const hit = companies.find((c) => squash(c.name).startsWith(label));
    if (hit) return hit.name;
  }
  return domain;
}

/** The company behind an outside participant: the domain of the email, when there is one. */
export function orgOf(email: string | null | undefined): string | undefined {
  const at = (email ?? '').lastIndexOf('@');
  return at > 0 && at < (email?.length ?? 0) - 1 ? email?.slice(at + 1) : undefined;
}

/**
 * The headings of a Markdown text moved down so the shallowest one is at least `minLevel` (the
 * meeting title is the page's h2, so a summary starts at h3). Code blocks are left alone.
 */
export function demoteHeadings(markdown: string, minLevel = 3): string {
  const lines = markdown.split('\n');
  let fenced = false;
  const levels: number[] = [];
  const marks = lines.map((line) => {
    if (/^\s*(```|~~~)/.test(line)) fenced = !fenced;
    const m = fenced ? null : /^(#{1,6})\s/.exec(line);
    if (m?.[1]) levels.push(m[1].length);
    return m?.[1]?.length;
  });
  const shallowest = Math.min(...levels);
  if (levels.length === 0 || shallowest >= minLevel) return markdown;
  const shift = minLevel - shallowest;
  return lines
    .map((line, i) => {
      const level = marks[i];
      return level === undefined
        ? line
        : `${'#'.repeat(Math.min(6, level + shift))}${line.slice(level)}`;
    })
    .join('\n');
}

/**
 * Drops the first block of a Markdown text when it is a heading that repeats the meeting title
 * (Granola notes and the seed start that way); the page already shows the title. Other headings
 * stay.
 */
export function dropTitleHeading(markdown: string, title: string): string {
  const m = /^\s*#{1,6}[ \t]+(.*?)[ \t]*#*[ \t]*(?:\n|$)/.exec(markdown);
  if (m?.[1] === undefined || m[1].trim().toLowerCase() !== title.trim().toLowerCase())
    return markdown;
  return markdown
    .slice(m[0].length)
    .replace(/^\s*\n/, '')
    .replace(/^\n+/, '');
}
