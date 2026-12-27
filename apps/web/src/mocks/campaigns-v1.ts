import { http, HttpResponse, type HttpHandler } from 'msw';
import { FIXTURE_TEMPLATES } from './campaigns-fixtures';
import type { MeasureLead } from './campaigns-measure-fixtures';
import {
  AB_TESTS,
  ATTENDEE_DIRECTORY,
  campaignsV1,
  companyCurrency,
  findTemplate,
  isKnownMetric,
  setMockCompanyCurrency,
  templateMetricLabel,
  type ExperimentRec,
  type HoldoutRec,
  type TemplateRec,
} from './campaigns-v1-fixtures';
import {
  addDays,
  commit,
  invalid,
  isAdmin,
  json,
  mockCampaigns,
  moduleProblem,
  nowIso,
  record,
  todayIso,
  touch,
  userRef,
  withCampaign,
  type Json,
  type Money,
  type Rec,
} from './campaigns';
import {
  authenticate,
  authenticateUnsafe,
  etag,
  expectedVersion,
  jsonBody,
  object,
  problem,
  roleOf,
  versionConflict,
  type Authed,
} from './http';

/**
 * CM7a's Campaigns V1 routes (CM7b T1): the company currency read (rows in another
 * currency for an admin only), the calendar and the portfolio (both worked out from the campaigns
 * of `campaigns.ts` for the type, status, owner and date filters), the attendee import with its
 * dry run, the holdout and A/B link (`GET`, and `POST :setExperiment` with `If-Match`; one action
 * links, replaces and clears), the currency preview (`?currency=`) and change (`POST
 * currency:change`, admin, refused with `409 campaigns.currency_rows_differ` while rows differ)
 * and the template editor (`GET`, `POST`, `PATCH` with `If-Match`, `DELETE`; a template has a
 * `funnel_emphasis`). The currency itself lives in `campaigns-v1-fixtures.ts`:
 * `setMockCompanyCurrency` is what the change calls. The
 * existing spend, create and patch handlers refuse money in another currency with `422
 * campaigns.currency_mismatch`.
 *
 * Registered before `campaignHandlers`: `/campaigns/currency` and `/campaigns/calendar` would
 * otherwise read as a campaign key.
 *
 * Choices where the contract is silent: an attendee `row` is the 1-based number of the data row
 * (the header is not counted); the person reference of an item is the campaign owner reference
 * the list uses (id, handle, name); a guest sees no campaigns, as in the list.
 */

const MAX_RANGE_DAYS = 800;
const MAX_CSV_BYTES = 1024 * 1024;
const MAX_CSV_ROWS = 2000;
const TYPES = FIXTURE_TEMPLATES.map((t) => t.type);
const FUNNEL_STAGE_KEYS: readonly string[] = [
  'spend',
  'reach',
  'engagement',
  'leads',
  'qualified',
  'pipeline',
  'won',
];
const CAVEAT =
  'Influenced numbers are not additive across campaigns: a person can be influenced by several.';

const isDate = (value: string | null): value is string =>
  value !== null &&
  /^\d{4}-\d{2}-\d{2}$/.test(value) &&
  !Number.isNaN(Date.parse(`${value}T00:00:00Z`)) &&
  new Date(`${value}T00:00:00Z`).toISOString().slice(0, 10) === value;
const dayCount = (from: string, to: string): number =>
  Math.round((Date.parse(`${to}T00:00:00Z`) - Date.parse(`${from}T00:00:00Z`)) / 86_400_000);
const dayOf = (timestamp: string | null): string | null =>
  timestamp === null ? null : timestamp.slice(0, 10);
const notAdmin = (): Response =>
  moduleProblem(403, 'campaigns.not_admin', 'Only an admin can do this');

// ---- currency ------------------------------------------------------------------------------

const MAX_ROWS = 200;

const CURRENCY_CODE = /^[A-Z]{3}$/;

