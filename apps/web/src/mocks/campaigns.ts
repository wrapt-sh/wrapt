import type { ProblemDocument } from '@wrapt/api-client/query';
import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import {
  CAMPAIGN_METRICS,
  CAMPAIGN_PEOPLE,
  FIXTURE_CAMPAIGNS,
  FIXTURE_PARTNERS,
  FIXTURE_TEMPLATES,
  MOCK_CAMPAIGN_CURRENCY,
  PARTNER_COMPANIES,
  PARTNER_DIRECTORY,
  type FixtureCampaign,
  type FixturePartner,
  type FixturePerson,
} from './campaigns-fixtures';
import { buildMeasureState, type MeasureState } from './campaigns-measure-fixtures';
import { resetCampaignsImport } from './campaigns-import-fixtures';
import { companyCurrency, findTemplate, resetCampaignsV1 } from './campaigns-v1-fixtures';
import { MOCK_USERS, findMockUser } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  expectedVersion,
  jsonBody,
  listParams,
  object,
  pageLimit,
  problem,
  roleOf,
  versionConflict,
  type Authed,
} from './http';
import { commitChange } from './realtime';
import { readMockTask } from './tasks';

/**
 * `/api/v1/campaigns*` for `pnpm dev:mock` and the tests (CM2 W1): a stateful fake of the CM1
 * contract (section 4 as amended by section 9) over the mockup's fictional campaigns MC-1 to
 * MC-8. Lists with the text DSL, sort, group and cursor paging; create from a template; the
 * lifecycle state machine with its guards, `allowed_actions`, `If-Match` and the closed-campaign
 * conflict; goals with history; tracked links and the UTM builder; spend with history and burn;
 * the task index; the built-in templates. A request with the header `x-mock-principal: agent`
 * is an agent: commitments answer `202` with a proposal, spend writes are refused.
 *
 * Partners (CM4): the five fictional bloggers of MC-1 with stages, access, deliverables, reach,
 * feedback and history, and every partner route (list, create, detail, patch, delete, move,
 * record access, create link, feedback and its routing) with the server's errors: `409
 * campaigns.partner_exists`, `422 campaigns.partner_stage_needs_access`, `409
 * campaigns.partner_link_exists`, `409 campaigns.feedback_space_missing`, `412` on a stale
 * `If-Match`, `409 campaigns.closed`. An agent cannot delete or record access. Sign-ups per link
 * do not exist, so `traffic.signups` is always `null`.
 *
 * The task index lives in this mock. It does not create tasks in the Tasks mock: task keys start
 * at T-900, so they cannot clash with its fixtures.
 */

export type Json = Record<string, unknown>;

const STATUSES = [
  'draft',
  'planned',
  'live',
  'paused',
  'stopped',
  'completed',
  'measuring',
  'closed',
] as const;
type Status = (typeof STATUSES)[number];
const TYPES = FIXTURE_TEMPLATES.map((t) => t.type);
const STOP_REASONS = [
  'goal_met_early',
  'not_performing',
  'budget',
  'out_of_capacity',
  'strategy_change',
  'other',
];
const ACTIONS = [
  'plan',
  'launch',
  'pause',
  'resume',
  'stop',
  'complete',
  'measure',
  'reopen',
] as const;
type Action = (typeof ACTIONS)[number];

export interface Money {
  amount_minor: number;
  currency: string;
}
interface GoalRec {
  version: number;
  metric_key: string;
  metric_name: string;
  metric_version: number | null;
  model: string;
  target: number;
  direction: 'up' | 'down';
  due_date: string;
  window_days: number;
  secondary: unknown[];
  guardrails: unknown[];
  set_by: string;
  reason: string | null;
  set_at: string;
}
interface LinkRec {
  code: string;
  destination_url: string;
  utm_source: string;
  utm_medium: string;
  utm_campaign: string;
  utm_content: string;
  utm_term: string | null;
  channel: string;
  placement: string;
  partner_ref: string | null;
  archived: boolean;
  url: string;
  created_at: string;
}
interface SpendRec {
  id: string;
  date: string;
  amount: Money;
  channel: string | null;
  note: string | null;
  invoice_url: string | null;
  created_by: string;
  history: { at: string; by: string; from: Json; to: Json }[];
  created_at: string;
  version: number;
}
interface TaskRec {
  task_key: string;
  title: string;
  status: string;
  owner: string | null;
  due_date: string | null;
  updated_at: string;
}
export interface Rec {
  number: number;
  key: string;
  id: string;
  version: number;
  slug: string;
  name: string;
  type: string;
  status: Status;
  owner: string;
  team: string[];
  visibility: 'org' | 'restricted';
  start: string;
  end: string | null;
  budget: Money | null;
  audience: string;
  channels: string[];
  description: string | null;
  assets: { url: string; title: string; kind: string }[];
  templateId: string | null;
  launched_at: string | null;
  stopped_at: string | null;
  stop: { reason: string; note: string | null; by: string; at: string } | null;
  paused_note: string | null;
  closed_at: string | null;
  verdict: Json | null;
  goals: GoalRec[];
  not_trackable_reason: string | null;
  links: LinkRec[];
  spend: SpendRec[];
  tasks: TaskRec[];
  partners: PartnerRec[];
  created_at: string;
  updated_at: string;
}

type AccessRec = NonNullable<FixturePartner['access']>;
interface DeliverableRec {
  id: string;
  kind: string;
  title: string;
  status: string;
  url: string | null;
  due: string | null;
  published_on: string | null;
}
interface FeedbackRec {
  id: string;
  quote: string;
  source: string;
  created_by: string;
  created_at: string;
  task_key: string | null;
  product_feedback: boolean;
  product_note_key: string | null;
}
interface PartnerEventRec {
  id: string;
  kind: string;
  at: string;
  actor: string;
  by_agent: boolean;
  detail: string;
  from_stage: string | null;
  to_stage: string | null;
}
interface PartnerRec {
  id: string;
  version: number;
  person: { key: string | null; name: string };
  company: { key: string; name: string } | null;
  outlet: string;
  outlet_url: string | null;
  stage: string;
  stage_since: string;
  access: AccessRec | null;
  deliverables: DeliverableRec[];
  reach: { audience: number; as_of: string; source: string } | null;
  fee: Money | null;
  value_given: Money | null;
  link_code: string | null;
  visits: number | null;
  leads: number;
  lead_persons: { key: string | null; name: string }[];
  notes: string;
  feedback: FeedbackRec[];
  events: PartnerEventRec[];
  created_at: string;
  updated_at: string;
}

// ---- people ------------------------------------------------------------------------------

const knownPeople = (): FixturePerson[] => [
  ...Object.values(CAMPAIGN_PEOPLE),
  ...MOCK_USERS.map((u) => ({
    id: u.user.id,
    name: u.user.display_name,
    handle: u.user.handle,
  })),
];
const personById = (id: string): FixturePerson | undefined =>
  knownPeople().find((p) => p.id === id);
export const userRef = (id: string): FixturePerson =>
  personById(id) ?? { id, name: 'Unknown person', handle: '@unknown' };

// ---- state -------------------------------------------------------------------------------

