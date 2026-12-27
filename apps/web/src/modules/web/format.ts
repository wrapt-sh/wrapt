import type {
  CompanyPageViews,
  ConsentMode,
  Goal,
  HostEntry,
  MatchFilter,
  MatchOp,
  RuleField,
  VirtualEvent,
  VirtualEventBase,
  VirtualEventRule,
  WebProperty,
} from './types';

/*
 * The words of the Web screens (DT5a D10): the sub-title host, the consent labels, a virtual
 * event's "Fires on" sentence and what a goal matches. Pure and unit-tested.
 */

/** The first production host of a property (an entry without an environment is production). */
export function firstProductionHost(property: Pick<WebProperty, 'hosts' | 'slug'>): string {
  const hosts: readonly HostEntry[] = property.hosts;
  const production = hosts.find((h) => (h.environment ?? 'production') === 'production');
  return (production ?? hosts[0])?.host ?? property.slug;
}

export const MODE_LABEL: Record<ConsentMode, string> = {
  consent_required: 'Consent required',
  exempt_measurement: 'Exempt measurement',
  full: 'Full',
};

export const modeLabel = (mode: string): string =>
  Object.hasOwn(MODE_LABEL, mode) ? MODE_LABEL[mode as ConsentMode] : mode;

/** The consent rows: the region entries as written, then `Elsewhere` for the default mode. */
export function consentRows(
  policy: WebProperty['consent_policy'],
): { label: string; mode: string }[] {
  return [
    ...Object.entries(policy.modes).map(([region, mode]) => ({
      label: region,
      mode: modeLabel(mode),
    })),
    { label: 'Elsewhere', mode: modeLabel(policy.default_mode) },
  ];
}

/**
 * The tracker snippet of a property (PRD-06 section 6). An App property sets `data-mode="app"`, so
 * the tracker uses the app defaults (no autocapture, no forms; ADR-0063) instead of Web mode.
 */
export const trackerSnippet = (browserKey: string, kind: 'web' | 'app' = 'web'): string =>
  `<script async src="/_hx/s.js" data-key="${browserKey}"${kind === 'app' ? ' data-mode="app"' : ''}></script>`;

// ---- options of the editors --------------------------------------------------------------

export const OPERATORS: readonly { value: MatchOp; label: string }[] = [
  { value: 'eq', label: 'is' },
  { value: 'neq', label: 'is not' },
  { value: 'contains', label: 'contains' },
  { value: 'not_contains', label: 'does not contain' },
  { value: 'starts_with', label: 'starts with' },
];

export const RULE_FIELDS: readonly { value: RuleField; label: string }[] = [
  { value: 'data_track', label: 'data-track' },
  { value: 'el_id', label: 'Element id' },
  { value: 'text', label: 'Text' },
  { value: 'form_id', label: 'Form id' },
  { value: 'link_host', label: 'Link host' },
  { value: 'link_path', label: 'Link path' },
  { value: 'path', label: 'Page path' },
];

export const EVENT_TYPES: readonly { value: VirtualEventBase; label: string }[] = [
  { value: '$click', label: 'Click' },
  { value: '$form_submit', label: 'Form submit' },
];

export const MAX_RULES = 10;

// ---- sentences -----------------------------------------------------------------------------

/** How a rule field reads inside `[...]`. */
const SELECTOR_NAME: Record<Exclude<RuleField, 'path'>, string> = {
  data_track: 'data-track',
  el_id: 'id',
  text: 'text',
  form_id: 'form_id',
  link_host: 'link_host',
  link_path: 'link_path',
};

const OP_WORDS: Record<MatchOp, string> = {
  eq: '=',
  neq: 'is not',
  contains: 'contains',
  not_contains: 'does not contain',
  starts_with: 'starts with',
};

const PATH_WORDS: Record<MatchOp, string> = {
  eq: 'on',
  neq: 'not on',
  contains: 'on a path containing',
  not_contains: 'on a path not containing',
  starts_with: 'on a path starting with',
};

const selector = (rule: VirtualEventRule): string => {
  const name = SELECTOR_NAME[rule.field as Exclude<RuleField, 'path'>];
  return rule.op === 'eq'
    ? `[${name}=${rule.value}]`
    : `[${name} ${OP_WORDS[rule.op]} ${rule.value}]`;
};

/**
 * The rule list in words: `Click on [data-track=billing-toggle] on /pricing`,
 * `Form submit with [form_id=webinar]`. The element rules join with "and", then the page rules.
 */