/** The read of `currency` (the company's), listing the rows that differ from `target` for an admin. */
function currencyDto(auth: Authed, target: string = companyCurrency()): Json {
  const currency = companyCurrency();
  if (!isAdmin(auth)) return { currency, other_currency_rows: null };
  const campaigns = [...mockCampaigns.items.values()]
    .filter((r) => r.budget !== null && r.budget.currency !== target)
    .sort((a, b) => a.number - b.number)
    .map((r) => ({ key: r.key, name: r.name, budget: r.budget }));
  const spend = [...mockCampaigns.items.values()]
    .sort((a, b) => a.number - b.number)
    .flatMap((r) =>
      r.spend
        .filter((s) => s.amount.currency !== target)
        .map((s) => ({ campaign_key: r.key, spend_id: s.id, date: s.date, amount: s.amount })),
    );
  return {
    currency,
    other_currency_rows: {
      campaigns: campaigns.slice(0, MAX_ROWS),
      spend: spend.slice(0, MAX_ROWS),
      truncated: campaigns.length > MAX_ROWS || spend.length > MAX_ROWS,
    },
  };
}

// ---- calendar and portfolio ----------------------------------------------------------------

interface RangeQuery {
  from: string | null;
  to: string | null;
  types: string[];
  statuses: string[];
  owners: string[];
}

/** Reads and checks `from`, `to` and the repeatable filters; a 422 for a bad one. */
function rangeQuery(request: Request, required: boolean): RangeQuery | Response {
  const params = new URL(request.url).searchParams;
  const from = params.get('from');
  const to = params.get('to');
  if (required && (from === null || to === null))
    return problem(422, 'validation_failed', 'from and to are required');
  if ((from !== null && !isDate(from)) || (to !== null && !isDate(to)))
    return problem(422, 'validation_failed', 'from and to must be dates (YYYY-MM-DD)');
  if (from !== null && to !== null) {
    if (to < from) return problem(422, 'validation_failed', 'to must not be before from');
    if (dayCount(from, to) > MAX_RANGE_DAYS)
      return problem(
        422,
        'validation_failed',
        `The range is at most ${String(MAX_RANGE_DAYS)} days`,
      );
  }
  return {
    from,
    to,
    types: params.getAll('type'),
    statuses: params.getAll('status'),
    owners: params.getAll('owner'),
  };
}

/** Campaigns the caller sees, in the range and the filters, ordered by start then key. */
function inRange(q: RangeQuery, auth: Authed): Rec[] {
  if (roleOf(auth) === 'guest') return [];
  return [...mockCampaigns.items.values()]
    .filter((r) => q.to === null || r.start <= q.to)
    .filter((r) => q.from === null || r.end === null || r.end >= q.from)
    .filter((r) => q.types.length === 0 || q.types.includes(r.type))
    .filter((r) => q.statuses.length === 0 || q.statuses.includes(r.status))
    .filter((r) => q.owners.length === 0 || q.owners.includes(r.owner))
    .sort((a, b) => a.start.localeCompare(b.start) || a.number - b.number);
}

const within = (q: RangeQuery, date: string): boolean =>
  (q.from === null || date >= q.from) && (q.to === null || date <= q.to);

interface Marker {
  kind: string;
  date: string;
  label: string;
  window: string | null;
}
interface Pin {
  kind: string;
  date: string;
  label: string;
  partner_key: string;
}