const uuid = (prefix: string, n: number): string =>
  `0198c00${prefix}-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;

export const mockCampaigns: {
  items: Map<string, Rec>;
  nextNumber: number;
  nextTask: number;
  nextSpend: number;
  nextProposal: number;
  nextPartner: number;
  nextFeedback: number;
  nextEvent: number;
  nextDeliverable: number;
  nextPerson: number;
  nextNote: number;
  /** Whether the product feedback space exists; `:sendToProduct` needs it. */
  feedbackSpace: boolean;
  /** A log of the changes by campaign key. No endpoint reads it: CM1 has no per-entity activity read. */
  activity: Map<string, ActivityRec[]>;
  nextActivity: number;
  /** The measurement data (CM3b): leads, aliases, the unmapped queue, readouts and the analytics inputs. */
  measure: MeasureState;
} = {
  items: new Map(),
  nextNumber: 9,
  nextTask: 900,
  nextSpend: 1,
  nextProposal: 40,
  nextPartner: 1,
  nextFeedback: 1,
  nextEvent: 1,
  nextDeliverable: 1,
  nextPerson: 60,
  nextNote: 300,
  feedbackSpace: true,
  activity: new Map(),
  nextActivity: 1,
  measure: buildMeasureState(),
};

interface ActivityRec {
  id: string;
  kind: string;
  summary: string;
  notable: boolean;
  actor: string;
  at: string;
  data: Json;
}

export const nowIso = (): string => new Date().toISOString();
export const todayIso = (): string => nowIso().slice(0, 10);
export const addDays = (iso: string, days: number): string =>
  new Date(Date.parse(`${iso}T00:00:00Z`) + days * 86_400_000).toISOString().slice(0, 10);

const slugify = (text: string): string =>
  text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40)
    .replace(/-+$/, '');

function buildUrl(
  destination: string,
  params: {
    source: string;
    medium: string;
    campaign: string;
    content: string;
    term: string | null;
  },
): string {
  const url = new URL(destination);
  for (const key of [...url.searchParams.keys()]) {
    if (key.startsWith('utm_')) url.searchParams.delete(key);
  }
  url.searchParams.set('utm_source', params.source.toLowerCase());
  url.searchParams.set('utm_medium', params.medium.toLowerCase());
  url.searchParams.set('utm_campaign', params.campaign.toLowerCase());
  url.searchParams.set('utm_content', params.content.toLowerCase());
  if (params.term) url.searchParams.set('utm_term', params.term.toLowerCase());
  return url.toString();
}

function goalFrom(
  rec: { owner: string },
  version: number,
  fixture: { metric_key: string; target: number; due_date: string; window_days: number },
  setAt: string,
  reason: string | null,
): GoalRec {
  return {
    version,
    metric_key: fixture.metric_key,
    metric_name: CAMPAIGN_METRICS[fixture.metric_key] ?? fixture.metric_key,
    metric_version: null,
    model: 'last_non_direct',
    target: fixture.target,
    direction: 'up',
    due_date: fixture.due_date,
    window_days: fixture.window_days,
    secondary: [],
    guardrails: [],
    set_by: rec.owner,
    reason,
    set_at: setAt,
  };
}

function partnerFromFixture(rec: Rec, f: FixturePartner, index: number): PartnerRec {
  const person = PARTNER_DIRECTORY.find((p) => p.key === f.person);
  const base = rec.number * 1000 + index * 20;
  const companyName = f.company === null ? undefined : PARTNER_COMPANIES[f.company];
  return {
    id: uuid('2', base),
    version: 1,
    person: { key: f.person, name: person?.name ?? 'Erased partner' },
    company:
      f.company !== null && companyName !== undefined
        ? { key: f.company, name: companyName }
        : null,
    outlet: f.outlet,
    outlet_url: f.outlet_url,
    stage: f.stage,
    stage_since: f.stage_since,
    access: f.access === null ? null : { ...f.access },
    deliverables: f.deliverables.map((d, i) => ({ ...d, id: uuid('5', base + i) })),
    reach: f.reach === null ? null : { ...f.reach },
    fee: f.fee === null ? null : { ...f.fee },
    value_given: f.value_given === null ? null : { ...f.value_given },
    link_code: f.link_code,
    visits: f.visits,
    leads: f.leads,
    lead_persons: f.lead_persons.map((l) => ({ ...l })),
    notes: f.notes,
    feedback: f.feedback.map((fb, i) => ({
      id: uuid('3', base + i),
      quote: fb.quote,
      source: fb.source,
      created_by: rec.owner,
      created_at: fb.at,
      task_key: fb.task_key,
      product_feedback: false,
      product_note_key: null,
    })),
    events: f.events.map((e, i) => ({
      id: uuid('4', base + i),
      kind: e.kind,
      at: e.at,
      actor: rec.owner,
      by_agent: false,
      detail: e.detail,
      from_stage: e.from,
      to_stage: e.to,
    })),
    created_at: f.created_at,
    updated_at: f.events.at(-1)?.at ?? f.created_at,
  };
}

function fromFixture(f: FixtureCampaign): Rec {
  const key = `MC-${String(f.number)}`;
  const owner = CAMPAIGN_PEOPLE[f.owner].id;
  const rec: Rec = {
    number: f.number,
    key,
    id: uuid('0', f.number),
    version: 1,
    slug: f.slug,
    name: f.name,
    type: f.type,
    status: f.status,
    owner,
    team: f.team.map((p) => CAMPAIGN_PEOPLE[p].id),
    visibility: 'org',
    start: f.start,
    end: f.end,
    budget: f.budget === null ? null : { amount_minor: f.budget, currency: MOCK_CAMPAIGN_CURRENCY },
    audience: f.audience,
    channels: [...f.channels],
    description: f.description,
    assets: f.assets ? f.assets.map((a) => ({ ...a })) : [],
    templateId: `tpl-${f.type}`,
    launched_at: f.launched_at,
    stopped_at: f.stopped_at ?? null,
    stop: f.stop
      ? {
          reason: f.stop.reason,
          note: f.stop.note,
          by: CAMPAIGN_PEOPLE[f.stop.by].id,
          at: f.stop.at,
        }
      : null,
    paused_note: f.paused_note ?? null,
    closed_at: f.closed_at ?? null,
    verdict:
      f.status === 'closed'
        ? {
            met: true,
            decision: 'scale',
            learn: 'Posts that start from a customer problem convert 3x better than feature posts.',
            by: userRef(owner),
            at: f.closed_at ?? f.updated_at,
            computed: {
              value: 97,
              target: 80,
              direction: 'up',
              met: true,
              data_through: '2026-10-07T00:00:00Z',
              metric_version: 1,
              model: 'last_non_direct',
            },
            corrections: [],
            // Spend divided by results: $640 over 97 signups, in minor units.
            cost_per_result: { amount_minor: 660, currency: MOCK_CAMPAIGN_CURRENCY },
            override: null,
            waiver: {
              reason: 'Goal met by a wide margin; the owner did not need the later windows',
              windows: ['launch_90', 'stop_30', 'stop_90'],
            },
          }
        : null,
    goals: [],
    not_trackable_reason: f.not_trackable_reason ?? null,
    links: f.links.map((l) => {
      const content = l.code;
      return {
        code: l.code,
        destination_url: l.destination,
        utm_source: l.source,
        utm_medium: l.medium,
        utm_campaign: f.slug,
        utm_content: content,
        utm_term: l.term,
        channel: '',
        placement: l.placement,
        partner_ref: null,
        archived: false,
        url: buildUrl(l.destination, {
          source: l.source,
          medium: l.medium,
          campaign: f.slug,
          content,
          term: l.term,
        }),
        created_at: f.created_at,
      };
    }),
    spend: f.spend.map((s, i) => ({
      id: uuid('1', f.number * 100 + i),
      date: s.date,
      amount: { amount_minor: s.amount_minor, currency: MOCK_CAMPAIGN_CURRENCY },
      channel: s.channel,
      note: s.note,
      invoice_url: null,
      created_by: owner,
      history: [],
      created_at: `${s.date}T10:00:00Z`,
      version: 1,
    })),
    tasks: f.tasks.map((t) => ({
      task_key: t.key,
      title: t.title,
      status: t.status,
      owner: t.owner ? CAMPAIGN_PEOPLE[t.owner].id : null,
      due_date: t.due,
      updated_at: f.updated_at,
    })),
    partners: [],
    created_at: f.created_at,
    updated_at: f.updated_at,
  };
  rec.partners = (FIXTURE_PARTNERS[f.number] ?? []).map((fp, i) => partnerFromFixture(rec, fp, i));
  let version = 1;
  for (const old of f.goalHistory ?? []) {
    rec.goals.push(goalFrom(rec, version, old, old.set_at, null));
    version += 1;
  }
  if (f.goal) {
    const reason = f.goalHistory?.at(-1)?.reason ?? null;
    rec.goals.push(goalFrom(rec, version, f.goal, f.goal.set_at, reason));
  }
  return rec;
}

function buildAll(): void {
  mockCampaigns.items = new Map(
    FIXTURE_CAMPAIGNS.map((f) => [`MC-${String(f.number)}`, fromFixture(f)]),
  );
  mockCampaigns.nextNumber = FIXTURE_CAMPAIGNS.length + 1;
  mockCampaigns.nextTask = 900;
  mockCampaigns.nextSpend = 1;
  mockCampaigns.nextProposal = 40;
  mockCampaigns.nextPartner = 1;
  mockCampaigns.nextFeedback = 1;
  mockCampaigns.nextEvent = 1;
  mockCampaigns.nextDeliverable = 1;
  mockCampaigns.nextPerson = 60;
  mockCampaigns.nextNote = 300;
  mockCampaigns.feedbackSpace = true;
  mockCampaigns.nextActivity = 1;
  mockCampaigns.measure = buildMeasureState();
  mockCampaigns.activity = new Map(
    [...mockCampaigns.items.values()].map((rec) => [
      rec.key,
      [
        {
          id: `act-${rec.key}-0`,
          kind: 'created',
          summary: `Created [[${rec.key}]]`,
          notable: false,
          actor: rec.owner,
          at: rec.created_at,
          data: {},
        },
      ],
    ]),
  );
}
buildAll();

/** Back to the fixtures (the tests' reset). */
export function resetMockCampaigns(): void {
  buildAll();
  resetCampaignsV1();
  resetCampaignsImport();
}

// ---- DTOs --------------------------------------------------------------------------------

export const currentGoal = (rec: Rec): GoalRec | undefined => rec.goals.at(-1);

const goalDto = (g: GoalRec): Json => ({ ...g, set_by: userRef(g.set_by) });

/*
 * CM7b T1 note: CM7a makes `Campaign.spend_total`, `Headline.spend` and `SpendSummary.total` and
 * `burn` single optional values (backend plan section 2.1; view types `CampaignWithSingleSpend`
 * and friends in `@wrapt/api-client/platform`). The generated client still has the per-currency
 * lists, so these existing handlers keep emitting arrays until CM7a merges and the web code in
 * the later tasks reads the single figure through its own adapter. New writes are single-currency
 * (`currencyMismatch`), so in practice every array holds at most the company currency.
 */
export function spendTotals(rec: Rec): Money[] {
  const sums = new Map<string, number>();
  for (const s of rec.spend)
    sums.set(s.amount.currency, (sums.get(s.amount.currency) ?? 0) + s.amount.amount_minor);
  return [...sums.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([currency, amount_minor]) => ({ amount_minor, currency }));
}

/** The single figure the API reports: the company currency (USD) when there is spend in it, else the first. */
export function singleSpend(rec: Rec): Money | null {
  const totals = spendTotals(rec);
  return totals.find((m) => m.currency === 'USD') ?? totals[0] ?? null;
}

export const isAdmin = (auth: Authed): boolean => roleOf(auth) === 'admin';
const isMember = (rec: Rec, auth: Authed): boolean =>
  rec.owner === auth.user.user.id || rec.team.includes(auth.user.user.id);
export const canWrite = (rec: Rec, auth: Authed): boolean =>
  roleOf(auth) !== 'guest' && (isAdmin(auth) || isMember(rec, auth));

/** The lifecycle actions the viewer may take now: state and role, guards left aside. */
function allowedActions(rec: Rec, auth: Authed): string[] {
  const owner = rec.owner === auth.user.user.id;
  if (rec.status === 'closed') return isAdmin(auth) || owner ? ['correct_verdict'] : [];
  if (!canWrite(rec, auth)) return [];
  const byStatus: Record<Exclude<Status, 'closed'>, string[]> = {
    draft: ['plan'],
    planned: ['launch'],
    live: ['pause', 'stop', 'complete'],
    paused: ['resume', 'stop'],
    stopped: ['measure'],
    completed: ['measure'],
    measuring: ['close'],
  };
  const list = [...byStatus[rec.status]];
  if (rec.status === 'stopped' && isAdmin(auth)) list.push('reopen');
  return list;
}

function campaignDto(rec: Rec, auth: Authed): Json {
  const goal = currentGoal(rec);
  return {
    key: rec.key,
    id: rec.id,
    version: rec.version,
    slug: rec.slug,
    name: rec.name,
    type: rec.type,
    status: rec.status,
    owner: userRef(rec.owner),
    team: rec.team.map(userRef),
    visibility: rec.visibility,
    start: rec.start,
    end: rec.end,
    budget_planned: rec.budget,
    spend_total: singleSpend(rec),
    audience: rec.audience,
    channels: rec.channels,
    description: rec.description === null ? null : { markdown: rec.description },
    links: rec.assets,
    template_id: rec.templateId,
    launched_at: rec.launched_at,
    stopped_at: rec.stopped_at,
    stop: rec.stop ? { ...rec.stop, by: userRef(rec.stop.by) } : null,
    paused_note: rec.paused_note,
    closed_at: rec.closed_at,
    verdict: rec.verdict,
    goal: goal ? goalDto(goal) : null,
    not_trackable_reason: rec.not_trackable_reason,
    allowed_actions: allowedActions(rec, auth),
    created_at: rec.created_at,
    updated_at: rec.updated_at,
  };
}

export const respond = (rec: Rec, auth: Authed, status = 200): Response =>
  HttpResponse.json(campaignDto(rec, auth), {
    status,
    headers: {
      'Cache-Control': 'no-store',
      ...etag(rec.version),
      ...(status === 201 ? { Location: `/api/v1/campaigns/${rec.key}` } : {}),
    },
  });

export const json = (body: unknown, status = 200): Response =>
  HttpResponse.json(body as Json, { status, headers: { 'Cache-Control': 'no-store' } });

export function commit(rec: Rec, event: string, op: 'created' | 'updated' = 'updated'): void {
  commitChange(['collection:campaigns', `entity:${rec.key}`], {
    ref: rec.key,
    event_type: `campaigns.campaign.${event}`,
    op,
    version: rec.version,
  });
}

/**
 * One activity entry per change, as the backend's describer writes it (one line naming the
 * campaign by key and the kind of change, never content). Field changes list the field names.
 */
export function record(
  rec: Rec,
  actor: Authed,
  kind: string,
  summary: string,
  data: Json = {},
  notable = false,
): void {
  const list = mockCampaigns.activity.get(rec.key) ?? [];
  const id = `act-${rec.key}-${String(mockCampaigns.nextActivity)}`;
  mockCampaigns.nextActivity += 1;
  list.push({ id, kind, summary, notable, actor: actor.user.user.id, at: nowIso(), data });
  mockCampaigns.activity.set(rec.key, list);
}

/** A write that changes what the campaign DTO shows: a new version and a new time. */
export function touch(rec: Rec): void {
  rec.version += 1;
  rec.updated_at = nowIso();
}

// ---- errors and checks -------------------------------------------------------------------

/** The generic `code` of a problem by status; the module's own code travels in `module_code`. */
const GENERIC_CODE: Readonly<Record<number, string>> = {
  403: 'forbidden',
  404: 'not_found',
  409: 'conflict',
  412: 'version_conflict',
  422: 'validation_failed',
};

/** A campaigns problem (CM1 A10): a generic `code` plus the module code in `module_code`. */
export const moduleProblem = (
  status: number,
  moduleCode: string,
  title: string,
  extra: Record<string, unknown> = {},
): Response =>
  problem(status, GENERIC_CODE[status] ?? 'conflict', title, {
    module_code: moduleCode,
    ...extra,
  } as unknown as Partial<ProblemDocument>);

export const invalid = (pointer: string, message: string): Response =>
  problem(422, 'validation_failed', message, {
    errors: [{ pointer, code: 'invalid', message }],
  });

/** `422 campaigns.currency_mismatch`: the money is not in the company currency (CM7a 2.1). */
export const currencyMismatch = (pointer: string): Response =>
  moduleProblem(422, 'campaigns.currency_mismatch', 'Use the company currency', {
    errors: [
      {
        pointer,
        code: 'currency_mismatch',
        message: `Amounts are in ${companyCurrency()}, the company currency`,
      },
    ],
  });

export const guardFailed = (guard: string): Response =>
  moduleProblem(409, 'campaigns.guard_failed', 'A guard stopped the action', { guard });

const closedProblem = (): Response =>
  moduleProblem(409, 'campaigns.closed', 'This campaign is closed and read-only');

export const isAgent = (request: Request): boolean =>
  request.headers.get('x-mock-principal') === 'agent';

export function proposed(): Response {
  const n = mockCampaigns.nextProposal;
  mockCampaigns.nextProposal += 1;
  const proposal = `PC-${String(n)}`;
  return json({ status: 'proposed', proposal, review_url: `/inbox/review/${proposal}` }, 202);
}

const money = (value: unknown): Money | undefined =>
  object(value) &&
  Number.isSafeInteger(value['amount_minor']) &&
  typeof value['currency'] === 'string' &&
  /^[A-Z]{3}$/.test(value['currency'])
    ? { amount_minor: value['amount_minor'] as number, currency: value['currency'] }
    : undefined;

const isDate = (value: unknown): value is string =>
  typeof value === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(value);

const strings = (value: unknown): string[] | undefined =>
  Array.isArray(value) && value.every((v): v is string => typeof v === 'string')
    ? value.map((s) => s.trim()).filter((s) => s !== '')
    : undefined;

export const textOr = (value: unknown, fallback: string): string =>
  typeof value === 'string' ? value : fallback;

function findRec(key: string): Rec | undefined {
  return mockCampaigns.items.get(key.toUpperCase());
}

export type Ctx = { auth: Authed; rec: Rec };

/** Authenticates, finds the campaign and (for a write) checks the closed state and permission. */
export async function withCampaign(
  request: Request,
  key: string,
  write: boolean,
  run: (ctx: Ctx) => Response | Promise<Response>,
  options: { allowClosed?: boolean; adminOnly?: boolean } = {},
): Promise<Response> {
  const auth = write ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  const rec = findRec(key);
  if (!rec || roleOf(auth) === 'guest') return problem(404, 'not_found', 'Campaign not found');
  if (write) {
    if (rec.status === 'closed' && options.allowClosed !== true) return closedProblem();
    if (options.adminOnly && !isAdmin(auth))
      return moduleProblem(403, 'campaigns.not_admin', 'Only an admin can do this');
    if (!canWrite(rec, auth)) return problem(403, 'forbidden', 'You cannot change this campaign');
  }
  return run({ auth, rec });
}

// ---- list --------------------------------------------------------------------------------

interface Condition {
  field: string;
  values: string[];
  negate: boolean;
}

/** Splits on spaces outside quotes; a quoted value keeps its spaces. */
function tokenize(q: string): string[] {
  const tokens: string[] = [];
  let current = '';
  let quoted = false;
  for (let i = 0; i < q.length; i += 1) {
    const ch = q[i] ?? '';
    if (ch === '\\' && quoted) {
      current += ch + (q[i + 1] ?? '');
      i += 1;
    } else if (ch === '"') {
      quoted = !quoted;
      current += ch;
    } else if (/\s/.test(ch) && !quoted) {
      if (current !== '') tokens.push(current);
      current = '';
    } else current += ch;
  }
  if (current !== '') tokens.push(current);
  return tokens;
}

const unquote = (value: string): string =>
  value.startsWith('"') && value.endsWith('"') && value.length >= 2
    ? value.slice(1, -1).replace(/\\(["\\])/g, '$1')
    : value;

/** Splits a value list on commas outside quotes. */
function splitValues(text: string): string[] {
  const out: string[] = [];
  let current = '';
  let quoted = false;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i] ?? '';
    if (ch === '\\' && quoted) {
      current += ch + (text[i + 1] ?? '');
      i += 1;
    } else if (ch === '"') {
      quoted = !quoted;
      current += ch;
    } else if (ch === ',' && !quoted) {
      out.push(unquote(current));
      current = '';
    } else current += ch;
  }
  out.push(unquote(current));
  return out;
}

const FIELDS = ['key', 'name', 'type', 'status', 'owner', 'team', 'channels', 'slug', 'visibility'];

function parseQuery(q: string): { conditions: Condition[]; words: string[] } | Response {
  const conditions: Condition[] = [];
  const words: string[] = [];
  for (const token of tokenize(q)) {
    const m = /^(-?)([a-z_]+):(.+)$/.exec(token);
    if (m) {
      const field = m[2] ?? '';
      if (!FIELDS.includes(field))
        return problem(422, 'invalid_query', `Unknown field ${field}; use ${FIELDS.join(', ')}`);
      conditions.push({ field, negate: m[1] === '-', values: splitValues(m[3] ?? '') });
    } else words.push(unquote(token).toLowerCase());
  }
  return { conditions, words };
}

function matches(rec: Rec, c: Condition, auth: Authed): boolean {
  const lower = (s: string) => s.toLowerCase();
  const values = c.values.map(lower);
  let hit: boolean;
  switch (c.field) {
    case 'owner':
      hit = c.values.some((v) => (v === '@me' ? auth.user.user.id : v) === rec.owner);
      break;
    case 'team':
      hit = c.values.some((v) => rec.team.includes(v === '@me' ? auth.user.user.id : v));
      break;
    case 'channels':
      hit = rec.channels.some((ch) => values.includes(lower(ch)));
      break;
    case 'name':
      hit = values.some((v) => lower(rec.name).includes(v));
      break;
    default: {
      const own = (rec as unknown as Record<string, unknown>)[c.field];
      hit = typeof own === 'string' && values.includes(lower(own));
    }
  }
  return c.negate ? !hit : hit;
}

/** The fields a list may be sorted by: the ones the backend registers as sortable. */
const SORTABLE = ['name', 'slug', 'start', 'end', 'launched_at', 'created_at', 'updated_at'];

const compareBy = (field: string, a: Rec, b: Rec): number => {
  const text = (x: string | null | undefined, y: string | null | undefined) =>
    (x ?? '').localeCompare(y ?? '');
  switch (field) {
    case 'name':
      return a.name.localeCompare(b.name);
    case 'slug':
      return a.slug.localeCompare(b.slug);
    case 'start':
      return a.start.localeCompare(b.start);
    case 'end':
      return text(a.end, b.end);
    case 'launched_at':
      return text(a.launched_at, b.launched_at);
    case 'created_at':
      return a.created_at.localeCompare(b.created_at);
    case 'updated_at':
      return a.updated_at.localeCompare(b.updated_at);
    default:
      return a.number - b.number;
  }
};

interface Plan {
  conditions: Condition[];
  words: string[];
  /** The sort field; `undefined` is the default order (`updated_at`, newest first). */
  sort: { field: string; desc: boolean } | undefined;
  group: 'status' | 'type' | undefined;
  offset: number;
}

/** The campaigns the viewer sees under the plan, filtered and sorted (grouped when asked). */
function select(plan: Plan, auth: Authed): Rec[] {
  const visible = roleOf(auth) === 'guest' ? [] : [...mockCampaigns.items.values()];
  const { group } = plan;
  // The default order is the last change first, as the real list answers.
  const sort = plan.sort ?? { field: 'updated_at', desc: true };
  return visible
    .filter((rec) => plan.conditions.every((c) => matches(rec, c, auth)))
    .filter((rec) => plan.words.every((w) => `${rec.key} ${rec.name}`.toLowerCase().includes(w)))
    .sort((a, b) => {
      if (group !== undefined) {
        const g =
          group === 'status'
            ? STATUSES.indexOf(a.status) - STATUSES.indexOf(b.status)
            : TYPES.indexOf(a.type) - TYPES.indexOf(b.type);
        if (g !== 0) return g;
      }
      const c = compareBy(sort.field, a, b) || a.number - b.number;
      return sort.desc ? -c : c;
    });
}

function offsetOf(cursor: string | null): number | Response {
  if (cursor === null) return 0;
  const decoded = decodeCursor(cursor);
  const value = object(decoded) ? decoded['offset'] : undefined;
  return typeof value !== 'number' || !Number.isInteger(value) || value < 0
    ? problem(422, 'invalid_query', 'Invalid cursor')
    : value;
}

function sortOf(sort: string | null): Plan['sort'] | Response {
  if (sort === null) return undefined;
  const field = sort.replace(/^-/, '');
  return SORTABLE.includes(field)
    ? { field, desc: sort.startsWith('-') }
    : problem(422, 'invalid_query', `Cannot sort by ${field}; use ${SORTABLE.join(', ')}`);
}

/** `GET /campaigns`: a flat page. `group` is not a parameter here; grouping is `:query`. */
function listCampaigns(request: Request): Response {
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  const params = listParams(request, ['project', 'q', 'sort', 'limit', 'cursor', 'include_total']);
  if (params instanceof Response) return params;
  const limit = pageLimit(params);
  if (limit instanceof Response) return limit;
  const parsed = parseQuery(params.get('q') ?? '');
  if (parsed instanceof Response) return parsed;
  const sort = sortOf(params.get('sort'));
  if (sort instanceof Response) return sort;
  const offset = offsetOf(params.get('cursor'));
  if (offset instanceof Response) return offset;
  const rows = select({ ...parsed, sort, group: undefined, offset }, auth);
  const page = rows.slice(offset, offset + limit);
  const next = offset + limit < rows.length ? encodeCursor({ offset: offset + limit }) : null;
  return json({
    items: page.map((rec) => campaignDto(rec, auth)),
    next_cursor: next,
    ...(params.get('include_total') === 'true' ? { total: rows.length } : {}),
  });
}

const QUERY_FIELDS = [
  'project',
  'text',
  'filter',
  'sort',
  'group_by',
  'limit',
  'cursor',
  'include_total',
];
const FILTER_OPS = ['eq', 'neq', 'in', 'not_in', 'contains', 'contains_any'];

/** The conditions of a structured filter: an `and` of `field op value` leaves. */
function filterConditions(filter: unknown): Condition[] | Response {
  if (filter === null || filter === undefined) return [];
  if (!object(filter)) return invalid('/filter', 'The filter must be an object');
  if (Array.isArray(filter['and'])) {
    const all: Condition[] = [];
    for (const part of filter['and'] as unknown[]) {
      const one = filterConditions(part);
      if (one instanceof Response) return one;
      all.push(...one);
    }
    return all;
  }
  const field = filter['field'];
  const op = filter['op'];
  if (typeof field !== 'string' || !FIELDS.includes(field))
    return problem(422, 'invalid_query', `Unknown field ${String(field)}`);
  if (typeof op !== 'string' || !FILTER_OPS.includes(op))
    return problem(422, 'invalid_query', `Unknown operator ${String(op)}`);
  const raw = filter['value'];
  const values = Array.isArray(raw) ? raw.map(String) : [String(raw)];
  return [{ field, values, negate: op === 'neq' || op === 'not_in' }];
}

/**
 * `POST /campaigns:query` (CM1 A10): the canonical collection query. With `group_by` (status or
 * type) it answers `{groups: [{key, count, items, next_cursor}]}`, else a flat page. Sort fields
 * are the registered sortable ones; an unknown member of the body is refused.
 */
async function queryCampaigns(request: Request): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  for (const key of Object.keys(body))
    if (!QUERY_FIELDS.includes(key)) return problem(422, 'invalid_query', `Unknown member ${key}`);
  const limit = body['limit'] ?? 50;
  if (typeof limit !== 'number' || !Number.isInteger(limit) || limit < 1 || limit > 200)
    return problem(422, 'invalid_query', 'limit must be from 1 to 200');
  const conditions = filterConditions(body['filter']);
  if (conditions instanceof Response) return conditions;
  const text = typeof body['text'] === 'string' ? body['text'].trim().toLowerCase() : '';
  const words = text === '' ? [] : text.split(/\s+/);
  let sort: Plan['sort'];
  if (body['sort'] !== undefined) {
    if (!Array.isArray(body['sort'])) return invalid('/sort', 'sort must be a list');
    const first: unknown = body['sort'][0];
    if (first !== undefined) {
      if (!object(first) || typeof first['field'] !== 'string')
        return invalid('/sort', 'A sort key needs a field');
      const resolved = sortOf(`${first['dir'] === 'desc' ? '-' : ''}${first['field']}`);
      if (resolved instanceof Response) return resolved;
      sort = resolved;
    }
  }
  const groupBy = body['group_by'];
  let group: Plan['group'];
  let perGroup = limit;
  if (groupBy !== null && groupBy !== undefined) {
    if (!object(groupBy) || (groupBy['field'] !== 'status' && groupBy['field'] !== 'type'))
      return problem(422, 'invalid_query', 'Group by status or type');
    group = groupBy['field'];
    const per = groupBy['per_group_limit'];
    if (per !== undefined) {
      if (typeof per !== 'number' || !Number.isInteger(per) || per < 1 || per > 200)
        return problem(422, 'invalid_query', 'per_group_limit must be from 1 to 200');
      perGroup = per;
    }
  }
  const offset = offsetOf(typeof body['cursor'] === 'string' ? body['cursor'] : null);
  if (offset instanceof Response) return offset;
  const rows = select({ conditions, words, sort, group, offset }, auth);
  if (group === undefined) {
    const page = rows.slice(offset, offset + limit);
    const next = offset + limit < rows.length ? encodeCursor({ offset: offset + limit }) : null;
    return json({
      items: page.map((rec) => campaignDto(rec, auth)),
      next_cursor: next,
      ...(body['include_total'] === true ? { total: rows.length } : {}),
    });
  }
  const keys = group === 'status' ? STATUSES : TYPES;
  return json({
    groups: keys
      .map((key) => ({ key, rows: rows.filter((rec) => rec[group] === key) }))
      .filter((g) => g.rows.length > 0)
      .map((g) => ({
        key: g.key,
        count: g.rows.length,
        items: g.rows.slice(0, perGroup).map((rec) => campaignDto(rec, auth)),
        next_cursor: g.rows.length > perGroup ? encodeCursor({ offset: perGroup }) : null,
      })),
  });
}

// ---- create ------------------------------------------------------------------------------

const CREATE_FIELDS = [
  'project',
  'name',
  'type',
  'owner',
  'start',
  'end',
  'budget_planned',
  'audience',
  'channels',
  'slug',
  'description',
  'visibility',
  'template_id',
  'goal',
  'links',
  'seed_tasks',
];

/** The mock keeps the description as the markdown of `{ markdown }`. */
function markdownOf(value: unknown): string | null {
  return object(value) && typeof value['markdown'] === 'string' ? value['markdown'] : null;
}

function uniqueSlug(base: string): string {
  const taken = new Set([...mockCampaigns.items.values()].map((r) => r.slug));
  const root = base.length >= 3 ? base : `mc-${base}`.slice(0, 40);
  let slug = root;
  for (let n = 2; taken.has(slug); n += 1) slug = `${root.slice(0, 36)}-${String(n)}`;
  return slug;
}

const validSlug = (slug: string): boolean => /^[a-z0-9-]{3,40}$/.test(slug);

function addTaskRow(
  rec: Rec,
  title: string,
  status: string,
  owner: string | null,
  due: string | null,
) {
  const n = mockCampaigns.nextTask;
  mockCampaigns.nextTask += 1;
  const row: TaskRec = {
    task_key: `T-${String(n)}`,
    title,
    status,
    owner,
    due_date: due,
    updated_at: nowIso(),
  };
  rec.tasks.push(row);
  return row;
}

/** Validates and builds a goal version, or answers the problem. */
function newGoal(rec: Rec, auth: Authed, body: Json): GoalRec | Response {
  const metric = body['metric_key'];
  if (typeof metric !== 'string' || !Object.hasOwn(CAMPAIGN_METRICS, metric))
    return moduleProblem(422, 'campaigns.unknown_metric', 'That metric is not in the catalog');
  if (typeof body['target'] !== 'number' || !Number.isFinite(body['target']))
    return invalid('/target', 'target must be a number');
  if (!isDate(body['due_date'])) return invalid('/due_date', 'due_date must be a date');
  const windowDays = body['window_days'] ?? 30;
  if (windowDays !== 30 && windowDays !== 90) return invalid('/window_days', 'Use 30 or 90');
  const reason = typeof body['reason'] === 'string' ? body['reason'].trim() : '';
  const launched = rec.status !== 'draft' && rec.status !== 'planned';
  if (launched && reason === '')
    return moduleProblem(
      422,
      'campaigns.goal_reason_required',
      'Changing the goal after launch needs a reason',
    );
  return {
    version: (currentGoal(rec)?.version ?? 0) + 1,
    metric_key: metric,
    metric_name: CAMPAIGN_METRICS[metric] ?? metric,
    metric_version: launched ? 1 : null,
    // An omitted model defaults to `first` (CM1 A11).
    model: typeof body['model'] === 'string' ? body['model'] : 'first',
    target: body['target'],
    direction: body['direction'] === 'down' ? 'down' : 'up',
    due_date: body['due_date'],
    window_days: windowDays,
    secondary: Array.isArray(body['secondary']) ? body['secondary'] : [],
    guardrails: Array.isArray(body['guardrails']) ? body['guardrails'] : [],
    set_by: auth.user.user.id,
    reason: reason === '' ? null : reason,
    set_at: nowIso(),
  };
}

/**
 * The mock has a host allow-list (`acme.example` and its subdomains), as a configured server has:
 * a destination outside it is refused. The one warning the server raises, no list configured
 * (`campaigns.link_hosts_unset`), never fires here.
 */
const hostAllowed = (destination: URL): boolean =>
  destination.hostname === 'acme.example' || destination.hostname.endsWith('.acme.example');

/** Builds a tracked link from a request body, or answers the problem. */
function newLink(rec: Rec, body: Json): { link: LinkRec; warnings: string[] } | Response {
  const dest = body['destination_url'];
  let url: URL;
  try {
    url = new URL(typeof dest === 'string' ? dest : '');
  } catch {
    return invalid('/destination_url', 'destination_url must be an http(s) URL');
  }
  if (url.protocol !== 'https:' && url.protocol !== 'http:')
    return invalid('/destination_url', 'destination_url must be an http(s) URL');
  if (!hostAllowed(url)) return invalid('/destination_url', 'The host is not on the allow-list.');
  const source = body['utm_source'];
  const medium = body['utm_medium'];
  if (typeof source !== 'string' || source.trim() === '')
    return invalid('/utm_source', 'utm_source is required');
  if (typeof medium !== 'string' || medium.trim() === '')
    return invalid('/utm_medium', 'utm_medium is required');
  const allCodes = new Set(
    [...mockCampaigns.items.values()].flatMap((r) => r.links.map((l) => l.code)),
  );
  let code: string;
  if (typeof body['code'] === 'string' && body['code'] !== '') {
    code = body['code'];
    if (allCodes.has(code))
      return moduleProblem(409, 'campaigns.link_code_taken', 'That code is taken');
  } else {
    const place = typeof body['placement'] === 'string' ? body['placement'] : source;
    const base = slugify(`${rec.key} ${place}`) || 'link';
    code = base;
    for (let n = 2; allCodes.has(code); n += 1) code = `${base}-${String(n)}`;
  }
  const term =
    typeof body['utm_term'] === 'string' && body['utm_term'] !== '' ? body['utm_term'] : null;
  const link: LinkRec = {
    code,
    destination_url: url.toString(),
    utm_source: source.trim(),
    utm_medium: medium.trim(),
    utm_campaign: rec.slug,
    utm_content: code,
    utm_term: term,
    channel: typeof body['channel'] === 'string' ? body['channel'] : '',
    placement: typeof body['placement'] === 'string' ? body['placement'] : '',
    partner_ref: typeof body['partner_ref'] === 'string' ? body['partner_ref'] : null,
    archived: false,
    url: buildUrl(url.toString(), {
      source,
      medium,
      campaign: rec.slug,
      content: code,
      term,
    }),
    created_at: nowIso(),
  };
  return { link, warnings: [] };
}

async function createCampaign(request: Request): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  if (roleOf(auth) === 'guest') return problem(403, 'forbidden', 'Guests cannot create campaigns');
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  for (const key of Object.keys(body))
    if (!CREATE_FIELDS.includes(key)) return invalid(`/${key}`, `Unknown field ${key}`);
  const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
  if (name === '') return invalid('/name', 'A campaign needs a name');
  if (isAgent(request) && ('goal' in body || 'budget_planned' in body || 'seed_tasks' in body))
    return moduleProblem(
      422,
      'campaigns.commitment_in_create',
      'An agent creates the draft first, then proposes the goal or budget',
    );
  const type = typeof body['type'] === 'string' ? body['type'] : 'other';
  if (!TYPES.includes(type)) return invalid('/type', 'Unknown campaign type');
  const templateId = typeof body['template_id'] === 'string' ? body['template_id'] : null;
  const template = templateId === null ? undefined : findTemplate(templateId);
  if (templateId !== null && !template) return invalid('/template_id', 'Unknown template');
  const owner = typeof body['owner'] === 'string' ? body['owner'] : auth.user.user.id;
  if (!personById(owner))
    return moduleProblem(422, 'campaigns.unknown_person', 'That person was not found');
  if ('start' in body && !isDate(body['start'])) return invalid('/start', 'start must be a date');
  if ('end' in body && body['end'] !== null && !isDate(body['end']))
    return invalid('/end', 'end must be a date or null');
  const start = isDate(body['start']) ? body['start'] : addDays(todayIso(), 14);
  const end = body['end'] === null ? null : isDate(body['end']) ? body['end'] : addDays(start, 60);
  const budget = body['budget_planned'] == null ? null : money(body['budget_planned']);
  if (body['budget_planned'] != null && !budget) return invalid('/budget_planned', 'Invalid money');
  if (budget && budget.currency !== companyCurrency())
    return currencyMismatch('/budget_planned/currency');
  const channels = [...(strings(body['channels']) ?? template?.channels ?? [])];

  const number = mockCampaigns.nextNumber;
  const key = `MC-${String(number)}`;
  let slug: string;
  if (typeof body['slug'] === 'string' && body['slug'] !== '') {
    slug = body['slug'];
    if (!validSlug(slug)) return invalid('/slug', 'Use 3 to 40 characters of a-z, 0-9 and dashes');
    if ([...mockCampaigns.items.values()].some((r) => r.slug === slug))
      return moduleProblem(409, 'campaigns.slug_taken', 'That slug is already used');
  } else slug = uniqueSlug(slugify(name) || String(number));

  const now = nowIso();
  const rec: Rec = {
    number,
    key,
    id: uuid('0', number),
    version: 1,
    slug,
    name,
    type,
    status: 'draft',
    owner,
    team: [owner],
    visibility: body['visibility'] === 'restricted' ? 'restricted' : 'org',
    start,
    end,
    budget: budget ?? null,
    audience: typeof body['audience'] === 'string' ? body['audience'] : '',
    channels,
    description: markdownOf(body['description']),
    assets: [],
    templateId,
    launched_at: null,
    stopped_at: null,
    stop: null,
    paused_note: null,
    closed_at: null,
    verdict: null,
    goals: [],
    not_trackable_reason: null,
    links: [],
    spend: [],
    tasks: [],
    partners: [],
    created_at: now,
    updated_at: now,
  };
  if (body['goal'] !== undefined) {
    if (!object(body['goal'])) return invalid('/goal', 'goal must be an object');
    const goal = newGoal(rec, auth, body['goal']);
    if (goal instanceof Response) return goal;
    rec.goals.push(goal);
  }
  if (Array.isArray(body['links'])) {
    for (const [index, raw] of body['links'].entries()) {
      if (!object(raw)) return invalid(`/links/${String(index)}`, 'link must be an object');
      const made = newLink(rec, raw);
      if (made instanceof Response) return made;
      rec.links.push(made.link);
    }
  }
  if (body['seed_tasks'] === true && template) {
    for (const title of template.milestone_tasks) addTaskRow(rec, title, 'suggested', null, null);
  }
  mockCampaigns.nextNumber += 1;
  mockCampaigns.items.set(key, rec);
  commit(rec, 'created', 'created');
  record(rec, auth, 'created', `Created [[${key}]]`);
  if (rec.tasks.length > 0)
    commitChange(['collection:tasks'], {
      ref: key,
      event_type: 'tasks.task.created',
      op: 'created',
    });
  return respond(rec, auth, 201);
}

// ---- patch -------------------------------------------------------------------------------

const PATCH_FIELDS = [
  'name',
  'type',
  'owner',
  'team',
  'start',
  'end',
  'budget_planned',
  'audience',
  'channels',
  'description',
  'links',
  'visibility',
  'slug',
  'not_trackable_reason',
];

function applyPatch(rec: Rec, body: Json): Response | undefined {
  for (const key of Object.keys(body))
    if (!PATCH_FIELDS.includes(key)) return invalid(`/${key}`, `Unknown field ${key}`);
  const draft = rec.status === 'draft';
  if ('type' in body) {
    if (!draft) return invalid('/type', 'The type can only change in draft');
    if (typeof body['type'] !== 'string' || !TYPES.includes(body['type']))
      return invalid('/type', 'Unknown campaign type');
  }
  if ('name' in body && (typeof body['name'] !== 'string' || body['name'].trim() === ''))
    return invalid('/name', 'A campaign needs a name');
  if ('owner' in body && (typeof body['owner'] !== 'string' || !personById(body['owner'])))
    return moduleProblem(422, 'campaigns.unknown_person', 'That person was not found');
  if ('team' in body) {
    const team = strings(body['team']);
    if (!team) return invalid('/team', 'team must be a list of people');
    if (team.some((id) => !personById(id)))
      return moduleProblem(422, 'campaigns.unknown_person', 'That person was not found');
  }
  if ('start' in body && !isDate(body['start'])) return invalid('/start', 'start must be a date');
  if ('end' in body && body['end'] !== null && !isDate(body['end']))
    return invalid('/end', 'end must be a date or null');
  if ('budget_planned' in body && body['budget_planned'] !== null && !money(body['budget_planned']))
    return invalid('/budget_planned', 'Invalid money');
  if (
    'budget_planned' in body &&
    body['budget_planned'] !== null &&
    money(body['budget_planned'])?.currency !== companyCurrency()
  )
    return currencyMismatch('/budget_planned/currency');
  if ('channels' in body && !strings(body['channels']))
    return invalid('/channels', 'channels must be a list of text');
  if ('slug' in body && body['slug'] !== rec.slug) {
    const slug = body['slug'];
    if (rec.links.length > 0 || !(draft || rec.status === 'planned'))
      return moduleProblem(409, 'campaigns.slug_locked', 'The slug is locked');
    if (typeof slug !== 'string' || !validSlug(slug))
      return invalid('/slug', 'Use 3 to 40 characters of a-z, 0-9 and dashes');
    if ([...mockCampaigns.items.values()].some((r) => r !== rec && r.slug === slug))
      return moduleProblem(409, 'campaigns.slug_taken', 'That slug is already used');
  }
  if (typeof body['name'] === 'string') rec.name = body['name'].trim();
  if (typeof body['type'] === 'string') rec.type = body['type'];
  if (typeof body['owner'] === 'string') rec.owner = body['owner'];
  if ('team' in body) rec.team = strings(body['team']) ?? rec.team;
  if (typeof body['start'] === 'string') rec.start = body['start'];
  if ('end' in body) rec.end = body['end'] as string | null;
  if ('budget_planned' in body)
    rec.budget = body['budget_planned'] === null ? null : (money(body['budget_planned']) ?? null);
  if (typeof body['audience'] === 'string') rec.audience = body['audience'];
  if ('channels' in body) rec.channels = strings(body['channels']) ?? rec.channels;
  if ('description' in body) rec.description = markdownOf(body['description']);
  if (Array.isArray(body['links']))
    rec.assets = body['links'].filter(object).map((l) => ({
      url: textOr(l['url'], ''),
      title: textOr(l['title'], ''),
      kind: textOr(l['kind'], 'brief'),
    }));
  if (body['visibility'] === 'org' || body['visibility'] === 'restricted')
    rec.visibility = body['visibility'];
  if (typeof body['slug'] === 'string') rec.slug = body['slug'];
  if ('not_trackable_reason' in body)
    rec.not_trackable_reason =
      typeof body['not_trackable_reason'] === 'string' && body['not_trackable_reason'].trim() !== ''
        ? body['not_trackable_reason'].trim()
        : null;
  return undefined;
}

// ---- lifecycle ---------------------------------------------------------------------------

const TARGET: Record<Action, Status> = {
  plan: 'planned',
  launch: 'live',
  pause: 'paused',
  resume: 'live',
  stop: 'stopped',
  complete: 'completed',
  measure: 'measuring',
  reopen: 'live',
};
const FROM: Record<Action, Status[]> = {
  plan: ['draft'],
  launch: ['planned'],
  pause: ['live'],
  resume: ['paused'],
  stop: ['live', 'paused'],
  complete: ['live'],
  measure: ['stopped', 'completed'],
  reopen: ['stopped'],
};
/** The event verb of each action (`campaigns.campaign.<verb>`). */
const EVENT: Record<Action, string> = {
  plan: 'updated',
  launch: 'launched',
  pause: 'paused',
  resume: 'resumed',
  stop: 'stopped',
  complete: 'completed',
  measure: 'measuring',
  reopen: 'reopened',
};
const ACTIVITY_KIND: Record<Action, string> = {
  plan: 'planned',
  launch: 'launched',
  pause: 'paused',
  resume: 'resumed',
  stop: 'stopped',
  complete: 'completed',
  measure: 'measuring',
  reopen: 'reopened',
};

/** "Launched [[MC-1]]", "Stopped [[MC-7]] (not performing)". */
function activitySummary(rec: Rec, action: Action, body: Json): string {
  const ref = `[[${rec.key}]]`;
  const words = {
    plan: 'Planned',
    launch: 'Launched',
    pause: 'Paused',
    resume: 'Resumed',
    stop: 'Stopped',
    complete: 'Completed',
    measure: 'Started measuring',
    reopen: 'Reopened',
  }[action];
  return action === 'stop'
    ? `${words} ${ref} (${String(body['reason']).replaceAll('_', ' ')})`
    : `${words} ${ref}`;
}

const OPEN_TASK = ['suggested', 'backlog', 'todo', 'doing', 'review'];

/** The guard that blocks `action` now, or `undefined`. */
function failedGuard(rec: Rec, action: Action, body: Json): string | undefined {
  if (action === 'plan') {
    if (!rec.owner) return 'owner';
    if (!rec.start || (rec.end !== null && rec.end < rec.start)) return 'dates';
    if (rec.channels.length === 0) return 'channels';
  }
  if (action === 'launch') {
    if (!currentGoal(rec)) return 'goal';
    if (!validSlug(rec.slug)) return 'slug';
    if (!rec.links.some((l) => !l.archived) && !rec.not_trackable_reason) return 'tracking';
  }
  if (action === 'stop' && !STOP_REASONS.includes(String(body['reason']))) return 'reason';
  if (action === 'reopen' && textOr(body['reason'], '').trim() === '') return 'reason';
  return undefined;
}

async function lifecycle(request: Request, key: string, action: Action): Promise<Response> {
  return withCampaign(
    request,
    key,
    true,
    async ({ auth, rec }) => {
      const raw = (await request.json().catch(() => ({}))) as unknown;
      const body: Json = object(raw) ? raw : {};
      if (isAgent(request)) return proposed();
      // Repeating the transition the campaign already made is a no-op (CM1 B1 task 4).
      if (rec.status === TARGET[action]) return respond(rec, auth);
      const version = expectedVersion(request);
      if (version instanceof Response) return version;
      if (version !== undefined && version !== rec.version)
        return versionConflict(campaignDto(rec, auth) as { version: number });
      if (!FROM[action].includes(rec.status))
        return moduleProblem(
          409,
          'campaigns.invalid_transition',
          'This action is not available now',
        );
      if (action === 'measure' && !isAdmin(auth) && rec.owner !== auth.user.user.id)
        return problem(403, 'forbidden', 'Only the owner or an admin can do this');
      const guard = failedGuard(rec, action, body);
      if (guard) return guardFailed(guard);
      const now = nowIso();
      rec.status = TARGET[action];
      if (action === 'launch') rec.launched_at = now;
      if (action === 'pause')
        rec.paused_note =
          typeof body['note'] === 'string' && body['note'] !== '' ? body['note'] : null;
      if (action === 'resume' || action === 'reopen') {
        rec.paused_note = null;
        if (action === 'reopen') {
          rec.stop = null;
          rec.stopped_at = null;
        }
      }
      if (action === 'stop') {
        rec.stopped_at = now;
        rec.paused_note = null;
        rec.stop = {
          reason: String(body['reason']),
          note: typeof body['note'] === 'string' && body['note'] !== '' ? body['note'] : null,
          by: auth.user.user.id,
          at: now,
        };
        if (body['open_tasks'] === 'cancel') {
          for (const t of rec.tasks)
            if (OPEN_TASK.includes(t.status)) {
              t.status = 'canceled';
              t.updated_at = now;
            }
          commitChange(['collection:tasks'], {
            ref: rec.key,
            event_type: 'tasks.task.updated',
            op: 'updated',
          });
        }
      }
      if (action === 'complete') rec.stopped_at = now;
      touch(rec);
      commit(rec, EVENT[action]);
      const notable = action === 'launch' || action === 'stop';
      record(rec, auth, ACTIVITY_KIND[action], activitySummary(rec, action, body), {}, notable);
      return respond(rec, auth);
    },
    { adminOnly: action === 'reopen' },
  );
}

// ---- spend -------------------------------------------------------------------------------

function spendDto(s: SpendRec): Json {
  return {
    id: s.id,
    date: s.date,
    amount: s.amount,
    // The server sends text, empty when none was entered.
    channel: s.channel ?? '',
    note: s.note ?? '',
    invoice_url: s.invoice_url,
    source: 'manual',
    created_by: userRef(s.created_by),
    history: s.history.map((h) => ({ ...h, by: userRef(h.by) })),
    created_at: s.created_at,
    version: s.version,
  };
}

function spendSummary(rec: Rec): Json {
  const total = singleSpend(rec);
  return {
    items: [...rec.spend]
      .sort((a, b) => b.date.localeCompare(a.date) || b.created_at.localeCompare(a.created_at))
      .map(spendDto),
    total,
    budget_planned: rec.budget,
    burn: total
      ? {
          currency: total.currency,
          spent_minor: total.amount_minor,
          planned_minor: rec.budget?.currency === total.currency ? rec.budget.amount_minor : null,
        }
      : null,
    other_currency_rows: total
      ? rec.spend.filter((s) => s.amount.currency !== total.currency).length
      : 0,
  };
}

const AGENT_SPEND = () =>
  moduleProblem(403, 'campaigns.agent_unsupported', 'Agents cannot change spend yet');

// ---- partners (CM4) ----------------------------------------------------------------------

const PARTNER_STAGE_LIST = [
  'researching',
  'contacted',
  'replied',
  'access_granted',
  'review_published',
  'followed_up',
  'declined',
];
const ACCESS_KIND_LIST = ['trial', 'free_plan', 'other'];
const DELIVERABLE_KIND_LIST = ['review', 'post', 'video', 'other'];
const DELIVERABLE_STATUS_LIST = ['planned', 'published', 'dropped'];
const NEW_PARTNER_FIELDS = [
  'company_key',
  'new_person',
  'notes',
  'outlet',
  'outlet_url',
  'person_key',
  'request_key',
  'stage',
];
const PATCH_PARTNER_FIELDS = [
  'company_key',
  'deliverables',
  'fee',
  'notes',
  'outlet',
  'outlet_url',
  'reach',
  'value_given',
];
const ACCESS_FIELDS = ['expires_at', 'granted_at', 'kind', 'length_days', 'note', 'workspace'];
const BEFORE_ACCESS = ['researching', 'contacted', 'replied'];

const AGENT_PARTNER = () =>
  moduleProblem(403, 'campaigns.agent_unsupported', 'Agents cannot do this yet');

const needsAccess = () =>
  moduleProblem(
    422,
    'campaigns.partner_stage_needs_access',
    'Record the access before moving a partner to Access granted',
  );

const isHttpUrl = (value: unknown): value is string => {
  if (typeof value !== 'string') return false;
  try {
    const url = new URL(value);
    return url.protocol === 'https:' || url.protocol === 'http:';
  } catch {
    return false;
  }
};

/** `null`, an http(s) address, or `undefined` for anything else. */
const urlOrNull = (value: unknown): string | null | undefined =>
  value === null ? null : isHttpUrl(value) ? value : undefined;

/** `null`, a `YYYY-MM-DD` date, or `undefined` for anything else. */
const dateOrNull = (value: unknown): string | null | undefined =>
  value === null ? null : isDate(value) ? value : undefined;

/** Text of `min` to `max` characters after trimming, or `undefined`. */
const textBetween = (value: unknown, min: number, max: number): string | undefined => {
  if (typeof value !== 'string') return undefined;
  const text = value.trim();
  return text.length >= min && text.length <= max ? text : undefined;
};

/** The fee and the value given, summed per currency; nothing is converted. */
function partnerCost(p: PartnerRec): Money[] {
  const sums = new Map<string, number>();
  for (const m of [p.fee, p.value_given])
    if (m !== null) sums.set(m.currency, (sums.get(m.currency) ?? 0) + m.amount_minor);
  return [...sums.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([currency, amount_minor]) => ({ amount_minor, currency }));
}

function partnerDto(rec: Rec, p: PartnerRec): Json {
  const link = p.link_code === null ? undefined : rec.links.find((l) => l.code === p.link_code);
  return {
    id: p.id,
    version: p.version,
    campaign_key: rec.key,
    person: p.person,
    company: p.company,
    outlet: p.outlet,
    outlet_url: p.outlet_url,
    stage: p.stage,
    stage_since: p.stage_since,
    access: p.access,
    access_proposal: null,
    deliverables: p.deliverables,
    reach: p.reach,
    fee: p.fee,
    value_given: p.value_given,
    cost: partnerCost(p),
    link: link ? { code: link.code, url: link.url } : null,
    // Sign-ups per link do not exist: `signups` is always null, never zero.
    traffic: link
      ? {
          visits: p.visits,
          signups: null,
          data_through: p.visits === null ? null : `${todayIso()}T00:00:00Z`,
        }
      : null,
    leads: p.leads,
    notes: p.notes,
    feedback_count: p.feedback.length,
    created_at: p.created_at,
    updated_at: p.updated_at,
  };
}

const feedbackDto = (p: PartnerRec, f: FeedbackRec): Json => ({
  id: f.id,
  partner_id: p.id,
  quote: f.quote,
  source: f.source,
  created_at: f.created_at,
  created_by: userRef(f.created_by),
  task_key: f.task_key,
  product_feedback: f.product_feedback,
  product_note_key: f.product_note_key,
});

const eventDto = (e: PartnerEventRec): Json => ({
  id: e.id,
  kind: e.kind,
  at: e.at,
  actor: userRef(e.actor),
  by_agent: e.by_agent,
  detail: e.detail,
  from_stage: e.from_stage,
  to_stage: e.to_stage,
});

function partnerDetail(rec: Rec, p: PartnerRec): Json {
  return {
    partner: partnerDto(rec, p),
    events: [...p.events].reverse().map(eventDto),
    feedback: [...p.feedback].reverse().map((f) => feedbackDto(p, f)),
    lead_persons: p.lead_persons,
  };
}

const respondPartner = (rec: Rec, p: PartnerRec, status = 200): Response =>
  HttpResponse.json(partnerDto(rec, p), {
    status,
    headers: {
      'Cache-Control': 'no-store',
      ...etag(p.version),
      ...(status === 201 ? { Location: `/api/v1/campaigns/${rec.key}/partners/${p.id}` } : {}),
    },
  });

function addPartnerEvent(
  p: PartnerRec,
  request: Request,
  auth: Authed,
  kind: string,
  detail: string,
  from: string | null = null,
  to: string | null = null,
): void {
  p.events.push({
    id: uuid('4', 900_000 + mockCampaigns.nextEvent),
    kind,
    at: nowIso(),
    actor: auth.user.user.id,
    by_agent: isAgent(request),
    detail,
    from_stage: from,
    to_stage: to,
  });
  mockCampaigns.nextEvent += 1;
}

/** A change of the partner: a new version and time, the live frame and the campaign's activity. */
function partnerChanged(rec: Rec, p: PartnerRec, auth: Authed, summary: string): void {
  p.version += 1;
  p.updated_at = nowIso();
  commitChange([`entity:${rec.key}`], {
    ref: rec.key,
    event_type: 'campaigns.partner.updated',
    op: 'updated',
    version: rec.version,
  });
  record(rec, auth, 'partner_updated', summary);
}

/** The campaign context with the partner of the path (404 when it is not this campaign's). */
function withPartner(
  request: Request,
  params: { key: string; id: string },
  write: boolean,
  run: (ctx: Ctx & { p: PartnerRec }) => Response | Promise<Response>,
): Promise<Response> {
  return withCampaign(request, params.key, write, (ctx) => {
    const p = ctx.rec.partners.find((x) => x.id === params.id);
    return p ? run({ ...ctx, p }) : problem(404, 'not_found', 'Partner not found');
  });
}

/** The `If-Match` check of a partner write: a problem when stale or malformed. */
function stalePartner(request: Request, rec: Rec, p: PartnerRec): Response | undefined {
  const version = expectedVersion(request);
  if (version instanceof Response) return version;
  return version !== undefined && version !== p.version
    ? versionConflict(partnerDto(rec, p) as { version: number })
    : undefined;
}

function listPartners(request: Request, key: string): Promise<Response> {
  return withCampaign(request, key, false, ({ rec }) => {
    const params = listParams(request, ['stage', 'limit', 'cursor']);
    if (params instanceof Response) return params;
    const stage = params.get('stage');
    if (stage !== null && !PARTNER_STAGE_LIST.includes(stage))
      return problem(422, 'invalid_query', `Unknown stage ${stage}`);
    const limit = params.get('limit') === null ? 100 : pageLimit(params);
    if (limit instanceof Response) return limit;
    const offset = offsetOf(params.get('cursor'));
    if (offset instanceof Response) return offset;
    const rows = rec.partners.filter((p) => stage === null || p.stage === stage);
    const next = offset + limit < rows.length ? encodeCursor({ offset: offset + limit }) : null;
    return json({
      items: rows.slice(offset, offset + limit).map((p) => partnerDto(rec, p)),
      next_cursor: next,
    });
  });
}

/** The person of a new partner: an existing CRM person, found by key or email, or a new one. */
function resolvePartnerPerson(body: Json): { key: string; name: string } | Response {
  const hasKey = body['person_key'] !== undefined && body['person_key'] !== null;
  const hasNew = body['new_person'] !== undefined && body['new_person'] !== null;
  if (hasKey === hasNew)
    return invalid('/person_key', 'Give exactly one of person_key and new_person');
  if (hasKey) {
    const found = PARTNER_DIRECTORY.find((x) => x.key === body['person_key']);
    return found
      ? { key: found.key, name: found.name }
      : invalid('/person_key', 'That person was not found');
  }
  const person = body['new_person'];
  if (!object(person)) return invalid('/new_person', 'new_person must be an object');
  const name = textBetween(person['full_name'], 1, 200);
  if (name === undefined) return invalid('/new_person/full_name', 'Enter the full name');
  const email = person['email'];
  if (email !== undefined && email !== null) {
    if (typeof email !== 'string' || !/^[^@\s]+@[^@\s]+$/.test(email.trim()))
      return invalid('/new_person/email', 'Enter a valid email');
    const known = PARTNER_DIRECTORY.find((x) => x.email === email.trim().toLowerCase());
    if (known) return { key: known.key, name: known.name };
  }
  const key = `P-${String(mockCampaigns.nextPerson)}`;
  mockCampaigns.nextPerson += 1;
  return { key, name };
}

/** `null`, the company of a known key, or `undefined` for an unknown one. */
function companyOf(key: unknown): { key: string; name: string } | null | undefined {
  if (key === null) return null;
  return typeof key === 'string' && Object.hasOwn(PARTNER_COMPANIES, key)
    ? { key, name: PARTNER_COMPANIES[key] ?? key }
    : undefined;
}

function createPartner(request: Request, key: string): Promise<Response> {
  return withCampaign(request, key, true, async ({ auth, rec }) => {
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    for (const field of Object.keys(body))
      if (!NEW_PARTNER_FIELDS.includes(field))
        return invalid(`/${field}`, `Unknown field ${field}`);
    const outlet = textBetween(body['outlet'], 1, 200);
    if (outlet === undefined) return invalid('/outlet', 'Enter the outlet');
    const stage = body['stage'] ?? 'researching';
    if (typeof stage !== 'string' || !PARTNER_STAGE_LIST.includes(stage))
      return invalid('/stage', 'Unknown stage');
    if (stage === 'access_granted') return needsAccess();
    const outletUrl = urlOrNull(body['outlet_url'] ?? null);
    if (outletUrl === undefined) return invalid('/outlet_url', 'outlet_url must be an http(s) URL');
    const notes = body['notes'] ?? '';
    if (typeof notes !== 'string' || notes.length > 5000)
      return invalid('/notes', 'Notes are at most 5000 characters');
    const company = companyOf(body['company_key'] ?? null);
    if (company === undefined) return invalid('/company_key', 'That company was not found');
    const person = resolvePartnerPerson(body);
    if (person instanceof Response) return person;
    if (rec.partners.some((x) => x.person.key === person.key))
      return moduleProblem(
        409,
        'campaigns.partner_exists',
        `${person.name} is already a partner of this campaign`,
      );
    const now = nowIso();
    const p: PartnerRec = {
      id: uuid('2', 900_000 + mockCampaigns.nextPartner),
      version: 0,
      person,
      company,
      outlet,
      outlet_url: outletUrl,
      stage,
      stage_since: todayIso(),
      access: null,
      deliverables: [],
      reach: null,
      fee: null,
      value_given: null,
      link_code: null,
      visits: null,
      leads: 0,
      lead_persons: [],
      notes,
      feedback: [],
      events: [],
      created_at: now,
      updated_at: now,
    };
    mockCampaigns.nextPartner += 1;
    addPartnerEvent(p, request, auth, 'created', '', null, stage);
    rec.partners.push(p);
    partnerChanged(rec, p, auth, `Added a partner to [[${rec.key}]]`);
    return respondPartner(rec, p, 201);
  });
}

/** Validates a replacement list of deliverables, or answers the problem. */
function deliverablesFrom(p: PartnerRec, value: unknown): DeliverableRec[] | Response {
  if (!Array.isArray(value)) return invalid('/deliverables', 'deliverables must be a list');
  const items: unknown[] = value;
  if (items.length > 20) return invalid('/deliverables', 'At most 20 deliverables');
  const out: DeliverableRec[] = [];
  for (const [i, item] of items.entries()) {
    const at = `/deliverables/${String(i)}`;
    if (!object(item)) return invalid(at, 'A deliverable must be an object');
    const kind = item['kind'];
    if (typeof kind !== 'string' || !DELIVERABLE_KIND_LIST.includes(kind))
      return invalid(`${at}/kind`, 'Unknown kind');
    const title = textBetween(item['title'], 1, 200);
    if (title === undefined) return invalid(`${at}/title`, 'Enter a title (1 to 200 characters)');
    const status = item['status'] ?? 'planned';
    if (typeof status !== 'string' || !DELIVERABLE_STATUS_LIST.includes(status))
      return invalid(`${at}/status`, 'Unknown status');
    const due = dateOrNull(item['due'] ?? null);
    if (due === undefined) return invalid(`${at}/due`, 'due must be a date');
    const publishedOn = dateOrNull(item['published_on'] ?? null);
    if (publishedOn === undefined)
      return invalid(`${at}/published_on`, 'published_on must be a date');
    const url = urlOrNull(item['url'] ?? null);
    if (url === undefined) return invalid(`${at}/url`, 'url must be an http(s) URL');
    const given = item['id'] ?? null;
    if (given !== null && !p.deliverables.some((d) => d.id === given))
      return invalid(`${at}/id`, 'That deliverable is not this partner’s');
    let id: string;
    if (typeof given === 'string') id = given;
    else {
      id = uuid('5', 900_000 + mockCampaigns.nextDeliverable);
      mockCampaigns.nextDeliverable += 1;
    }
    out.push({ id, kind, title, status, url, due, published_on: publishedOn });
  }
  return out;
}

/** Applies a merge patch to a partner (all or nothing); the changed kinds, or the problem. */
function applyPartnerPatch(p: PartnerRec, body: Json): { kinds: string[] } | Response {
  const kinds: string[] = [];
  const next: Partial<PartnerRec> = {};
  if ('outlet' in body) {
    const outlet = textBetween(body['outlet'], 1, 200);
    if (outlet === undefined) return invalid('/outlet', 'Enter the outlet');
    next.outlet = outlet;
    kinds.push('updated');
  }
  if ('outlet_url' in body) {
    const url = urlOrNull(body['outlet_url']);
    if (url === undefined) return invalid('/outlet_url', 'outlet_url must be an http(s) URL');
    next.outlet_url = url;
    kinds.push('updated');
  }
  if ('notes' in body) {
    const notes = body['notes'] ?? '';
    if (typeof notes !== 'string' || notes.length > 5000)
      return invalid('/notes', 'Notes are at most 5000 characters');
    next.notes = notes;
    kinds.push('updated');
  }
  if ('company_key' in body) {
    const company = companyOf(body['company_key']);
    if (company === undefined) return invalid('/company_key', 'That company was not found');
    next.company = company;
    kinds.push('updated');
  }
  for (const field of ['fee', 'value_given'] as const) {
    if (!(field in body)) continue;
    const value = body[field];
    const parsed = value === null ? null : money(value);
    if (parsed === undefined || (parsed !== null && parsed.amount_minor < 0))
      return invalid(`/${field}`, 'Enter an amount and a currency');
    next[field] = parsed;
    kinds.push('updated');
  }
  if ('reach' in body) {
    const value = body['reach'];
    if (value === null) next.reach = null;
    else {
      if (!object(value)) return invalid('/reach', 'reach must be an object');
      const audience = value['audience'];
      if (typeof audience !== 'number' || !Number.isInteger(audience) || audience < 0)
        return invalid('/reach/audience', 'audience must be a whole number');
      const asOf = value['as_of'];
      if (!isDate(asOf)) return invalid('/reach/as_of', 'as_of must be a date');
      const source = textBetween(value['source'], 1, 500);
      if (source === undefined) return invalid('/reach/source', 'Say where the number comes from');
      next.reach = { audience, as_of: asOf, source };
    }
    kinds.push('reach');
  }
  if ('deliverables' in body) {
    const list = deliverablesFrom(p, body['deliverables']);
    if (list instanceof Response) return list;
    next.deliverables = list;
    kinds.push('deliverable');
  }
  Object.assign(p, next);
  return { kinds };
}

/** Validates an access grant, or answers the problem. */
function accessFrom(body: Json): AccessRec | Response {
  for (const field of Object.keys(body))
    if (!ACCESS_FIELDS.includes(field)) return invalid(`/${field}`, `Unknown field ${field}`);
  const kind = body['kind'];
  if (typeof kind !== 'string' || !ACCESS_KIND_LIST.includes(kind))
    return invalid('/kind', 'Choose trial, free_plan or other');
  const granted = body['granted_at'];
  if (!isDate(granted)) return invalid('/granted_at', 'granted_at must be a date');
  const rawLength = body['length_days'] ?? null;
  const length =
    rawLength === null
      ? null
      : typeof rawLength === 'number' &&
          Number.isInteger(rawLength) &&
          rawLength >= 1 &&
          rawLength <= 3650
        ? rawLength
        : undefined;
  if (length === undefined) return invalid('/length_days', 'length_days is from 1 to 3650');
  let expires: string | null = null;
  const given = body['expires_at'] ?? null;
  if (given !== null) {
    if (!isDate(given)) return invalid('/expires_at', 'expires_at must be a date');
    if (given < granted) return invalid('/expires_at', 'expires_at cannot be before granted_at');
    expires = given;
  } else if (length !== null) {
    expires = addDays(granted, length);
  }
  const note = body['note'] ?? '';
  if (typeof note !== 'string' || note.length > 2000)
    return invalid('/note', 'A note is at most 2000 characters');
  const workspace = body['workspace'] ?? '';
  if (typeof workspace !== 'string' || workspace.length > 200)
    return invalid('/workspace', 'A workspace is at most 200 characters');
  return {
    kind,
    granted_at: granted,
    expires_at: expires,
    length_days: length,
    workspace,
    note,
  };
}

/** `:toTask` title when none is given: derived from the quote. */
const taskTitleFor = (quote: string): string => {
  const flat = quote.replace(/\s+/g, ' ').trim();
  return `Partner feedback: ${flat.length > 80 ? `${flat.slice(0, 79)}…` : flat}`;
};

const noStore = { 'Cache-Control': 'no-store' };

const partnerHandlers: HttpHandler[] = [
  http.get<{ key: string }>('/api/v1/campaigns/:key/partners', ({ request, params }) =>
    listPartners(request, params.key),
  ),
  http.post<{ key: string }>('/api/v1/campaigns/:key/partners', ({ request, params }) =>
    createPartner(request, params.key),
  ),
  http.get<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/partners/:id',
    ({ request, params }) =>
      withPartner(request, params, false, ({ rec, p }) =>
        HttpResponse.json(partnerDetail(rec, p), {
          headers: { ...noStore, ...etag(p.version) },
        }),
      ),
  ),
  http.patch<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/partners/:id',
    ({ request, params }) =>
      withPartner(request, params, true, async ({ auth, rec, p }) => {
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        for (const field of Object.keys(body))
          if (!PATCH_PARTNER_FIELDS.includes(field))
            return invalid(`/${field}`, `Unknown field ${field}`);
        const stale = stalePartner(request, rec, p);
        if (stale) return stale;
        if (Object.keys(body).length === 0) return respondPartner(rec, p);
        const applied = applyPartnerPatch(p, body);
        if (applied instanceof Response) return applied;
        const details: Record<string, string> = {
          deliverable: 'Updated the deliverables',
          reach: 'Updated the reach',
          updated: 'Edited the partner',
        };
        for (const kind of new Set(applied.kinds))
          addPartnerEvent(p, request, auth, kind, details[kind] ?? '');
        partnerChanged(rec, p, auth, `Edited a partner of [[${rec.key}]]`);
        return respondPartner(rec, p);
      }),
  ),
  http.delete<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/partners/:id',
    ({ request, params }) =>
      withPartner(request, params, true, ({ auth, rec, p }) => {
        if (isAgent(request)) return AGENT_PARTNER();
        rec.partners.splice(rec.partners.indexOf(p), 1);
        commitChange([`entity:${rec.key}`], {
          ref: rec.key,
          event_type: 'campaigns.partner.updated',
          op: 'updated',
          version: rec.version,
        });
        record(rec, auth, 'partner_updated', `Removed a partner from [[${rec.key}]]`);
        return new HttpResponse(null, { status: 204 });
      }),
  ),
  http.post<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/partners/:id\\:move',
    ({ request, params }) =>
      withPartner(request, params, true, async ({ auth, rec, p }) => {
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        const stage = body['stage'];
        if (typeof stage !== 'string' || !PARTNER_STAGE_LIST.includes(stage))
          return invalid('/stage', 'Unknown stage');
        const note = body['note'] ?? '';
        if (typeof note !== 'string' || note.length > 500)
          return invalid('/note', 'A note is at most 500 characters');
        const stale = stalePartner(request, rec, p);
        if (stale) return stale;
        if (stage === p.stage) return respondPartner(rec, p);
        if (stage === 'access_granted' && p.access === null) return needsAccess();
        const from = p.stage;
        p.stage = stage;
        p.stage_since = todayIso();
        addPartnerEvent(p, request, auth, 'stage', note.trim(), from, stage);
        partnerChanged(rec, p, auth, `Moved a partner of [[${rec.key}]]`);
        return respondPartner(rec, p);
      }),
  ),
  http.post<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/partners/:id\\:recordAccess',
    ({ request, params }) =>
      withPartner(request, params, true, async ({ auth, rec, p }) => {
        if (isAgent(request)) return AGENT_PARTNER();
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        const access = accessFrom(body);
        if (access instanceof Response) return access;
        const stale = stalePartner(request, rec, p);
        if (stale) return stale;
        p.access = access;
        const days = access.length_days === null ? '' : `, ${String(access.length_days)} days`;
        addPartnerEvent(p, request, auth, 'access', `${access.kind}${days}`);
        if (BEFORE_ACCESS.includes(p.stage)) {
          const from = p.stage;
          p.stage = 'access_granted';
          p.stage_since = todayIso();
          addPartnerEvent(p, request, auth, 'stage', '', from, 'access_granted');
        }
        partnerChanged(rec, p, auth, `Recorded access for a partner of [[${rec.key}]]`);
        return respondPartner(rec, p);
      }),
  ),
  http.post<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/partners/:id\\:createLink',
    ({ request, params }) =>
      withPartner(request, params, true, async ({ auth, rec, p }) => {
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        if (p.link_code !== null)
          return moduleProblem(
            409,
            'campaigns.partner_link_exists',
            'This partner already has a tracked link',
          );
        const codes = new Set(
          [...mockCampaigns.items.values()].flatMap((r) => r.links.map((l) => l.code)),
        );
        const base = slugify(p.outlet) || 'partner';
        let code = base;
        for (let n = 2; codes.has(code); n += 1) code = `${base}-${String(n)}`;
        const made = newLink(rec, {
          destination_url: body['destination_url'],
          utm_source: base,
          utm_medium: 'partner',
          placement: 'review',
          code,
          partner_ref: p.id,
        });
        if (made instanceof Response) return made;
        rec.links.push(made.link);
        p.link_code = made.link.code;
        addPartnerEvent(p, request, auth, 'link', made.link.code);
        partnerChanged(rec, p, auth, `Created a tracked link for a partner of [[${rec.key}]]`);
        return HttpResponse.json(
          { partner: partnerDto(rec, p), link: made.link, warnings: made.warnings },
          { headers: { ...noStore, ...etag(p.version) } },
        );
      }),
  ),
  http.post<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/partners/:id/feedback',
    ({ request, params }) =>
      withPartner(request, params, true, async ({ auth, rec, p }) => {
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        const quote = textBetween(body['quote'], 1, 2000);
        if (quote === undefined) return invalid('/quote', 'Enter the quote (1 to 2000 characters)');
        const source = body['source'] ?? '';
        if (typeof source !== 'string' || source.length > 500)
          return invalid('/source', 'A source is at most 500 characters');
        const feedback: FeedbackRec = {
          id: uuid('3', 900_000 + mockCampaigns.nextFeedback),
          quote,
          source,
          created_by: auth.user.user.id,
          created_at: nowIso(),
          task_key: null,
          product_feedback: false,
          product_note_key: null,
        };
        mockCampaigns.nextFeedback += 1;
        p.feedback.push(feedback);
        addPartnerEvent(p, request, auth, 'feedback', 'Recorded feedback');
        partnerChanged(rec, p, auth, `Recorded feedback of a partner of [[${rec.key}]]`);
        return HttpResponse.json(feedbackDto(p, feedback), { status: 201, headers: noStore });
      }),
  ),
  http.delete<{ key: string; id: string; fid: string }>(
    '/api/v1/campaigns/:key/partners/:id/feedback/:fid',
    ({ request, params }) =>
      withPartner(request, params, true, ({ auth, rec, p }) => {
        if (isAgent(request)) return AGENT_PARTNER();
        const index = p.feedback.findIndex((f) => f.id === params.fid);
        if (index < 0) return problem(404, 'not_found', 'Feedback not found');
        p.feedback.splice(index, 1);
        partnerChanged(rec, p, auth, `Deleted feedback of a partner of [[${rec.key}]]`);
        return new HttpResponse(null, { status: 204 });
      }),
  ),
  http.post<{ key: string; id: string; fid: string }>(
    '/api/v1/campaigns/:key/partners/:id/feedback/:fid\\:toTask',
    ({ request, params }) =>
      withPartner(request, params, true, async ({ auth, rec, p }) => {
        const feedback = p.feedback.find((f) => f.id === params.fid);
        if (!feedback) return problem(404, 'not_found', 'Feedback not found');
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        const given = body['title'] ?? null;
        const title = given === null ? taskTitleFor(feedback.quote) : textBetween(given, 1, 255);
        if (title === undefined) return invalid('/title', 'A title is from 1 to 255 characters');
        if (feedback.task_key === null) {
          const row = addTaskRow(rec, title, 'todo', null, null);
          feedback.task_key = row.task_key;
          commitChange(['collection:tasks', `entity:${row.task_key}`], {
            ref: row.task_key,
            event_type: 'tasks.task.created',
            op: 'created',
          });
          addPartnerEvent(p, request, auth, 'feedback', 'Made a task of the feedback');
          partnerChanged(rec, p, auth, `Made a task of feedback in [[${rec.key}]]`);
        }
        return json(feedbackDto(p, feedback));
      }),
  ),
  http.post<{ key: string; id: string; fid: string }>(
    '/api/v1/campaigns/:key/partners/:id/feedback/:fid\\:sendToProduct',
    ({ request, params }) =>
      withPartner(request, params, true, ({ auth, rec, p }) => {
        const feedback = p.feedback.find((f) => f.id === params.fid);
        if (!feedback) return problem(404, 'not_found', 'Feedback not found');
        if (!feedback.product_feedback) {
          if (!mockCampaigns.feedbackSpace)
            return moduleProblem(
              409,
              'campaigns.feedback_space_missing',
              'There is no product feedback space to send this to',
            );
          feedback.product_feedback = true;
          feedback.product_note_key = `N-${String(mockCampaigns.nextNote)}`;
          mockCampaigns.nextNote += 1;
          addPartnerEvent(p, request, auth, 'feedback', 'Sent the feedback to the product space');
          partnerChanged(rec, p, auth, `Sent feedback of [[${rec.key}]] to the product space`);
        }
        return json(feedbackDto(p, feedback));
      }),
  ),
];

// ---- handlers ----------------------------------------------------------------------------

export const campaignHandlers: HttpHandler[] = [
  http.get('/api/v1/campaigns', ({ request }) => listCampaigns(request)),
  http.post('/api/v1/campaigns', ({ request }) => createCampaign(request)),
  http.post('/api/v1/campaigns\\:query', ({ request }) => queryCampaigns(request)),
  // `GET /campaigns/templates` and the template editor routes are in `campaigns-v1.ts`.
  http.post('/api/v1/campaigns\\:utm', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    let url: URL;
    try {
      url = new URL(typeof body['destination_url'] === 'string' ? body['destination_url'] : '');
    } catch {
      return invalid('/destination_url', 'destination_url must be an http(s) URL');
    }
    if (url.protocol !== 'https:' && url.protocol !== 'http:')
      return invalid('/destination_url', 'destination_url must be an http(s) URL');
    if (typeof body['source'] !== 'string' || body['source'].trim() === '')
      return invalid('/source', 'source is required');
    if (typeof body['medium'] !== 'string' || body['medium'].trim() === '')
      return invalid('/medium', 'medium is required');
    const term = typeof body['term'] === 'string' && body['term'] !== '' ? body['term'] : null;
    const content = typeof body['content'] === 'string' ? body['content'] : '';
    const campaign = typeof body['slug'] === 'string' ? body['slug'] : '';
    const built = buildUrl(url.toString(), {
      source: body['source'],
      medium: body['medium'],
      campaign,
      content,
      term,
    });
    const params = Object.fromEntries(new URL(built).searchParams);
    return json({ url: built, params, warnings: [] });
  }),
  http.get<{ key: string }>('/api/v1/campaigns/:key', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ auth, rec }) => respond(rec, auth)),
  ),
  http.patch<{ key: string }>('/api/v1/campaigns/:key', ({ request, params }) =>
    withCampaign(request, params.key, true, async ({ auth, rec }) => {
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const version = expectedVersion(request);
      if (version instanceof Response) return version;
      if (version !== undefined && version !== rec.version)
        return versionConflict(campaignDto(rec, auth) as { version: number });
      if (isAgent(request) && 'budget_planned' in body) return proposed();
      const failure = applyPatch(rec, body);
      if (failure) return failure;
      touch(rec);
      commit(rec, 'updated');
      const fields = Object.keys(body).sort();
      record(rec, auth, 'updated', `Updated [[${rec.key}]]: ${fields.join(', ')}`, {
        changes: Object.fromEntries(fields.map((f) => [f, {}])),
      });
      return respond(rec, auth);
    }),
  ),
  ...ACTIONS.map((action) =>
    http.post<{ key: string }>(`/api/v1/campaigns/:key\\:${action}`, ({ request, params }) =>
      lifecycle(request, params.key, action),
    ),
  ),
  http.post<{ key: string }>('/api/v1/campaigns/:key\\:correctVerdict', ({ request, params }) =>
    withCampaign(
      request,
      params.key,
      true,
      async ({ auth, rec }) => {
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        if (isAgent(request)) return proposed();
        if (rec.status !== 'closed' || !rec.verdict)
          return moduleProblem(409, 'campaigns.invalid_transition', 'Only a closed campaign');
        if (!isAdmin(auth) && rec.owner !== auth.user.user.id)
          return problem(403, 'forbidden', 'Only the owner or an admin can do this');
        if (textOr(body['reason'], '').trim() === '')
          return invalid('/reason', 'A correction needs a reason');
        // The server corrects the learning only (`{learn, reason}`), and logs the correction.
        const corrections = Array.isArray(rec.verdict['corrections'])
          ? rec.verdict['corrections']
          : [];
        rec.verdict = {
          ...rec.verdict,
          learn: textOr(body['learn'], ''),
          corrections: [
            ...(corrections as unknown[]),
            {
              at: nowIso(),
              by: userRef(auth.user.user.id),
              reason: textOr(body['reason'], ''),
              was: textOr(rec.verdict['learn'], ''),
            },
          ],
        };
        touch(rec);
        commit(rec, 'updated');
        record(rec, auth, 'verdict_corrected', `Corrected the verdict of [[${rec.key}]]`);
        return respond(rec, auth);
      },
      { allowClosed: true },
    ),
  ),
  // Goals.
  http.get<{ key: string }>('/api/v1/campaigns/:key/goals', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) =>
      json([...rec.goals].reverse().map(goalDto)),
    ),
  ),
  http.post<{ key: string }>('/api/v1/campaigns/:key/goals', ({ request, params }) =>
    withCampaign(request, params.key, true, async ({ auth, rec }) => {
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      if (isAgent(request)) return proposed();
      const goal = newGoal(rec, auth, body);
      if (goal instanceof Response) return goal;
      rec.goals.push(goal);
      touch(rec);
      commit(rec, 'updated');
      record(
        rec,
        auth,
        goal.version === 1 ? 'goal_set' : 'goal_changed',
        `${goal.version === 1 ? 'Set' : 'Changed'} the goal of [[${rec.key}]]`,
      );
      return json(goalDto(goal), 201);
    }),
  ),
  // Tracked links.
  http.get<{ key: string }>('/api/v1/campaigns/:key/links', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => json(rec.links)),
  ),
  http.post<{ key: string }>('/api/v1/campaigns/:key/links', ({ request, params }) =>
    withCampaign(request, params.key, true, async ({ auth, rec }) => {
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const made = newLink(rec, body);
      if (made instanceof Response) return made;
      rec.links.push(made.link);
      rec.updated_at = nowIso();
      commit(rec, 'updated');
      record(rec, auth, 'link_created', `Added a tracked link to [[${rec.key}]]`);
      return json({ ...made.link, warnings: made.warnings }, 201);
    }),
  ),
  http.post<{ key: string; code: string }>(
    '/api/v1/campaigns/:key/links/:code\\:archive',
    ({ request, params }) =>
      withCampaign(request, params.key, true, ({ auth, rec }) => {
        const link = rec.links.find((l) => l.code === params.code);
        if (!link) return problem(404, 'not_found', 'Link not found');
        link.archived = true;
        rec.updated_at = nowIso();
        commit(rec, 'updated');
        record(rec, auth, 'link_archived', `Archived a tracked link of [[${rec.key}]]`);
        return json(link);
      }),
  ),
  // Spend.
  http.get<{ key: string }>('/api/v1/campaigns/:key/spend', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => json(spendSummary(rec))),
  ),
  http.post<{ key: string }>('/api/v1/campaigns/:key/spend', ({ request, params }) =>
    withCampaign(request, params.key, true, async ({ auth, rec }) => {
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      if (isAgent(request)) return AGENT_SPEND();
      if (!isDate(body['date'])) return invalid('/date', 'date must be a date');
      const amount = money(body['amount']);
      if (!amount || amount.amount_minor <= 0)
        return invalid('/amount', 'Enter an amount above zero');
      if (amount.currency !== companyCurrency()) return currencyMismatch('/amount/currency');
      const entry: SpendRec = {
        id: uuid('1', 100_000 + mockCampaigns.nextSpend),
        date: body['date'],
        amount,
        channel:
          typeof body['channel'] === 'string' && body['channel'] !== '' ? body['channel'] : null,
        note: typeof body['note'] === 'string' && body['note'] !== '' ? body['note'] : null,
        invoice_url: typeof body['invoice_url'] === 'string' ? body['invoice_url'] : null,
        created_by: auth.user.user.id,
        history: [],
        created_at: nowIso(),
        version: 1,
      };
      mockCampaigns.nextSpend += 1;
      rec.spend.push(entry);
      touch(rec);
      commit(rec, 'updated');
      record(rec, auth, 'spend_updated', `Added a spend entry to [[${rec.key}]]`);
      return json(spendDto(entry), 201);
    }),
  ),
  http.patch<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/spend/:id',
    ({ request, params }) =>
      withCampaign(request, params.key, true, async ({ auth, rec }) => {
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        if (isAgent(request)) return AGENT_SPEND();
        const entry = rec.spend.find((s) => s.id === params.id);
        if (!entry) return problem(404, 'not_found', 'Spend entry not found');
        const version = expectedVersion(request);
        if (version instanceof Response) return version;
        if (version !== undefined && version !== entry.version)
          return versionConflict(spendDto(entry) as { version: number });
        const from: Json = {};
        const to: Json = {};
        if ('date' in body) {
          if (!isDate(body['date'])) return invalid('/date', 'date must be a date');
          from['date'] = entry.date;
          to['date'] = body['date'];
        }
        if ('amount' in body) {
          const amount = money(body['amount']);
          if (!amount || amount.amount_minor <= 0)
            return invalid('/amount', 'Enter an amount above zero');
          if (amount.currency !== companyCurrency()) return currencyMismatch('/amount/currency');
          from['amount'] = entry.amount;
          to['amount'] = amount;
        }
        for (const field of ['channel', 'note', 'invoice_url'] as const) {
          if (!(field in body)) continue;
          const value = body[field];
          if (value !== null && typeof value !== 'string') return invalid(`/${field}`, 'Use text');
          from[field] = entry[field];
          to[field] = value === '' ? null : value;
        }
        if (Object.keys(to).length === 0) return respondSpend(entry);
        Object.assign(entry, to);
        entry.history.push({ at: nowIso(), by: auth.user.user.id, from, to });
        entry.version += 1;
        touch(rec);
        commit(rec, 'updated');
        record(rec, auth, 'spend_updated', `Edited a spend entry of [[${rec.key}]]`);
        return respondSpend(entry);
      }),
  ),
  http.delete<{ key: string; id: string }>(
    '/api/v1/campaigns/:key/spend/:id',
    ({ request, params }) =>
      withCampaign(request, params.key, true, ({ auth, rec }) => {
        if (isAgent(request)) return AGENT_SPEND();
        const index = rec.spend.findIndex((s) => s.id === params.id);
        if (index < 0) return problem(404, 'not_found', 'Spend entry not found');
        rec.spend.splice(index, 1);
        touch(rec);
        commit(rec, 'updated');
        record(rec, auth, 'spend_updated', `Deleted a spend entry of [[${rec.key}]]`);
        return new HttpResponse(null, { status: 204 });
      }),
  ),
  // The Tasks accept call for a task of a campaign's index (plan R7). A key that is not in an
  // index, or that the Tasks mock owns, falls through to the Tasks mock.
  http.post<{ key: string }>('/api/v1/tasks/:key\\:accept', async ({ request, params }) => {
    const rec = [...mockCampaigns.items.values()].find((r) =>
      r.tasks.some((t) => t.task_key === params.key),
    );
    const row = rec?.tasks.find((t) => t.task_key === params.key);
    if (!rec || !row || readMockTask(params.key)) return undefined;
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (row.status !== 'suggested')
      return problem(409, 'tasks.not_suggested', 'Only a suggested task can be accepted');
    const body = await jsonBody(request);
    row.status = !(body instanceof Response) && body['status'] === 'backlog' ? 'backlog' : 'todo';
    row.updated_at = nowIso();
    commitChange(['collection:tasks', `entity:${row.task_key}`], {
      ref: row.task_key,
      event_type: 'tasks.task.updated',
      op: 'updated',
    });
    return json({ key: row.task_key, status: row.status });
  }),
  // The task index.
  http.get<{ key: string }>('/api/v1/campaigns/:key/tasks', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) =>
      json(
        rec.tasks.map((t) => ({
          task_key: t.task_key,
          title: t.title,
          status: t.status,
          owner: t.owner === null ? null : userRef(t.owner),
          due_date: t.due_date,
          updated_at: t.updated_at,
        })),
      ),
    ),
  ),
  http.post<{ key: string }>('/api/v1/campaigns/:key/tasks', ({ request, params }) =>
    withCampaign(request, params.key, true, async ({ rec }) => {
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const title = typeof body['title'] === 'string' ? body['title'].trim() : '';
      if (title === '') return invalid('/title', 'A task needs a title');
      const assignee = typeof body['assignee_id'] === 'string' ? body['assignee_id'] : null;
      if (assignee !== null && !personById(assignee))
        return moduleProblem(422, 'campaigns.unknown_person', 'That person was not found');
      const row = addTaskRow(
        rec,
        title,
        body['mode'] === 'suggest' ? 'suggested' : 'todo',
        assignee,
        isDate(body['due_date']) ? body['due_date'] : null,
      );
      commitChange(['collection:tasks', `entity:${row.task_key}`], {
        ref: row.task_key,
        event_type: 'tasks.task.created',
        op: 'created',
      });
      return json({ task_key: row.task_key }, 201);
    }),
  ),
  ...partnerHandlers,
];

function respondSpend(entry: SpendRec): Response {
  return HttpResponse.json(spendDto(entry), {
    headers: { 'Cache-Control': 'no-store', ...etag(entry.version) },
  });
}

/** The `MC-n` ref as the resolver answers it (a campaign created in the session included). */
export function resolveMockCampaignRef(ref: string, userId: string): ResolvedRefDto | undefined {
  const m = /^MC-(\d+)$/i.exec(ref);
  if (!m) return undefined;
  const user = findMockUser(userId);
  if (!user || user.role === 'guest') return undefined;
  const rec = findRec(`MC-${m[1] ?? ''}`);
  if (!rec) return undefined;
  return {
    ref: rec.key,
    canonical_ref: rec.key,
    id: rec.id,
    module: 'campaigns',
    entity_type: 'campaign',
    title: rec.name,
    chip_state: rec.status,
    state: 'active',
    url: `/campaigns/${rec.key}`,
  };
}

/** The `MC-` key of the campaign a partner belongs to, for the CRM item's `campaign_ref`. */
export function mockPartnerCampaignKey(partnerId: string): string | undefined {
  for (const rec of mockCampaigns.items.values())
    if (rec.partners.some((x) => x.id === partnerId)) return rec.key;
  return undefined;
}

/**
 * The Campaigns consumer of a mail send (ADR-0110 section 5): the partner's history gains a
 * `mail_sent` event. `partnerId` is the partner's id (the compose dialog's `source_ref.ref`);
 * returns whether a partner was found.
 */
export function recordMockPartnerMail(partnerId: string, userId: string, subject: string): boolean {
  for (const rec of mockCampaigns.items.values()) {
    const p = rec.partners.find((x) => x.id === partnerId);
    if (!p) continue;
    p.events.push({
      id: uuid('4', 900_000 + mockCampaigns.nextEvent),
      kind: 'mail_sent',
      at: nowIso(),
      actor: userId,
      by_agent: false,
      detail: subject,
      from_stage: null,
      to_stage: null,
    });
    mockCampaigns.nextEvent += 1;
    return true;
  }
  return false;
}