export function firesOn(event: VirtualEventBase, rules: readonly VirtualEventRule[]): string {
  const elements = rules.filter((r) => r.field !== 'path').map(selector);
  const pages = rules
    .filter((r) => r.field === 'path')
    .map((r) => `${PATH_WORDS[r.op]} ${r.value}`);
  const lead = event === '$click' ? 'Click' : 'Form submit';
  const joiner = event === '$click' ? 'on' : 'with';
  return [
    elements.length > 0 ? `${lead} ${joiner} ${elements.join(' and ')}` : lead,
    ...(pages.length > 0 ? [pages.join(' and ')] : []),
  ].join(' ');
}

const filterWords = (f: MatchFilter): string => `${f.field} ${OP_WORDS[f.op]} ${f.value}`;

/** What a goal matches, in words (the Goals panel). `virtualEvents` resolves a slug to its name. */
export function goalMatches(
  goal: Pick<Goal, 'kind' | 'definition'>,
  virtualEvents: readonly Pick<VirtualEvent, 'slug' | 'name'>[] = [],
): string {
  const definition = goal.definition as {
    event?: string;
    filters?: MatchFilter[];
    pattern?: string;
    virtual_event?: string;
  };
  if (goal.kind === 'path') return `Visit ${definition.pattern ?? ''}`;
  if (goal.kind === 'virtual_event') {
    const slug = definition.virtual_event ?? '';
    return `Virtual event ${virtualEvents.find((v) => v.slug === slug)?.name ?? slug}`;
  }
  const filters = definition.filters ?? [];
  return filters.length === 0
    ? `Event ${definition.event ?? ''}`
    : `Event ${definition.event ?? ''} where ${filters.map(filterWords).join(' and ')}`;
}

/** The goals (by name) that point at a virtual event: why archiving it is refused. */
export const goalsUsing = (goals: readonly Goal[], slug: string): Goal[] =>
  goals.filter(
    (g) =>
      g.archived_at == null &&
      g.kind === 'virtual_event' &&
      (g.definition as { virtual_event?: string }).virtual_event === slug,
  );

/** A slug for a name: lower case, `_` between words, starting with a letter, at most 64 characters. */
export function slugOf(name: string): string {
  return name
    .normalize('NFKD')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '_')
    .replace(/^[^a-z]+/, '')
    .replace(/_+$/, '')
    .slice(0, 64)
    .replace(/_+$/, '');
}

export const SLUG_PATTERN = /^[a-z][a-z0-9_]{0,63}$/;

/** The Companies tab's "Last seen" (mockup: `Today 09:12`, `Yesterday`, `Oct 18`), in the property's zone. */
export function lastSeenText(iso: string, timezone: string, now: Date = new Date()): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  const day = (d: Date): string =>
    new Intl.DateTimeFormat('en-CA', { timeZone: timezone }).format(d);
  const midnight = (d: string): number => Date.parse(`${d}T00:00:00Z`);
  const ago = Math.round((midnight(day(now)) - midnight(day(at))) / 86_400_000);
  if (ago === 0) {
    const time = new Intl.DateTimeFormat('en-GB', {
      timeZone: timezone,
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    }).format(at);
    return `Today ${time}`;
  }
  if (ago === 1) return 'Yesterday';
  const sameYear = day(at).slice(0, 4) === day(now).slice(0, 4);
  return new Intl.DateTimeFormat('en-US', {
    timeZone: timezone,
    month: 'short',
    day: 'numeric',
    ...(sameYear ? {} : { year: 'numeric' }),
  }).format(at);
}

/** A company name made from its domain (`vantage-grid.example` is `Vantage Grid`): the name "Add to CRM" posts. */
export function nameFromDomain(domain: string): string {
  const labels = domain
    .toLowerCase()
    .replace(/^www\./, '')
    .split('.')
    .filter((l) => l !== '');
  const SECOND = ['co', 'com', 'org', 'net', 'ac', 'gov'];
  const second = labels[labels.length - 2];
  const base =
    labels.length >= 3 && second !== undefined && SECOND.includes(second)
      ? labels[labels.length - 3]
      : labels.length >= 2
        ? second
        : labels[0];
  return (base ?? domain)
    .split(/[-_]+/)
    .filter((w) => w !== '')
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(' ');
}

/** The Pages column: `path (n×)` for a page viewed more than once, joined by commas. */
export const pagesText = (pages: readonly CompanyPageViews[]): string =>
  pages.map((p) => (p.views > 1 ? `${p.path} (${String(p.views)}×)` : p.path)).join(', ');

/** What the server's `identified_by` values mean (PRD-06 section 6). */
export const IDENTIFIED_LABEL: Record<string, string> = {
  identified: 'Signup',
  account: 'Product account',
};
export const identifiedText = (by: readonly string[]): string =>
  by.map((b) => IDENTIFIED_LABEL[b] ?? b).join(', ');