function markersOf(rec: Rec, q: RangeQuery): Marker[] {
  const all: Marker[] = [];
  const launched = dayOf(rec.launched_at);
  const stopped = dayOf(rec.stopped_at);
  if (launched) {
    all.push({ kind: 'launch', date: launched, label: 'Launch', window: null });
    all.push({
      kind: 'readout',
      date: addDays(launched, 30),
      label: '30-day readout',
      window: 'launch_30',
    });
    all.push({
      kind: 'readout',
      date: addDays(launched, 90),
      label: '90-day readout',
      window: 'launch_90',
    });
  }
  if (stopped) {
    all.push({ kind: 'stop', date: stopped, label: 'Stop', window: null });
    all.push({
      kind: 'readout',
      date: addDays(stopped, 30),
      label: '30-day readout after stop',
      window: 'stop_30',
    });
    all.push({
      kind: 'readout',
      date: addDays(stopped, 90),
      label: '90-day readout after stop',
      window: 'stop_90',
    });
  }
  const goal = rec.goals.at(-1);
  if (goal) all.push({ kind: 'goal_due', date: goal.due_date, label: 'Goal due', window: null });
  return all.filter((m) => within(q, m.date)).sort((a, b) => a.date.localeCompare(b.date));
}

function pinsOf(rec: Rec, q: RangeQuery): Pin[] {
  const all: Pin[] = [];
  for (const p of rec.partners) {
    const who = p.person.name;
    if (p.access?.granted_at)
      all.push({
        kind: 'access_start',
        date: p.access.granted_at,
        label: `${who}: access starts`,
        partner_key: p.id,
      });
    if (p.access?.expires_at)
      all.push({
        kind: 'access_expiry',
        date: p.access.expires_at,
        label: `${who}: access ends`,
        partner_key: p.id,
      });
    for (const d of p.deliverables)
      if (d.published_on)
        all.push({
          kind: 'published',
          date: d.published_on,
          label: `${who}: ${d.title}`,
          partner_key: p.id,
        });
  }
  return all.filter((pin) => within(q, pin.date)).sort((a, b) => a.date.localeCompare(b.date));
}

function calendarDto(q: RangeQuery, auth: Authed): Json {
  return {
    from: q.from,
    to: q.to,
    today: todayIso(),
    items: inRange(q, auth).map((r) => ({
      key: r.key,
      name: r.name,
      type: r.type,
      status: r.status,
      owner: userRef(r.owner),
      start: r.start,
      end: r.end,
      markers: markersOf(r, q),
      pins: pinsOf(r, q),
    })),
    undated: 0,
  };
}

interface Figures {
  campaigns: number;
  live: number;
  spend: Money | null;
  budget_planned: Money | null;
  leads: number;
  cost_per_lead: Money | null;
  pipeline: Money | null;
  won: number;
  goal_attainment: number | null;
}

const activeLeadKeys = (rec: Rec): string[] =>
  (mockCampaigns.measure.leads.get(rec.key) ?? [])
    .filter((l) => l.bases.length === 0 || l.bases.some((b) => b.retracted_at === null))
    .map((l) => l.person_key);

const inCompany = (m: Money | null | undefined): Money | null =>
  m && m.currency === companyCurrency() ? m : null;

/** Entries dated in the range, in the company currency; `null` without any (never zero). */
function spendIn(rec: Rec, q: RangeQuery): Money | null {
  const rows = rec.spend.filter(
    (s) => s.amount.currency === companyCurrency() && within(q, s.date),
  );
  return rows.length === 0
    ? null
    : {
        amount_minor: rows.reduce((total, s) => total + s.amount.amount_minor, 0),
        currency: companyCurrency(),
      };
}

/** The goal's attainment `min(1.5, current / target)`; `null` when it cannot be measured. */
function attainment(rec: Rec): number | null {
  const goal = rec.goals.at(-1);
  const current = mockCampaigns.measure.fixtures.get(rec.key)?.current;
  if (!goal || goal.target <= 0 || current === undefined || current === null) return null;
  return Math.min(1.5, current / goal.target);
}

function figuresOf(recs: Rec[], q: RangeQuery): Figures {
  const currency = companyCurrency();
  const spends = recs.map((r) => spendIn(r, q));
  const spend = spends.filter((m): m is Money => m !== null);
  const budgets = recs.map((r) => inCompany(r.budget)).filter((m): m is Money => m !== null);
  // A person counts once, however many campaigns influenced them.
  const people = new Set(recs.flatMap(activeLeadKeys));
  const fixtures = recs.map((r) => mockCampaigns.measure.fixtures.get(r.key));
  const pipelines = fixtures
    .flatMap((f) => f?.pipeline ?? [])
    .filter((m) => m.currency === currency);
  const goals = recs.map(attainment).filter((n): n is number => n !== null);
  const sum = (list: Money[]): Money | null =>
    list.length === 0
      ? null
      : { amount_minor: list.reduce((total, m) => total + m.amount_minor, 0), currency };
  const spendTotal = sum(spend);
  return {
    campaigns: recs.length,
    live: recs.filter((r) => r.status === 'live').length,
    spend: spendTotal,
    budget_planned: sum(budgets),
    leads: people.size,
    cost_per_lead:
      spendTotal && people.size > 0
        ? { amount_minor: Math.round(spendTotal.amount_minor / people.size), currency }
        : null,
    pipeline: sum(pipelines),
    won: fixtures.reduce((total, f) => total + (f?.won ?? 0), 0),
    goal_attainment:
      goals.length === 0 ? null : goals.reduce((total, n) => total + n, 0) / goals.length,
  };
}

function portfolioDto(q: RangeQuery, auth: Authed): Json | Response {
  const recs = inRange(q, auth);
  if (recs.length > MAX_ROWS)
    return problem(422, 'invalid_input', 'Choose a narrower range: more than 200 campaigns');
  const types = TYPES.filter((t) => recs.some((r) => r.type === t));
  return {
    from: q.from,
    to: q.to,
    currency: companyCurrency(),
    totals: figuresOf(recs, q),
    by_type: types.map((type) => ({
      type,
      figures: figuresOf(
        recs.filter((r) => r.type === type),
        q,
      ),
    })),
    rows: recs.map((r) => {
      const decision = r.verdict?.['decision'];
      return {
        key: r.key,
        name: r.name,
        type: r.type,
        status: r.status,
        owner: userRef(r.owner),
        verdict: typeof decision === 'string' ? decision : null,
        figures: figuresOf([r], q),
      };
    }),
    caveat: CAVEAT,
  };
}

// ---- attendee import -----------------------------------------------------------------------

/** One CSV record: a field in double quotes may hold commas and doubled quotes. */
function csvCells(line: string): string[] {
  const cells: string[] = [];
  let cell = '';
  let quoted = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line.charAt(i);
    if (quoted) {
      if (ch === '"' && line.charAt(i + 1) === '"') {
        cell += '"';
        i += 1;
      } else if (ch === '"') quoted = false;
      else cell += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === ',') {
      cells.push(cell.trim());
      cell = '';
    } else cell += ch;
  }
  cells.push(cell.trim());
  return cells;
}

const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

interface ImportOutcome {
  rows: number;
  linked: { row: number; person_key: string; name: string }[];
  already_linked: { row: number; person_key: string; name: string }[];
  suggested: { row: number; email: string; name: string | null }[];
  invalid: { row: number; reason: string }[];
}

function readAttendees(csv: string, rec: Rec): ImportOutcome | Response {
  const lines = csv.split(/\r?\n/).filter((l) => l.trim() !== '');
  const header = (lines[0] ? csvCells(lines[0]) : []).map((h) => h.toLowerCase());
  const emailAt = header.indexOf('email');
  if (emailAt < 0) return invalid('/csv', 'The CSV needs a header row with an email column');
  const nameAt = header.indexOf('name');
  const data = lines.slice(1);
  if (data.length > MAX_CSV_ROWS)
    return invalid('/csv', `At most ${String(MAX_CSV_ROWS)} rows per import`);
  const known = new Set(
    (mockCampaigns.measure.leads.get(rec.key) ?? [])
      .filter((l) => l.bases.some((b) => b.retracted_at === null))
      .map((l) => l.person_key),
  );
  const out: ImportOutcome = {
    rows: data.length,
    linked: [],
    already_linked: [],
    suggested: [],
    invalid: [],
  };
  const seen = new Set<string>();
  for (const [index, line] of data.entries()) {
    const row = index + 1;
    const cells = csvCells(line);
    const email = (cells[emailAt] ?? '').toLowerCase();
    const name = nameAt >= 0 ? (cells[nameAt] ?? '') : '';
    if (email === '') out.invalid.push({ row, reason: 'missing_email' });
    else if (!EMAIL.test(email)) out.invalid.push({ row, reason: 'bad_email' });
    else if (seen.has(email)) out.invalid.push({ row, reason: 'duplicate_in_file' });
    else {
      seen.add(email);
      const person = ATTENDEE_DIRECTORY.get(email);
      if (!person) out.suggested.push({ row, email, name: name === '' ? null : name });
      else if (known.has(person.person_key)) out.already_linked.push({ row, ...person });
      else out.linked.push({ row, ...person });
    }
  }
  return out;
}

const hasText = (value: unknown, max: number): value is string =>
  typeof value === 'string' && value.trim().length >= 1 && value.trim().length <= max;

function importAttendees(request: Request, key: string): Promise<Response> {
  const contentType = request.headers.get('Content-Type') ?? '';
  return withCampaign(request, key, true, async ({ auth, rec }) => {
    if (!contentType.includes('json'))
      return problem(415, 'unsupported_media_type', 'Send a JSON body');
    if (request.headers.get('x-mock-no-pii') === '1')
      return problem(403, 'forbidden', 'Importing attendees needs the CRM personal data class');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (typeof body['csv'] !== 'string') return invalid('/csv', 'csv must be text');
    if (body['csv'].length > MAX_CSV_BYTES) return invalid('/csv', 'The CSV is at most 1 MiB');
    if (!hasText(body['source_label'], 200))
      return invalid('/source_label', 'source_label is 1 to 200 characters');
    const rawUrl = body['url'] ?? null;
    if (rawUrl !== null && (typeof rawUrl !== 'string' || !/^https?:\/\/\S+$/.test(rawUrl)))
      return invalid('/url', 'url must be an http(s) address or null');
    const url: string | null = rawUrl;
    if (typeof body['dry_run'] !== 'boolean')
      return invalid('/dry_run', 'dry_run must be true or false');
    const outcome = readAttendees(body['csv'], rec);
    if (outcome instanceof Response) return outcome;
    const label = body['source_label'].trim();
    if (!body['dry_run'] && outcome.linked.length > 0) {
      const leads = mockCampaigns.measure.leads.get(rec.key) ?? [];
      const at = nowIso();
      for (const person of outcome.linked) {
        const basis = {
          basis: 'event_import' as const,
          evidence: { text: `Attendee of ${label}`, url, quote: null },
          created_by: auth.user.user.id,
          at,
          retracted_at: null,
          retract_reason: null,
        };
        const existing = leads.find((l) => l.person_key === person.person_key);
        if (existing) existing.bases.push(basis);
        else
          leads.push({
            person_key: person.person_key,
            name: person.name,
            company: null,
            bases: [basis],
            models: [],
            first_touch_at: null,
            last_touch_at: null,
            touch_count: 0,
          } satisfies MeasureLead);
      }
      mockCampaigns.measure.leads.set(rec.key, leads);
      commit(rec, 'updated');
      record(
        rec,
        auth,
        'attendees_imported',
        `Imported attendees into [[${rec.key}]]: ${String(outcome.linked.length)} linked`,
      );
    }
    return json({ dry_run: body['dry_run'], ...outcome, erased: 0 });
  });
}

// ---- holdout and A/B link ------------------------------------------------------------------

const experimentOf = (rec: Rec): ExperimentRec =>
  campaignsV1.experiments.get(rec.key) ?? { ab_key: null, holdout: null };

function experimentDto(rec: Rec): Json {
  const { ab_key, holdout } = experimentOf(rec);
  const test = ab_key === null ? undefined : AB_TESTS[ab_key];
  return {
    ab:
      ab_key !== null && test
        ? { key: ab_key, title: test.title, status: test.status, url: `/ab/${ab_key}` }
        : null,
    holdout,
    lift: test?.lift ? { ...test.lift, level: 0.95, label: 'causal' } : null,
    lift_unavailable: test && !test.lift ? (test.unavailable ?? 'no_results') : null,
  };
}

const respondExperiment = (rec: Rec): Response =>
  HttpResponse.json(experimentDto(rec), {
    headers: { 'Cache-Control': 'no-store', ...etag(rec.version) },
  });

const wholeNumber = (value: unknown, min: number, max: number): value is number =>
  typeof value === 'number' && Number.isInteger(value) && value >= min && value <= max;

function holdoutFrom(value: unknown): HoldoutRec | Response {
  if (!object(value)) return invalid('/holdout', 'holdout must be an object');
  if (!hasText(value['audience'], 500))
    return invalid('/holdout/audience', 'audience is 1 to 500 characters');
  if (!wholeNumber(value['size_pct'], 1, 50))
    return invalid('/holdout/size_pct', 'size_pct is a whole number from 1 to 50');
  if (!wholeNumber(value['duration_days'], 1, 365))
    return invalid('/holdout/duration_days', 'duration_days is a whole number from 1 to 365');
  const note = value['note'] ?? null;
  if (note !== null && typeof note !== 'string') return invalid('/holdout/note', 'Use text');
  return {
    audience: value['audience'].trim(),
    size_pct: value['size_pct'],
    duration_days: value['duration_days'],
    note: note === '' ? null : note,
  };
}

// ---- template editor -----------------------------------------------------------------------

function templateDto(t: TemplateRec): Json {
  return {
    id: t.id,
    type: t.type,
    label: t.label,
    channels: t.channels,
    funnel_emphasis: t.funnel_emphasis,
    goal_suggestion:
      t.goal_metric === null
        ? null
        : {
            metric_key: t.goal_metric,
            label: templateMetricLabel(t.goal_metric),
            measurable: true,
          },
    milestone_tasks: t.milestone_tasks,
    sections: t.sections,
    built_in: t.built_in,
    version: t.version,
    updated_at: t.updated_at,
  };
}

const respondTemplate = (t: TemplateRec, status = 200): Response =>
  HttpResponse.json(templateDto(t), {
    status,
    headers: { 'Cache-Control': 'no-store', ...etag(t.version) },
  });

type TemplateFields = Partial<Omit<TemplateRec, 'id' | 'built_in' | 'version' | 'updated_at'>>;

const textList = (value: unknown, max: number, field: string): string[] | Response => {
  if (!Array.isArray(value) || value.length > max)
    return invalid(`/${field}`, `${field} is a list of at most ${String(max)} items`);
  const items: string[] = [];
  for (const [index, item] of value.entries()) {
    if (typeof item !== 'string' || item.trim() === '' || item.length > 300)
      return invalid(`/${field}/${String(index)}`, 'Enter text of 1 to 300 characters');
    items.push(item.trim());
  }
  return items;
};

/** Checks the template fields of a body; every field is optional when `partial`. */
function templateFields(body: Json, partial: boolean): TemplateFields | Response {
  const out: TemplateFields = {};
  const need = (field: string): boolean => !partial && !(field in body);
  if ('type' in body || need('type')) {
    if (typeof body['type'] !== 'string' || !TYPES.includes(body['type']))
      return invalid('/type', 'Unknown campaign type');
    out.type = body['type'];
  }
  if ('label' in body || need('label')) {
    if (!hasText(body['label'], 100)) return invalid('/label', 'label is 1 to 100 characters');
    out.label = body['label'].trim();
  }
  for (const [field, max] of [
    ['channels', 20],
    ['milestone_tasks', 30],
    ['sections', 30],
  ] as const) {
    if (!(field in body) && !need(field)) continue;
    if (!(field in body)) {
      out[field] = [];
      continue;
    }
    const list = textList(body[field], max, field);
    if (list instanceof Response) return list;
    out[field] = list;
  }
  if ('funnel_emphasis' in body || need('funnel_emphasis')) {
    const emphasis = body['funnel_emphasis'] ?? null;
    if (emphasis === null) out.funnel_emphasis = null;
    else if (typeof emphasis === 'string' && FUNNEL_STAGE_KEYS.includes(emphasis))
      out.funnel_emphasis = emphasis;
    else return invalid('/funnel_emphasis', 'Use a funnel stage or leave it empty');
  }
  if ('goal_suggestion' in body || need('goal_suggestion')) {
    const goal = body['goal_suggestion'] ?? null;
    if (goal === null) out.goal_metric = null;
    else {
      const metric = object(goal) ? goal['metric_key'] : undefined;
      if (typeof metric !== 'string')
        return invalid('/goal_suggestion/metric_key', 'metric_key is required');
      if (!isKnownMetric(metric))
        return moduleProblem(422, 'campaigns.unknown_metric', 'That metric is not in the catalog', {
          errors: [
            { pointer: '/goal_suggestion/metric_key', code: 'unknown_metric', message: metric },
          ],
        });
      out.goal_metric = metric;
    }
  }
  return out;
}

async function templateWrite(
  request: Request,
  run: (auth: Authed, body: Json) => Response,
): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  if (!isAdmin(auth)) return notAdmin();
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  return run(auth, body);
}

// ---- handlers ------------------------------------------------------------------------------

export const campaignV1Handlers: HttpHandler[] = [
  http.get('/api/v1/campaigns/currency', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const target = new URL(request.url).searchParams.get('currency');
    if (target !== null && !CURRENCY_CODE.test(target))
      return invalid('/currency', 'Use a three-letter currency code in capitals');
    return json(currencyDto(auth, target ?? undefined));
  }),
  http.post('/api/v1/campaigns/currency\\:change', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (!isAdmin(auth)) return notAdmin();
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const target = body['currency'];
    if (typeof target !== 'string' || !CURRENCY_CODE.test(target))
      return invalid('/currency', 'Use a three-letter currency code in capitals');
    const rows = currencyDto(auth, target);
    const differ = rows['other_currency_rows'] as { campaigns: unknown[]; spend: unknown[] };
    if (differ.campaigns.length > 0 || differ.spend.length > 0)
      return moduleProblem(
        409,
        'campaigns.currency_rows_differ',
        'Some rows are in another currency',
        {
          detail: `${String(differ.campaigns.length + differ.spend.length)} rows differ from ${target}`,
        },
      );
    setMockCompanyCurrency(target);
    return json(currencyDto(auth));
  }),
  http.get('/api/v1/campaigns/calendar', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const q = rangeQuery(request, true);
    return q instanceof Response ? q : json(calendarDto(q, auth));
  }),
  http.get('/api/v1/campaigns/portfolio', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const q = rangeQuery(request, false);
    if (q instanceof Response) return q;
    const dto = portfolioDto(q, auth);
    return dto instanceof Response ? dto : json(dto);
  }),
  http.post<{ key: string }>('/api/v1/campaigns/:key/attendees\\:import', ({ request, params }) =>
    importAttendees(request, params.key),
  ),
  http.get<{ key: string }>('/api/v1/campaigns/:key/experiment', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => respondExperiment(rec)),
  ),
  http.post<{ key: string }>('/api/v1/campaigns/:key\\:setExperiment', ({ request, params }) =>
    withCampaign(request, params.key, true, async ({ auth, rec }) => {
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const version = expectedVersion(request);
      if (version instanceof Response) return version;
      if (version !== undefined && version !== rec.version)
        return versionConflict({ ...experimentDto(rec), version: rec.version });
      const abKey = body['ab_key'] ?? null;
      const holdout = body['holdout'] ?? null;
      if (abKey !== null && typeof abKey !== 'string') return invalid('/ab_key', 'Use a test key');
      if (abKey !== null && holdout !== null)
        return invalid('/ab_key', 'Link a test or define a holdout, not both');
      if (abKey !== null && !(abKey in AB_TESTS))
        return moduleProblem(422, 'campaigns.unknown_experiment', 'That A/B test was not found', {
          errors: [{ pointer: '/ab_key', code: 'unknown_experiment', message: abKey }],
        });
      const checked = holdout === null ? null : holdoutFrom(holdout);
      if (checked instanceof Response) return checked;
      if (abKey === null && checked === null) campaignsV1.experiments.delete(rec.key);
      else campaignsV1.experiments.set(rec.key, { ab_key: abKey, holdout: checked });
      touch(rec);
      commit(rec, 'updated');
      record(
        rec,
        auth,
        'experiment_updated',
        abKey !== null
          ? `Linked [[${abKey}]] to [[${rec.key}]]`
          : checked !== null
            ? `Defined a holdout for [[${rec.key}]]`
            : `Cleared the holdout or A/B link of [[${rec.key}]]`,
      );
      return respondExperiment(rec);
    }),
  ),
  // Templates.
  http.get('/api/v1/campaigns/templates', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return json(campaignsV1.templates.map(templateDto));
  }),
  http.post('/api/v1/campaigns/templates', ({ request }) =>
    templateWrite(request, (_auth, body) => {
      const fields = templateFields(body, false);
      if (fields instanceof Response) return fields;
      const n = campaignsV1.nextTemplate;
      campaignsV1.nextTemplate += 1;
      const made: TemplateRec = {
        id: `tpl-custom-${String(n)}`,
        type: fields.type ?? 'other',
        label: fields.label ?? '',
        channels: fields.channels ?? [],
        funnel_emphasis: fields.funnel_emphasis ?? null,
        goal_metric: fields.goal_metric ?? null,
        milestone_tasks: fields.milestone_tasks ?? [],
        sections: fields.sections ?? [],
        built_in: false,
        version: 1,
        updated_at: nowIso(),
      };
      campaignsV1.templates.push(made);
      return respondTemplate(made, 201);
    }),
  ),
  http.patch<{ id: string }>('/api/v1/campaigns/templates/:id', ({ request, params }) =>
    templateWrite(request, (_auth, body) => {
      const found = findTemplate(params.id);
      if (!found) return problem(404, 'not_found', 'Template not found');
      const version = expectedVersion(request);
      if (version instanceof Response) return version;
      if (version !== undefined && version !== found.version)
        return versionConflict({ ...templateDto(found), version: found.version });
      if ('type' in body && body['type'] !== found.type)
        return invalid('/type', 'The type of a template cannot change');
      const fields = templateFields(body, true);
      if (fields instanceof Response) return fields;
      Object.assign(found, fields);
      found.version += 1;
      found.updated_at = nowIso();
      return respondTemplate(found);
    }),
  ),
  http.delete<{ id: string }>('/api/v1/campaigns/templates/:id', ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (!isAdmin(auth)) return notAdmin();
    const found = findTemplate(params.id);
    if (!found) return problem(404, 'not_found', 'Template not found');
    if (found.built_in)
      return moduleProblem(409, 'campaigns.template_built_in', 'A built-in template stays');
    if ([...mockCampaigns.items.values()].some((r) => r.templateId === found.id))
      return moduleProblem(
        409,
        'campaigns.template_in_use',
        'A campaign was made from this template',
      );
    campaignsV1.templates = campaignsV1.templates.filter((t) => t.id !== found.id);
    return new HttpResponse(null, { status: 204, headers: { 'Cache-Control': 'no-store' } });
  }),
];
