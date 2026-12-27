import type {
  AccountLink,
  AddContact,
  AddSuggestion,
  Board,
  BoardColumn,
  CloseDeal,
  Company,
  CompanyPatch,
  CompanyRevenue,
  CompanyRow,
  CompanyView,
  Contact,
  ContactPatch,
  CreateCompany,
  CreateDeal,
  CreatePerson,
  CustomFieldDefinition,
  Deal,
  DealCard,
  DealPatch,
  DealSummary,
  FieldValue,
  FollowUpSignal,
  MatchOverride,
  MergeFieldDiff,
  MergeMoves,
  MergePreview,
  MergeSide,
  MoveDeal,
  NextAction,
  Person,
  PersonPatch,
  PersonRow,
  Pipeline,
  ReopenDeal,
  ResolvedRefDto,
  Resolution,
  RevenueLine,
  SetMatchOverride,
  SetNextAction,
  Signal,
  SignalLine,
  SignalModule,
  SignalPage,
  Suggestion,
  TimelineItem,
  TimelinePage,
} from '@wrapt/api-client/platform';
import { generateKeyBetween, generateNKeysBetween } from 'fractional-indexing';
import { http, HttpResponse, type HttpHandler } from 'msw';
import {
  FIXTURE_ACCOUNTS,
  FIXTURE_COMPANIES,
  FIXTURE_MOVEMENTS,
  FIXTURE_REVENUE,
  FIXTURE_SIGNALS,
  FIXTURE_WEB_WEEK,
  LOST_REASONS,
  PIPELINE_ID,
  PIPELINE_SLUG,
  PRICE_PER_SEAT_CENTS,
  STAGES,
  fixtureId,
  ownerId,
  signalId,
} from './crm-fixtures';
import {
  catalogPriceById,
  initialRule,
  isOffered,
  linkSkip,
  liveSnapshot,
  mockPricing,
  previewRule,
  pricingInvalid,
  resetMockPricing,
  snapshotOf,
  stageHints,
  validateRule,
  valueDeal,
  weightedOf,
  type DealPriceView,
  type PricedInput,
  type PricingDeal,
  type PricingRule,
  type Valued,
} from './crm-pricing';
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
  problem,
  versionConflict,
  type Authed,
} from './http';
import { commitChange } from './realtime';
import { createMockTask, mockTaskDoneListeners, registerMockTask } from './tasks';

/**
 * `/api/v1/companies*`, `/deals*`, `/people*` and `/crm/*` for `pnpm dev:mock` and the tests
 * (CC4b P1): the contract of CC4a as built, shaped by the generated types. Lists with views and
 * the text DSL, the board with column totals and `next_cursor`, its column continuation, move,
 * close and reopen with the `409 existing` of a second open deal, `resolve` and the `409`
 * duplicate on create, contacts, domains, the timeline, suggestions and the next action. Data
 * classes: emails, phone and LinkedIn are masked without `crm.pii`. Fictional data; no time runs.
 */

type Json = Record<string, unknown>;

interface PersonRec {
  key: string;
  number: number;
  id: string;
  full_name: string;
  emails: { email: string; primary: boolean }[];
  phone: string | null;
  linkedin_url: string | null;
  custom: Json;
  version: number;
  last_meeting_at: string | null;
  created_at: string;
  updated_at: string;
  /** Set when the person was merged: the survivor's key (CC6). */
  mergedInto?: string;
}

interface ContactRec {
  person: string;
  title: string | null;
  primary: boolean;
  current: boolean;
}

interface CompanyRec {
  key: string;
  number: number;
  id: string;
  name: string;
  website: string | null;
  owner_id: string | null;
  source: string | null;
  relationship: NonNullable<Company['relationship']> | null;
  status: Company['status'];
  custom: Json;
  domains: { domain: string; is_primary: boolean; source: string }[];
  contacts: ContactRec[];
  version: number;
  created_at: string;
  updated_at: string;
  last_activity_at: string | null;
  last_meeting_at: string | null;
  next_meeting_at: string | null;
  /** The producer of the enrichment, for provenance markers. */
  enriched: boolean;
  meetings: number;
  tasks: number;
  /** Set when the company was merged: the survivor's key (CC6). */
  mergedInto?: string;
}

interface DealRec {
  key: string;
  number: number;
  id: string;
  company: string;
  stage: string;
  status: Deal['status'];
  rank: string;
  owner_id: string | null;
  source: string | null;
  lost_reason: string | null;
  closed_at: string | null;
  stage_entered_at: string;
  value_manual: number | null;
  /** The value stored on a deal with no price: what it had before, never computed again. */
  stored_cents: number | null;
  /** Whether the typed amount is monthly or one-time (it keeps its kind through the modes). */
  manual_kind: 'recurring' | 'one_time';
  /** The Stripe price picked, as snapshotted when it was picked (ADR-0111). */
  price: DealPriceView | null;
  /** The typed quantity; null uses the counted field. */
  quantity: number | null;
  /** The value a closed deal keeps when the rule changes or it closes. */
  frozen: { mrr: number | null; one: number | null } | null;
  next_action: NextAction | null;
  custom: Json;
  version: number;
  created_at: string;
  updated_at: string;
  /** Set when the deal lost a merge: the surviving deal's key (CC6). */
  mergedInto?: string;
}

interface SignalRec {
  id: string;
  company: string;
  source: SignalModule;
  rule: Signal['rule'];
  severity: Signal['severity'];
  text: string;
  occurred_at: string;
  acknowledged_at: string | null;
  acknowledged_by: Signal['acknowledged_by'];
  evidence: Signal['evidence'];
}

interface AccountRec {
  company: string;
  link: AccountLink;
  /** Weekly active users of the account, for the company summary. */
  wau: number;
}

interface TimelineRec extends TimelineItem {
  group:
    'crm' | 'meeting' | 'task' | 'note' | 'signal' | 'web' | 'product' | 'revenue' | 'ab' | 'email';
  /** Items of kinds the viewer may not read are only counted. */
  private?: boolean;
}

const day = (d: string): string => `${d}T09:00:00.000Z`;
const stageName = new Map<string, string>();
const kindOf = (stage: string) => STAGES.find((s) => s.key === stage)?.kind ?? 'open';

export const mockCrm = {
  companies: [] as CompanyRec[],
  deals: [] as DealRec[],
  persons: [] as PersonRec[],
  suggestions: [] as Suggestion[],
  overrides: [] as MatchOverride[],
  timeline: [] as TimelineRec[],
  signals: [] as SignalRec[],
  accounts: [] as AccountRec[],
  lostReasons: [] as string[],
  pipelineVersion: 1,
  leadUserId: null as string | null,
  /** Answers kept per `Idempotency-Key` of a company create, as the backend caches them. */
  idempotency: new Map<string, { body: string; status: number; text: string; type: string }>(),
  nextCompany: 1,
  nextDeal: 1,
  nextPerson: 1,
  nextTask: 301,
  delayMs: 0,
  /** Cards per column when the request names no `limit_per_stage` (tests lower it). */
  boardLimit: 50,
  /** Set to make the next write answer with this status. */
  failNext: undefined as
    { status: number; code: string; extra?: Record<string, unknown> } | undefined,
  writes: [] as { method: string; path: string; body: unknown; ifMatch: string | null }[],
};

const actorOf = (userId: string) => ({ type: 'user' as const, user_id: userId });
const attribution = (userId: string) => ({ user_id: userId, via: actorOf(userId) });
const MAYA = MOCK_USERS[0]?.user.id ?? '';

function buildAll(): void {
  mockCrm.companies = [];
  mockCrm.deals = [];
  mockCrm.persons = [];
  mockCrm.timeline = [];
  mockCrm.signals = [];
  mockCrm.accounts = [];
  stageName.clear();
  for (const s of STAGES) stageName.set(s.key, s.name);
  mockCrm.lostReasons = [...LOST_REASONS];
  mockCrm.pipelineVersion = 1;
  resetMockPricing();
  mockCrm.leadUserId = null;
  mockCrm.overrides = [];
  mockCrm.failNext = undefined;
  mockCrm.writes = [];
  mockCrm.delayMs = 0;
  mockCrm.idempotency.clear();
  mockCrm.boardLimit = 50;
  mockCrm.nextTask = 301;

  const ranks = new Map<string, string[]>();
  for (const s of STAGES) {
    const n = FIXTURE_COMPANIES.filter((c) => c.stage === s.key).length;
    ranks.set(s.key, n === 0 ? [] : generateNKeysBetween(null, null, n));
  }
  let person = 0;
  FIXTURE_COMPANIES.forEach((fx, index) => {
    const n = index + 1;
    const key = `C-${String(n)}`;
    const dealKey = `D-${String(n)}`;
    const owner = ownerId(fx.owner);
    const contacts: ContactRec[] = fx.contacts.map((c, position) => {
      person += 1;
      const p: PersonRec = {
        key: `P-${String(person)}`,
        number: person,
        id: fixtureId('p', person),
        full_name: c.name,
        emails: [{ email: c.email, primary: true }],
        phone: null,
        linkedin_url: null,
        custom: {},
        version: 1,
        last_meeting_at: fx.meetings > 0 && position === 0 ? day('2026-10-15') : null,
        created_at: day(fx.since),
        updated_at: day(fx.since),
      };
      mockCrm.persons.push(p);
      return { person: p.key, title: c.title, primary: position === 0, current: true };
    });
    const company: CompanyRec = {
      key,
      number: n,
      id: fixtureId('c', n),
      name: fx.name,
      website: fx.site,
      owner_id: owner,
      source: fx.source,
      relationship: kindOf(fx.stage) === 'won' ? 'customer' : 'prospect',
      status: 'active',
      custom: {
        org_size: fx.orgSize,
        seats: fx.seats,
        use_cases: fx.useCases,
        industry: fx.industry,
        regions: fx.regions,
        languages: fx.languages,
        existing_customer: fx.existing,
      },
      domains: [{ domain: fx.site, is_primary: true, source: 'manual' }],
      contacts,
      version: 1,
      created_at: day(fx.since),
      updated_at: day(fx.since),
      last_activity_at: day(fx.since),
      last_meeting_at: fx.meetings > 0 ? day('2026-10-15') : null,
      next_meeting_at: fx.next?.[0] === 'Meeting' ? day(fx.next[1]) : null,
      enriched: index < 3,
      meetings: fx.meetings,
      tasks: fx.tasks,
    };
    mockCrm.companies.push(company);
    const stageRanks = ranks.get(fx.stage) ?? [];
    const rank = stageRanks.shift() ?? 'a0';
    const closed = kindOf(fx.stage) !== 'open';
    const deal: DealRec = {
      key: dealKey,
      number: n,
      id: fixtureId('d', n),
      company: key,
      stage: fx.stage,
      status: kindOf(fx.stage) === 'open' ? 'open' : kindOf(fx.stage),
      rank,
      owner_id: owner,
      source: fx.source,
      lost_reason: fx.lostReason ?? null,
      closed_at: closed ? day(fx.since) : null,
      stage_entered_at: day(fx.since),
      value_manual: null,
      stored_cents: fx.seats * PRICE_PER_SEAT_CENTS,
      manual_kind: 'recurring',
      price: null,
      quantity: null,
      frozen: null,
      next_action: fx.next
        ? {
            kind: fx.next[0] === 'Meeting' ? 'meeting' : 'follow_up',
            due: fx.next[1],
            suggested: false,
            task_key: `T-${String(400 + n)}`,
          }
        : null,
      custom: fx.pilotStart ? { pilot_start: fx.pilotStart } : {},
      version: 1,
      created_at: day(fx.since),
      updated_at: day(fx.since),
    };
    mockCrm.deals.push(deal);
    // The timeline: creation, the stage change and what the company's meetings and tasks add.
    const item = (
      kind: string,
      at: string,
      group: TimelineRec['group'],
      subject: string | null,
      payload: unknown,
      extra: Partial<TimelineRec> = {},
    ): void => {
      mockCrm.timeline.push({
        id: `0192f3c0-0000-7000-8600-${String(mockCrm.timeline.length + 1).padStart(12, '0')}`,
        company: key,
        deal: dealKey,
        kind,
        occurred_at: at,
        payload,
        source_module: group === 'crm' ? 'crm' : group === 'meeting' ? 'meetings' : `${group}s`,
        subject_ref: subject,
        group,
        ...extra,
      });
    };
    // The payloads are the backend's (`service/timeline.rs`, `service/meetings.rs`).
    item('crm.created', day(fx.since), 'crm', key, { entity: 'company', company: key });
    item('crm.stage_changed', day(fx.since), 'crm', dealKey, {
      deal: dealKey,
      from_stage: 'inbound',
      to_stage: fx.stage,
    });
    if (fx.meetings > 0) {
      item('meeting.held', day('2026-10-15'), 'meeting', `M-${String(30 + n)}`, {
        title: `${fx.name}: call`,
      });
    }
    if (fx.tasks > 0) {
      item('task.created', day(fx.since), 'task', `T-${String(400 + n)}`, {
        title: `Follow up with ${fx.name}`,
      });
    }
    // The next action is a Task (ADR-0086): the Tasks mock holds the one the deal points at.
    if (fx.next || fx.tasks > 0)
      registerMockTask(
        400 + n,
        `${fx.next?.[0] === 'Meeting' ? 'Meeting' : 'Follow up'} with ${fx.name}`,
        { due: fx.next?.[1] ?? null },
      );
  });
  // A private meeting the viewer may not read: only counted.
  const first = mockCrm.companies[0];
  if (first) {
    mockCrm.timeline.push({
      id: '0192f3c0-0000-7000-8600-0000000000ff',
      company: first.key,
      deal: 'D-1',
      kind: 'meeting.held',
      occurred_at: day('2026-10-18'),
      payload: {},
      source_module: 'meetings',
      subject_ref: null,
      group: 'meeting',
      private: true,
    });
  }
  FIXTURE_SIGNALS.forEach((fx, index) => {
    mockCrm.signals.push({
      id: signalId(index + 1),
      company: `C-${String(fx.company)}`,
      source: fx.source,
      rule: fx.rule,
      severity: fx.severity,
      text: fx.text,
      occurred_at: fx.at,
      // An acknowledged mockup signal was read by the signed-in user of the mocks.
      acknowledged_at: fx.isNew ? null : fx.at,
      acknowledged_by: fx.isNew ? null : attribution(MAYA),
      evidence: fx.evidence ?? null,
    });
  });
  for (const fx of FIXTURE_ACCOUNTS)
    mockCrm.accounts.push({
      company: `C-${String(fx.company)}`,
      wau: fx.wau,
      link: {
        account_ref: fx.ref,
        link_source: 'auto',
        linked_at: day('2026-10-20'),
        name: fx.name,
        status: 'linked',
      },
    });
  mockCrm.suggestions = [
    {
      domain: 'cobaltworks.example',
      derived_name: 'Cobalt Works',
      state: 'open',
      created_at: day('2026-10-19'),
      first_caller_ref: 'M-44',
    },
    {
      domain: 'lumen-labs.example',
      derived_name: 'Lumen Labs',
      state: 'open',
      created_at: day('2026-10-20'),
      first_caller_ref: null,
    },
  ];
  mockCrm.nextCompany = FIXTURE_COMPANIES.length + 1;
  mockCrm.nextDeal = FIXTURE_COMPANIES.length + 1;
  mockCrm.nextPerson = person + 1;
}

/**
 * Saves a pricing rule (a replacement object): closed deals keep the value they have, switching
 * to Manual freezes every open deal's value as a typed amount (with its kind), and switching back
 * keeps a typed amount as an override. Open deals without one follow the rule.
 */
function applyRule(rule: PricingRule): void {
  const before = mockPricing.rule;
  for (const deal of mockCrm.deals) {
    if (deal.status === 'merged') continue;
    const v = valueDeal(before, pricedInput(deal));
    if (kindOf(deal.stage) !== 'open') {
      deal.frozen ??= { mrr: v.mrr, one: v.one };
    } else if (rule.mode === 'manual' && before.mode !== 'manual') {
      const amount = v.one ?? v.mrr;
      deal.value_manual = amount;
      if (amount !== null) deal.manual_kind = v.one !== null ? 'one_time' : 'recurring';
    }
  }
  mockPricing.rule = rule;
  mockPricing.saved = true;
}

/**
 * A pipeline set up for the screens' visual cases and demos: Stripe mode with the three products
 * offered (plans and services count one unit), one-time prices on, and some deals on a price (a
 * volume price, an annual price, a plan, a one-time price, a graduated price with an override).
 * The default fixtures stay the pipeline with no prices; call this after `resetMockCrm()`.
 */
export function seedMockPricingDemo(): void {
  applyRule({
    ...initialRule(),
    include_one_time: true,
    offer: [
      { product_id: 'prod_seats', quantity_one: false },
      { product_id: 'prod_plans', quantity_one: true },
      { product_id: 'prod_services', quantity_one: true },
    ],
  });
  const picks: [string, string][] = [
    ['Kestrel Robotics', 'price_seat_month'],
    ['Brightline Health', 'price_seat_volume'],
    ['Mosaic Retail', 'price_onboarding'],
    ['Halcyon Pay', 'price_seat_year'],
    ['Larkspur Bank', 'price_seat_graduated'],
    ['Quillstack', 'price_plan_business'],
  ];
  for (const [name, id] of picks) {
    const company = mockCrm.companies.find((c) => c.name === name);
    const deal = company ? openDeal(company.key) : undefined;
    const price = catalogPriceById(id);
    if (!deal || !price) continue;
    deal.price = snapshotOf(price, mockPricing.rule);
    if (name === 'Larkspur Bank') deal.value_manual = 2_000_000;
  }
}

/** Restores the fixtures and clears the toggles. */
export function resetMockCrm(): void {
  buildAll();
}
buildAll();

/**
 * Home's HL4 day (`wrapt.mock.homeDay`, plan E9): Quillstack, Maya's open deal, has its follow-up
 * due today (2026-10-20), so her Home offers to prepare the next step. Off by default, so the other
 * captures and tests keep the same fixtures; `resetMockCrm` restores it. Idempotent.
 */
export function seedMockHomeDayCrm(): void {
  const company = mockCrm.companies.find((c) => c.name === 'Quillstack');
  const deal = company ? openDeal(company.key) : undefined;
  if (deal?.next_action) deal.next_action = { ...deal.next_action, due: '2026-10-20' };
}

// Completing a deal's next-action task in Tasks clears the action, as the backend mirror does.
mockTaskDoneListeners.push((taskKey) => {
  for (const deal of mockCrm.deals) {
    if (deal.next_action?.task_key !== taskKey) continue;
    deal.next_action = null;
    touch(deal);
    commitChange(['collection:deals', `entity:${deal.key}`], {
      ref: deal.key,
      op: 'updated',
      version: deal.version,
      event_type: 'crm.deal.next_action_changed',
    });
  }
});

// ------------------------------------------------------------------------------------------------
// Views of the records
// ------------------------------------------------------------------------------------------------

const hasPii = (auth: Authed): boolean => auth.user.dataClasses.includes('crm.pii');
const maskEmail = (email: string): string => {
  const [local = '', domain = ''] = email.split('@');
  return `${local.slice(0, 1)}•••@${domain}`;
};
const maskPhone = (phone: string | null): string | null =>
  phone === null ? null : `${'•'.repeat(Math.max(0, phone.length - 2))}${phone.slice(-2)}`;

const stageOf = (key: string) => STAGES.find((s) => s.key === key);
const companyByKey = (key: string): CompanyRec | undefined =>
  mockCrm.companies.find((c) => c.key === key.toUpperCase());
const dealByKey = (key: string): DealRec | undefined =>
  mockCrm.deals.find((d) => d.key === key.toUpperCase());
const personByKey = (key: string): PersonRec | undefined =>
  mockCrm.persons.find((p) => p.key === key.toUpperCase());
const openDeal = (company: string): DealRec | undefined =>
  mockCrm.deals.find((d) => d.company === company && d.status === 'open');
const dealsOf = (company: string): DealRec[] =>
  mockCrm.deals
    .filter((d) => d.company === company && d.status !== 'merged')
    .sort((a, b) => {
      if ((a.status === 'open') !== (b.status === 'open')) return a.status === 'open' ? -1 : 1;
      return (b.closed_at ?? '').localeCompare(a.closed_at ?? '');
    });

/** What the evaluator reads of a deal: its price snapshot, typed quantity, counted field and typed amount. */
function pricedInput(deal: DealRec): PricedInput {
  return {
    price: deal.price,
    quantity: deal.quantity,
    counted: (counted) => {
      const source = counted?.entity === 'deal' ? deal.custom : companyByKey(deal.company)?.custom;
      const field = counted ? source?.[counted.key] : undefined;
      return typeof field === 'number' ? field : null;
    },
    stored: deal.stored_cents,
    typed: deal.value_manual === null ? null : { cents: deal.value_manual, kind: deal.manual_kind },
  };
}

/** The deal's value under the pipeline's rule; a closed deal keeps the value it was frozen with. */
function dealValue(deal: DealRec): Valued {
  const live = valueDeal(mockPricing.rule, pricedInput(deal));
  if (deal.frozen === null || kindOf(deal.stage) === 'open') return live;
  return {
    ...live,
    mrr: deal.frozen.mrr,
    one: deal.frozen.one,
    computedMrr: null,
    computedOne: null,
  };
}

/** The deal's monthly value in minor units (a one-time amount is never in it); null when it has none. */
const valueOf = (deal: DealRec): number | null => dealValue(deal).mrr;

/** The pricing fields of a deal, card, summary and column row: the value, its marks and the weighted value. */
function pricingFields(deal: DealRec) {
  const v = dealValue(deal);
  const lost = kindOf(deal.stage) === 'lost';
  return {
    value_cents: lost ? null : v.mrr,
    value_one_time_cents: lost ? null : v.one,
    weighted_value_cents: weightedOf(mockPricing.rule, deal.stage, kindOf(deal.stage), v.mrr),
  };
}

/** The extra fields of a full deal or card: the price, the quantity and what Stripe would bill. */
function pricingDetail(deal: DealRec) {
  const v = dealValue(deal);
  const closed = kindOf(deal.stage) !== 'open';
  return {
    ...pricingFields(deal),
    price: deal.price === null ? null : liveSnapshot(deal.price),
    quantity: deal.quantity,
    effective_quantity: v.quantity,
    billed_cents: closed ? null : v.billed,
    computed_value_cents: closed ? null : v.computedMrr,
    computed_one_time_cents: closed ? null : v.computedOne,
    // As the server: the flag means a price was overridden; a typed value on an unpriced deal is
    // `value_is_manual` alone.
    value_overridden: v.overridden && !closed && deal.price !== null,
  };
}

/** A deal as the preview and the link read it. */
const pricingDeal = (deal: DealRec): PricingDeal => ({
  key: deal.key,
  stage: deal.stage,
  kind: kindOf(deal.stage),
  input: pricedInput(deal),
});

function provenance(rec: CompanyRec, key: string): NonNullable<FieldValue['source']> {
  const at = rec.created_at;
  if (rec.enriched && key.startsWith('custom.')) {
    return {
      kind: 'loop',
      applied_at: at,
      applied_by: {
        type: 'agent',
        user_id: MAYA,
        agent: { name: 'Enrichment', thread: 'L-1' } as never,
      },
      source_ref: 'L-1',
      confidence: 0.82,
      proposal_ref: 'PC-3',
    };
  }
  return { kind: 'user', applied_at: at, applied_by: actorOf(rec.owner_id ?? MAYA) };
}

function companyDto(rec: CompanyRec, auth: Authed): Company {
  const pii = hasPii(auth);
  const contacts = rec.contacts.map((c): Contact => {
    const p = personByKey(c.person) as PersonRec;
    return {
      person: { key: p.key, name: p.full_name },
      person_id: p.id,
      title: c.title,
      is_primary_contact: c.primary,
      is_current: c.current,
      emails: p.emails.map((e) => ({
        email: pii ? e.email : maskEmail(e.email),
        primary: e.primary,
      })),
      phone: pii ? p.phone : maskPhone(p.phone),
      linkedin_url: pii ? p.linkedin_url : null,
      last_meeting_at: p.last_meeting_at,
      pii_masked: !pii,
    };
  });
  const open = openDeal(rec.key);
  const fields: Record<string, FieldValue> = {};
  for (const [k, v] of Object.entries(rec.custom)) {
    const full = `custom.${k}`;
    fields[full] = { value: v, source: provenance(rec, full) };
  }
  fields['owner_id'] = { value: rec.owner_id, source: provenance(rec, 'owner_id') };
  fields['source'] = { value: rec.source, source: provenance(rec, 'source') };
  return {
    id: rec.id,
    key: rec.key,
    ref: rec.key,
    number: rec.number,
    name: rec.name,
    website: rec.website,
    owner_id: rec.owner_id,
    source: rec.source,
    relationship: rec.relationship,
    status: rec.status,
    origin: 'manual',
    custom: rec.custom,
    contacts,
    domains: rec.domains,
    deal: open ? dealDto(open) : null,
    deals: dealsOf(rec.key).map(dealSummary),
    fields,
    pii_masked: contacts.some((c) => c.pii_masked),
    accounts: accountsOf(rec.key),
    summary: companySummary(rec),
    created_at: rec.created_at,
    created_by: attribution(rec.owner_id ?? MAYA),
    updated_at: rec.updated_at,
    updated_by: attribution(rec.owner_id ?? MAYA),
    url: `/crm/companies/${rec.key}`,
    version: rec.version,
  };
}

// ---- signals, revenue and accounts (CC5b) -------------------------------------------------

/** Whether the signed-in user holds the revenue data class (`dc:revenue`). */
function holdsRevenue(): boolean {
  const auth = authenticate();
  return !(auth instanceof Response) && auth.user.dataClasses.includes('revenue');
}

/** The signals the viewer may read: revenue signals are for holders of the revenue class only. */
const readableSignals = (): SignalRec[] =>
  mockCrm.signals.filter((s) => s.source !== 'revenue' || holdsRevenue());
const signalOf = (id: string): SignalRec | undefined => mockCrm.signals.find((s) => s.id === id);

function signalDto(s: SignalRec): Signal {
  const company = companyByKey(s.company) as CompanyRec;
  return {
    id: s.id,
    company: { key: company.key, name: company.name, stage: openDeal(company.key)?.stage ?? null },
    rule: s.rule,
    source: s.source,
    severity: s.severity,
    text: s.text,
    occurred_at: s.occurred_at,
    acknowledged_at: s.acknowledged_at,
    acknowledged_by: s.acknowledged_by ?? null,
    evidence: s.evidence ?? null,
  };
}

const paying = (company: string) =>
  FIXTURE_REVENUE.find((r) => `C-${String(r.company)}` === company);

/** MRR on a card or row: holders only, and only when the company pays. */
function revenueLine(company: string): RevenueLine | null {
  const fx = paying(company);
  return fx && holdsRevenue()
    ? { currency: 'USD', mrr_cents: fx.mrr * 100, seats: fx.seats }
    : null;
}

/** The `owner` filter of the signals reads: a user id, `@me` for the caller, or none. */
const ownerParam = (value: string | null, auth: Authed): string | null =>
  value === '@me' ? auth.user.user.id : value;
const ownerMatches = (s: SignalRec, owner: string | null): boolean =>
  owner === null || mockCrm.companies.find((c) => c.key === s.company)?.owner_id === owner;

/** The newest unacknowledged signal on a card. */
function signalLine(company: string): SignalLine | null {
  const hot = readableSignals()
    .filter((s) => s.company === company && s.acknowledged_at === null)
    .sort((a, b) => b.occurred_at.localeCompare(a.occurred_at))[0];
  return hot ? { id: hot.id, source: hot.source, text: hot.text } : null;
}

function signalCounts(company: string): { new: number; total: number } {
  const mine = readableSignals().filter((s) => s.company === company);
  return { new: mine.filter((s) => s.acknowledged_at === null).length, total: mine.length };
}

function revenuePanel(company: string): CompanyRevenue {
  const fx = paying(company);
  if (!fx) return { state: 'none' };
  if (!holdsRevenue()) return { state: 'hidden' };
  const mrr = fx.mrr * 100;
  return {
    state: 'shown',
    customers: [
      {
        billing_interval: fx.interval,
        currency: 'USD',
        customer_ref: fx.customer,
        mrr_cents: mrr,
        paying_since: fx.since,
        plan: fx.plan,
        seats: fx.seats,
        source_label: 'Stripe',
        status: 'paying',
      },
    ],
    totals: [
      {
        arr_cents: mrr * 12,
        currency: 'USD',
        intervals: [fx.interval],
        mrr_cents: mrr,
        paying_since: fx.since,
        plans: [fx.plan],
        seats: fx.seats,
        status: 'paying',
      },
    ],
    movements: FIXTURE_MOVEMENTS.filter((m) => `C-${String(m.company)}` === company).map(
      (m, n) => ({
        id: `0192f3c0-0000-7000-8900-${String(n + 1).padStart(12, '0')}`,
        company,
        kind: 'revenue.movement',
        occurred_at: m.at,
        payload: {},
        source_module: 'revenue',
        text: m.text,
      }),
    ),
  };
}

const accountsOf = (company: string): AccountLink[] =>
  mockCrm.accounts.filter((a) => a.company === company).map((a) => a.link);

function companySummary(rec: CompanyRec): NonNullable<Company['summary']> {
  const fx = paying(rec.key);
  const week = FIXTURE_WEB_WEEK[rec.number];
  const accounts = mockCrm.accounts.filter(
    (a) => a.company === rec.key && a.link.status === 'linked',
  );
  const money = fx !== undefined && holdsRevenue();
  const index = rec.number - 1;
  return {
    last_activity_at: rec.last_activity_at,
    last_meeting_at: rec.last_meeting_at,
    next_meeting_at: rec.next_meeting_at,
    ...(week ? { web_people_7d: week.people, web_views_7d: week.views } : {}),
    ...(accounts.length > 0
      ? {
          product_active_users_7d: accounts.reduce((sum, a) => sum + a.wau, 0),
          product_health: 'healthy' as const,
        }
      : {}),
    // The existing customers of the mockup that pay: the label of the source they pay.
    ...(fx && FIXTURE_COMPANIES[index]?.existing === true
      ? { customer_of: ['Subscriptions'] }
      : {}),
    ...(money
      ? {
          billing_status: 'paying' as const,
          mrr_cents: fx.mrr * 100,
          mrr_currency: 'USD',
          paying_since: fx.since,
          plan: fx.plan,
          seats: fx.seats,
        }
      : {}),
  };
}

function dealSummary(d: DealRec): DealSummary {
  const stage = stageOf(d.stage);
  return {
    id: d.id,
    key: d.key,
    stage: d.stage,
    stage_kind: stage?.kind ?? 'open',
    stage_name: stageName.get(d.stage) ?? d.stage,
    status: d.status,
    owner_id: d.owner_id,
    lost_reason: d.lost_reason,
    closed_at: d.closed_at,
    stage_entered_at: d.stage_entered_at,
    ...pricingFields(d),
  };
}

function dealDto(d: DealRec): Deal {
  const company = companyByKey(d.company) as CompanyRec;
  const stage = stageOf(d.stage);
  return {
    id: d.id,
    key: d.key,
    ref: d.key,
    number: d.number,
    company: { key: company.key, name: company.name },
    company_status: company.status,
    pipeline: PIPELINE_SLUG,
    stage: d.stage,
    stage_kind: stage?.kind ?? 'open',
    stage_name: stageName.get(d.stage) ?? d.stage,
    stage_entered_at: d.stage_entered_at,
    status: d.status,
    rank: d.rank,
    owner_id: d.owner_id,
    source: d.source,
    lost_reason: d.lost_reason,
    closed_at: d.closed_at,
    next_action: d.next_action,
    ...pricingDetail(d),
    value_is_manual: d.value_manual !== null,
    custom: d.custom,
    fields: {
      stage: { value: d.stage, source: provenance(company, 'stage') },
      owner_id: { value: d.owner_id, source: provenance(company, 'owner_id') },
    },
    created_at: d.created_at,
    created_by: attribution(d.owner_id ?? MAYA),
    updated_at: d.updated_at,
    updated_by: attribution(d.owner_id ?? MAYA),
    url: `/crm/deals/${d.key}`,
    version: d.version,
  };
}

/** The card the server sends: `existing_customer` and `customer_badge` until the client has them. */
type MockDealCard = DealCard & { existing_customer: boolean; customer_badge: string | null };

function dealCard(d: DealRec): MockDealCard {
  const company = companyByKey(d.company) as CompanyRec;
  const seats = company.custom['seats'];
  const existing = company.custom['existing_customer'] === true;
  return {
    id: d.id,
    deal: d.key,
    company: company.key,
    company_name: company.name,
    owner_id: d.owner_id,
    stage: d.stage,
    status: d.status,
    rank: d.rank,
    stage_entered_at: d.stage_entered_at,
    closed_at: d.closed_at,
    ...pricingDetail(d),
    seats: typeof seats === 'number' ? seats : null,
    use_cases: (company.custom['use_cases'] as string[] | undefined) ?? [],
    // Like the backend: the badge only for an existing customer.
    existing_customer: existing,
    customer_badge: existing ? 'Customer' : null,
    lost_reason: d.lost_reason,
    next_action: d.next_action,
    meeting_count: company.meetings,
    task_count: company.tasks,
    version: d.version,
    signal: signalLine(company.key),
    revenue: revenueLine(company.key),
  };
}

function companyRow(rec: CompanyRec): CompanyRow {
  const open = openDeal(rec.key);
  // Like the backend: `deal`/`stage` are the open deal's; a company without one carries its
  // latest closed deal (won or lost) apart.
  const closed = open
    ? undefined
    : dealsOf(rec.key).find((d) => d.status === 'won' || d.status === 'lost');
  const seats = rec.custom['seats'];
  return {
    id: rec.id,
    key: rec.key,
    name: rec.name,
    primary_domain: rec.domains.find((d) => d.is_primary)?.domain ?? null,
    owner_id: rec.owner_id,
    relationship: rec.relationship,
    status: rec.status,
    stage: open?.stage ?? null,
    deal: open?.key ?? null,
    value_cents: open ? valueOf(open) : null,
    next_action: open?.next_action ?? null,
    closed_deal: closed?.key ?? null,
    closed_stage: closed?.stage ?? null,
    use_cases: (rec.custom['use_cases'] as string[] | undefined) ?? [],
    seats: typeof seats === 'number' ? seats : null,
    last_activity_at: rec.last_activity_at,
    last_meeting_at: rec.last_meeting_at,
    next_meeting_at: rec.next_meeting_at,
    created_at: rec.created_at,
    updated_at: rec.updated_at,
    signals: signalCounts(rec.key),
    revenue: revenueLine(rec.key),
  };
}

function personDto(rec: PersonRec, auth: Authed): Person {
  const pii = hasPii(auth);
  const companies = mockCrm.companies.flatMap((c) =>
    c.contacts
      .filter((x) => x.person === rec.key)
      .map((x) => ({
        company: { key: c.key, name: c.name },
        title: x.title,
        is_primary_contact: x.primary,
        is_current: x.current,
      })),
  );
  return {
    id: rec.id,
    key: rec.key,
    ref: rec.key,
    number: rec.number,
    full_name: rec.full_name,
    emails: rec.emails.map((e) => ({
      email: pii ? e.email : maskEmail(e.email),
      primary: e.primary,
    })),
    phone: pii ? rec.phone : maskPhone(rec.phone),
    linkedin_url: pii ? rec.linkedin_url : null,
    companies,
    custom: rec.custom,
    fields: {},
    origin: 'manual',
    pii_masked: !pii,
    status: 'active',
    last_meeting_at: rec.last_meeting_at,
    created_at: rec.created_at,
    created_by: attribution(MAYA),
    updated_at: rec.updated_at,
    updated_by: attribution(MAYA),
    url: `/crm/people/${rec.key}`,
    version: rec.version,
  };
}

function personRow(rec: PersonRec, pii = false): PersonRow {
  const home = mockCrm.companies.find((c) => c.contacts.some((x) => x.person === rec.key));
  const contact = home?.contacts.find((x) => x.person === rec.key);
  const primary = rec.emails.find((e) => e.primary) ?? rec.emails[0];
  return {
    id: rec.id,
    key: rec.key,
    full_name: rec.full_name,
    title: contact?.title ?? null,
    company: home ? { key: home.key, name: home.name } : null,
    last_meeting_at: rec.last_meeting_at,
    pii_masked: !pii,
    email: primary ? (pii ? primary.email : maskEmail(primary.email)) : null,
    status: 'active',
    created_at: rec.created_at,
  };
}

const pipelineDto = (): Pipeline => ({
  id: PIPELINE_ID,
  slug: PIPELINE_SLUG,
  name: 'Sales',
  value_mode: mockPricing.rule.mode,
  unit_field_key: 'seats',
  pricing: structuredClone(mockPricing.rule),
  lost_reasons: [...mockCrm.lostReasons],
  lead_user_id: mockCrm.leadUserId,
  stages: STAGES.map((s, position) => ({
    id: fixtureId('s', position + 1),
    key: s.key,
    kind: s.kind,
    name: stageName.get(s.key) ?? s.name,
    position,
  })),
  version: mockCrm.pipelineVersion,
});

// ------------------------------------------------------------------------------------------------
// The text DSL and paging
// ------------------------------------------------------------------------------------------------

interface Query {
  owner?: string;
  stage?: string[];
  source?: string;
  relationship?: string;
  hasNextAction?: boolean;
  /** `status:open` (deals). */
  status?: string;
  /** `next_action_kind:follow_up` (deals). */
  nextActionKind?: string;
  /** `next_action_due<=2026-10-20` (deals): the operator and the date. */
  nextActionDue?: { op: ':' | '<=' | '>=' | '<' | '>'; date: string };
  text: string[];
}

function parseQuery(q: string | null, auth: Authed): Query | Response {
  const out: Query = { text: [] };
  for (const token of (q ?? '').split(/\s+/).filter(Boolean)) {
    // `field:value`, or `field<=value` and the other comparisons (the date fields).
    const header = /^([^:<>=]+)(:|<=|>=|<|>)(.*)$/.exec(token);
    if (!header) {
      out.text.push(token.toLowerCase());
      continue;
    }
    const field = header[1] ?? '';
    const op = (header[2] ?? ':') as ':' | '<=' | '>=' | '<' | '>';
    const value = header[3] ?? '';
    if (op !== ':' && field !== 'next_action_due')
      return problem(422, 'invalid_query', `Operator ${op} does not apply to ${field}`, {
        errors: [{ pointer: '/q', code: 'invalid_operator', message: `${op} on ${field}` }],
      });
    switch (field) {
      case 'status':
        out.status = value;
        break;
      case 'next_action_kind':
        out.nextActionKind = value;
        break;
      case 'next_action_due':
        if (!/^\d{4}-\d{2}-\d{2}$/.test(value))
          return problem(422, 'invalid_query', 'Dates are YYYY-MM-DD', {
            errors: [{ pointer: '/q', code: 'invalid_value', message: 'Dates are YYYY-MM-DD' }],
          });
        out.nextActionDue = { op, date: value };
        break;
      case 'owner': {
        if (value === '@me') out.owner = auth.user.user.id;
        else if (value === 'none') out.owner = 'none';
        else if (value.startsWith('@')) {
          // The backend takes `@me` or a user id; handles are not supported yet (validate.rs).
          const message = `user handles (${value}) are not supported yet; use \`@me\` or a user id`;
          return problem(400, 'invalid_query', message, {
            errors: [{ pointer: '/q', code: 'invalid_value', message }],
          });
        } else out.owner = value;
        break;
      }
      case 'stage':
        out.stage = value.split(',');
        break;
      case 'source':
        out.source = value.toLowerCase();
        break;
      case 'relationship':
        out.relationship = value;
        break;
      case 'has_next_action':
        out.hasNextAction = value === 'true';
        break;
      default:
        return problem(422, 'invalid_query', `Unknown filter ${field}`, {
          errors: [{ pointer: '/q', code: 'unknown_field', message: `Unknown field ${field}` }],
        });
    }
  }
  return out;
}

const matchesOwner = (q: Query, owner: string | null): boolean =>
  q.owner === undefined ? true : q.owner === 'none' ? owner === null : owner === q.owner;

function dealMatches(d: DealRec, q: Query): boolean {
  const company = companyByKey(d.company);
  if (!company || company.status !== 'active') return false;
  if (!matchesOwner(q, d.owner_id)) return false;
  if (q.stage && !q.stage.includes(d.stage)) return false;
  if (q.source !== undefined && !(d.source ?? '').toLowerCase().includes(q.source)) return false;
  if (q.hasNextAction !== undefined && (d.next_action !== null) !== q.hasNextAction) return false;
  if (q.status !== undefined && d.status !== q.status) return false;
  if (q.nextActionKind !== undefined && d.next_action?.kind !== q.nextActionKind) return false;
  if (q.nextActionDue !== undefined) {
    const due = d.next_action?.due;
    if (due == null) return false;
    const { op, date } = q.nextActionDue;
    const holds =
      op === ':'
        ? due === date
        : op === '<='
          ? due <= date
          : op === '>='
            ? due >= date
            : op === '<'
              ? due < date
              : due > date;
    if (!holds) return false;
  }
  return q.text.every((t) => company.name.toLowerCase().includes(t));
}

/** The company of a person's current primary contact (else their first current one): the `owner` filter's company. */
function primaryCompanyOf(person: string): CompanyRec | undefined {
  const homes = mockCrm.companies.filter(
    (c) => c.status !== 'merged' && c.contacts.some((x) => x.person === person && x.current),
  );
  return (
    homes.find((c) => c.contacts.some((x) => x.person === person && x.primary && x.current)) ??
    homes[0]
  );
}

const DAY_MS = 86_400_000;

/**
 * The backend's `relevant` view (`COMPANY_RELEVANT`): active, and an owner, an open deal, a
 * meeting in the last 90 days or one in the next 90 days. The rest is background.
 */
function isRelevant(c: CompanyRec): boolean {
  if (c.status !== 'active') return false;
  if (c.owner_id !== null || openDeal(c.key) !== undefined) return true;
  const now = Date.now();
  const last = c.last_meeting_at === null ? Number.NaN : Date.parse(c.last_meeting_at);
  const next = c.next_meeting_at === null ? Number.NaN : Date.parse(c.next_meeting_at);
  return now - last <= 90 * DAY_MS || (next >= now - DAY_MS && next < now + 91 * DAY_MS);
}

/**
 * The views as the backend reads them: `relevant` is the filter above, `all` the active
 * companies, `hidden` the hidden ones. No view is no filter at all (merged ones stay out).
 */
function inView(c: CompanyRec, view: string | null): boolean {
  switch (view) {
    case 'relevant':
      return c.status !== 'merged' && isRelevant(c);
    case 'all':
      return c.status === 'active';
    case 'hidden':
      return c.status === 'hidden';
    case 'customers':
      // An active company that is a customer by hand, or pays (the backend's `customer` field).
      return (
        c.status === 'active' && (c.relationship === 'customer' || paying(c.key) !== undefined)
      );
    default:
      return c.status !== 'merged';
  }
}

function companyMatches(c: CompanyRec, q: Query, view: string | null): boolean {
  if (!inView(c, view)) return false;
  if (!matchesOwner(q, c.owner_id)) return false;
  const open = openDeal(c.key);
  const stage = open?.stage ?? dealsOf(c.key)[0]?.stage;
  if (q.stage && (stage === undefined || !q.stage.includes(stage))) return false;
  if (q.source !== undefined && !(c.source ?? '').toLowerCase().includes(q.source)) return false;
  if (q.relationship !== undefined && c.relationship !== q.relationship) return false;
  return q.text.every((t) => c.name.toLowerCase().includes(t));
}

function sorted<T>(
  rows: T[],
  sort: string | null,
  keys: Record<string, (row: T) => string | number>,
): T[] {
  const fields = (sort ?? '').split(',').filter(Boolean);
  const out = [...rows];
  for (const field of fields.reverse()) {
    const desc = field.startsWith('-');
    const get = keys[desc ? field.slice(1) : field];
    if (!get) continue;
    out.sort((a, b) => {
      const x = get(a);
      const y = get(b);
      const c =
        typeof x === 'number' && typeof y === 'number' ? x - y : String(x).localeCompare(String(y));
      return desc ? -c : c;
    });
  }
  return out;
}

function pageOf<T>(
  rows: T[],
  params: URLSearchParams,
): { items: T[]; next_cursor: string | null; total?: number; total_capped?: boolean } | Response {
  const limit = params.get('limit') === null ? 50 : Number(params.get('limit'));
  if (!Number.isInteger(limit) || limit < 1 || limit > 200)
    return problem(422, 'invalid_query', 'limit must be from 1 to 200');
  const cursor = params.get('cursor');
  let offset = 0;
  if (cursor !== null) {
    const decoded = decodeCursor(cursor) as { offset?: number } | undefined;
    if (typeof decoded?.offset !== 'number')
      return problem(422, 'invalid_cursor', 'Invalid cursor');
    offset = decoded.offset;
  }
  const items = rows.slice(offset, offset + limit);
  const more = offset + limit < rows.length;
  return {
    items,
    next_cursor: more ? encodeCursor({ offset: offset + limit }) : null,
    ...(params.get('include_total') === 'true' ? { total: rows.length, total_capped: false } : {}),
  };
}

// ------------------------------------------------------------------------------------------------
// Board
// ------------------------------------------------------------------------------------------------

const BOARD_PARAMS = ['project', 'q', 'limit_per_stage'] as const;
const COLUMN_PARAMS = ['project', 'q', 'cursor', 'limit'] as const;

function column(stageKey: string, q: Query, offset: number, limit: number): BoardColumn {
  const stage = stageOf(stageKey) as NonNullable<ReturnType<typeof stageOf>>;
  const all = mockCrm.deals
    .filter((d) => d.stage === stageKey && d.status !== 'merged' && dealMatches(d, q))
    .sort((a, b) =>
      stage.kind === 'open'
        ? a.rank < b.rank
          ? -1
          : a.rank > b.rank
            ? 1
            : 0
        : (b.closed_at ?? '').localeCompare(a.closed_at ?? ''),
    );
  const cards = all.slice(offset, offset + limit).map(dealCard);
  const more = offset + limit < all.length;
  const values = all.map(dealValue);
  const lost = stage.kind === 'lost';
  const total = lost ? 0 : values.reduce((sum, v) => sum + (v.mrr ?? 0), 0);
  return {
    key: stage.key,
    name: stageName.get(stage.key) ?? stage.name,
    kind: stage.kind,
    count: all.length,
    value_cents: total,
    total_cents: total,
    one_time_cents: lost ? 0 : values.reduce((sum, v) => sum + (v.one ?? 0), 0),
    weighted_cents: all.reduce((sum, d) => sum + (pricingFields(d).weighted_value_cents ?? 0), 0),
    without_value: values.filter((v) => v.mrr === null && v.one === null).length,
    cards,
    next_cursor: more ? encodeCursor({ stage: stageKey, offset: offset + limit }) : null,
  };
}

// ------------------------------------------------------------------------------------------------
// Handlers
// ------------------------------------------------------------------------------------------------

const json = (value: unknown, status = 200, headers: Record<string, string> = {}) =>
  HttpResponse.json(value as never, {
    status,
    headers: { 'Cache-Control': 'no-store', ...headers },
  });

async function read(request: Request): Promise<Json | Response> {
  const body = await jsonBody(request);
  mockCrm.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    body,
    ifMatch: request.headers.get('If-Match'),
  });
  return body;
}

function touch(rec: { version: number; updated_at: string }): void {
  rec.version += 1;
  rec.updated_at = new Date().toISOString();
}

function announce(
  topics: string[],
  ref: string,
  op: 'created' | 'updated' | 'deleted',
  version: number,
  request: Request,
  event: string,
): void {
  const clientKey = request.headers.get('Idempotency-Key');
  commitChange([...topics, `entity:${ref}`], {
    ref,
    op,
    version,
    event_type: event,
    ...(clientKey === null ? {} : { client_key: clientKey }),
  });
}

/** A write: the session, the CSRF header, the test toggles. Returns the auth or the answer. */
async function writeGate(request: Request): Promise<Authed | Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  if (mockCrm.delayMs > 0) await new Promise((r) => setTimeout(r, mockCrm.delayMs));
  const fail = mockCrm.failNext;
  if (fail) {
    mockCrm.failNext = undefined;
    return problem(fail.status, fail.code, fail.code, fail.extra);
  }
  return auth;
}

function precondition(
  request: Request,
  rec: { version: number },
  current: () => unknown,
): Response | undefined {
  const expected = expectedVersion(request);
  if (expected instanceof Response) return expected;
  if (expected !== undefined && expected !== rec.version)
    return versionConflict({ version: rec.version, ...(current() as object) });
  return undefined;
}

function entityResponse(
  value: Record<string, unknown> & { version: number },
  status = 200,
): Response {
  return json(value, status, etag(value.version));
}

const notFound = (what: string) => problem(404, 'not_found', `${what} not found`);

function existingConflict(existing: string, detail: string): Response {
  return HttpResponse.json(
    {
      type: 'https://wrapt.example/problems/conflict',
      title: 'Conflict',
      status: 409,
      code: 'conflict',
      detail,
      existing,
    },
    { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
  );
}

const domainOf = (value: string): string =>
  value
    .trim()
    .toLowerCase()
    .replace(/^https?:\/\//, '')
    .replace(/^www\./, '')
    .replace(/[/?#].*$/, '');

function companyByDomain(domain: string): CompanyRec | undefined {
  return mockCrm.companies.find(
    (c) => c.status !== 'merged' && c.domains.some((d) => d.domain === domain),
  );
}

function mintCompany(body: CreateCompany, auth: Authed): CompanyRec | Response {
  const name = typeof body.name === 'string' ? body.name.trim() : '';
  if (name === '' || name.length > 200)
    return problem(422, 'validation_failed', 'Invalid company', {
      errors: [{ pointer: '/name', code: 'invalid', message: 'The name is 1 to 200 characters.' }],
    });
  const domains = [
    ...new Set(
      [...(body.domains ?? []), ...(body.website ? [body.website] : [])]
        .map(domainOf)
        .filter(Boolean),
    ),
  ];
  for (const domain of domains) {
    const found = companyByDomain(domain);
    if (found) return existingConflict(found.key, `${domain} belongs to ${found.name}.`);
  }
  const n = mockCrm.nextCompany++;
  const now = new Date().toISOString();
  const rec: CompanyRec = {
    key: `C-${String(n)}`,
    number: n,
    id: fixtureId('c', n),
    name,
    website: body.website ?? null,
    owner_id: body.owner_id ?? auth.user.user.id,
    source: body.source ?? null,
    relationship: body.relationship ?? 'prospect',
    status: 'active',
    custom: { ...(body.custom ?? {}) },
    domains: domains.map((domain, i) => ({ domain, is_primary: i === 0, source: 'manual' })),
    contacts: [],
    version: 1,
    created_at: now,
    updated_at: now,
    last_activity_at: now,
    last_meeting_at: null,
    next_meeting_at: null,
    enriched: false,
    meetings: 0,
    tasks: 0,
  };
  mockCrm.companies.push(rec);
  if (body.deal !== null) {
    const stage = body.deal?.stage ?? 'inbound';
    if (kindOf(stage) === 'open')
      mintDeal(rec, stage, body.deal?.owner_id ?? rec.owner_id, rec.source);
  }
  return rec;
}

function topRank(stage: string): string {
  const first = mockCrm.deals
    .filter((d) => d.stage === stage && d.status === 'open')
    .map((d) => d.rank)
    .sort()[0];
  return generateKeyBetween(null, first ?? null);
}

function mintDeal(
  company: CompanyRec,
  stage: string,
  owner: string | null,
  source: string | null,
): DealRec {
  const n = mockCrm.nextDeal++;
  const now = new Date().toISOString();
  const deal: DealRec = {
    key: `D-${String(n)}`,
    number: n,
    id: fixtureId('d', n),
    company: company.key,
    stage,
    status: 'open',
    rank: topRank(stage),
    owner_id: owner,
    source,
    lost_reason: null,
    closed_at: null,
    stage_entered_at: now,
    value_manual: null,
    stored_cents: null,
    manual_kind: 'recurring',
    price: null,
    quantity: null,
    frozen: null,
    next_action: null,
    custom: {},
    version: 1,
    created_at: now,
    updated_at: now,
  };
  mockCrm.deals.push(deal);
  return deal;
}

/** Ranks for a drop: the anchors are deals of the target column. */
function rankFor(deal: DealRec, stage: string, body: MoveDeal): string | Response {
  const column = mockCrm.deals
    .filter((d) => d.stage === stage && d.status === 'open' && d.key !== deal.key)
    .sort((a, b) => (a.rank < b.rank ? -1 : 1));
  const find = (
    key: string | null | undefined,
    pointer: string,
  ): DealRec | undefined | Response => {
    if (key === null || key === undefined) return undefined;
    const found = column.find((d) => d.key === key);
    return (
      found ??
      problem(422, 'validation_failed', 'Bad anchor', {
        errors: [
          {
            pointer,
            code: 'invalid',
            message: 'The anchor must be another open deal in the target column.',
          },
        ],
      })
    );
  };
  const after = find(body.after, '/after');
  if (after instanceof Response) return after;
  const before = find(body.before, '/before');
  if (before instanceof Response) return before;
  if (after) {
    const next = column[column.indexOf(after) + 1];
    return generateKeyBetween(after.rank, before?.rank ?? next?.rank ?? null);
  }
  if (before) {
    const prev = column[column.indexOf(before) - 1];
    return generateKeyBetween(prev?.rank ?? null, before.rank);
  }
  return topRank(stage);
}

const stageChanged = (deal: DealRec, from: string, to: string): void => {
  const company = companyByKey(deal.company);
  if (!company) return;
  mockCrm.timeline.push({
    id: `0192f3c0-0000-7000-8600-${String(mockCrm.timeline.length + 1).padStart(12, '0')}`,
    company: company.key,
    deal: deal.key,
    kind: 'crm.stage_changed',
    occurred_at: new Date().toISOString(),
    payload: { deal: deal.key, from_stage: from, to_stage: to },
    source_module: 'crm',
    subject_ref: deal.key,
    group: 'crm',
  });
};

/** The value a deal closes with: what it was worth in the stage it leaves (open) or already had. */
function freezeOf(deal: DealRec, from: string): DealRec['frozen'] {
  const v = valueDeal(mockPricing.rule, pricedInput(deal));
  return kindOf(from) === 'open' ? { mrr: v.mrr, one: v.one } : deal.frozen;
}

/** `price_id` and `quantity` of a deal patch, checked before anything is applied (ADR-0111, s6). */
function priceChange(
  deal: DealRec,
  body: DealPatch,
): Response | { price?: DealPriceView | null; quantity?: number | null } {
  const change: { price?: DealPriceView | null; quantity?: number | null } = {};
  if ('quantity' in body) {
    const q = body.quantity ?? null;
    if (q !== null && (!Number.isInteger(q) || q < 0))
      return problem(422, 'validation_failed', 'Invalid quantity', {
        errors: [
          { pointer: '/quantity', code: 'invalid', message: 'A quantity is a whole number.' },
        ],
      });
    change.quantity = q;
  }
  if ('price_id' in body) {
    const id = body.price_id ?? null;
    if (id === null) change.price = null;
    else if (deal.price?.price_id === id) change.price = deal.price;
    else {
      const price = catalogPriceById(id);
      if (!price || !isOffered(mockPricing.rule, price))
        return problem(422, 'crm.price_not_offered', 'This price is not offered', {
          errors: [
            {
              pointer: '/price_id',
              code: 'not_offered',
              message: 'The pipeline does not offer this price.',
            },
          ],
        });
      change.price = snapshotOf(price, mockPricing.rule);
    }
  }
  return change;
}

function applyDealPatch(deal: DealRec, body: DealPatch): Response | undefined {
  const priced = priceChange(deal, body);
  if (priced instanceof Response) return priced;
  if (body.stage != null && kindOf(body.stage) !== 'open')
    return problem(422, 'validation_failed', 'Invalid stage', {
      errors: [{ pointer: '/stage', code: 'invalid', message: 'Use :close for Won and Lost.' }],
    });
  if (body.stage != null && deal.status !== 'open')
    return problem(409, 'conflict', 'Closed deal', { detail: 'Reopen the deal first.' });
  if (body.stage != null && body.stage !== deal.stage) {
    const from = deal.stage;
    deal.stage = body.stage;
    deal.rank = topRank(body.stage);
    deal.stage_entered_at = new Date().toISOString();
    stageChanged(deal, from, body.stage);
  }
  if ('owner_id' in body) deal.owner_id = body.owner_id ?? null;
  if ('source' in body) deal.source = body.source ?? null;
  if ('price' in priced) {
    if (priced.price == null && deal.price !== null && deal.value_manual === null) {
      // Removing a price keeps the current amount and its kind: nothing is computed from now on.
      const now = dealValue(deal);
      if (now.one !== null) {
        deal.value_manual = now.one;
        deal.manual_kind = 'one_time';
      } else deal.stored_cents = now.mrr;
    }
    deal.price = priced.price ?? null;
  }
  if ('quantity' in priced) deal.quantity = priced.quantity ?? null;
  // A null on a deal with no price, off a manual pipeline, is a no-op: nothing to reset to (CP3c, D2).
  const resetsNothing =
    body.value_cents == null && deal.price === null && mockPricing.rule.mode !== 'manual';
  if ('value_cents' in body && !resetsNothing) {
    // A typed amount keeps its kind: one-time on a one-time price, else what it already was.
    deal.manual_kind =
      deal.price?.price_type === 'one_time'
        ? 'one_time'
        : deal.value_manual === null
          ? 'recurring'
          : deal.manual_kind;
    deal.value_manual = body.value_cents ?? null;
  }
  if (body.custom) deal.custom = mergeCustom(deal.custom, body.custom);
  return undefined;
}

function mergeCustom(base: Json, patch: Json): Json {
  const out = { ...base };
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) Reflect.deleteProperty(out, k);
    else out[k] = v;
  }
  return out;
}

const timelineItem = (t: TimelineRec): TimelineItem => ({
  id: t.id,
  company: t.company,
  deal: t.deal ?? null,
  kind: t.kind,
  occurred_at: t.occurred_at,
  payload: t.payload,
  person: t.person ?? null,
  source_module: t.source_module,
  subject_ref: t.subject_ref ?? null,
  ...(t.text ? { text: t.text } : {}),
  ...(t.evidence ? { evidence: t.evidence } : {}),
});

/** The deal's next action as a Task (ADR-0086): a new task, or the date of the same one moved. */
function applyNextAction(
  deal: DealRec,
  next: { kind: NextAction['kind']; due: string; title?: string | null | undefined },
): void {
  const company = companyByKey(deal.company) as CompanyRec;
  const same = deal.next_action;
  if (same && !same.suggested) {
    // The same request id makes Tasks return the same task; a new one moves the date.
    deal.next_action = { ...same, kind: next.kind, due: next.due, suggested: false };
  } else {
    const task = createMockTask(
      next.title ?? `${next.kind === 'meeting' ? 'Meeting' : 'Follow up'} with ${company.name}`,
      'todo',
      'sales',
    );
    deal.next_action = { kind: next.kind, due: next.due, suggested: false, task_key: task.key };
    company.tasks += 1;
  }
}

/** Acknowledges a signal once; a repeat returns the stored acknowledgement. */
function acknowledge(rec: SignalRec, auth: Authed, request: Request): void {
  if (rec.acknowledged_at !== null) return;
  rec.acknowledged_at = new Date().toISOString();
  rec.acknowledged_by = attribution(auth.user.user.id);
  const company = companyByKey(rec.company) as CompanyRec;
  touch(company);
  announce(
    ['collection:companies'],
    company.key,
    'updated',
    company.version,
    request,
    'crm.signal.acknowledged',
  );
}

function accountsChanged(company: string, request: Request): void {
  const rec = companyByKey(company);
  if (!rec) return;
  touch(rec);
  announce(
    ['collection:companies'],
    rec.key,
    'updated',
    rec.version,
    request,
    'crm.company_account.linked',
  );
}

const KIND_GROUPS = ['crm', 'meeting', 'task', 'note', 'signal', 'web', 'product', 'revenue', 'ab'];

// ------------------------------------------------------------------------------------------------
// Merge (CC6): preview and merge of companies and people, as the backend answers them
// ------------------------------------------------------------------------------------------------

/** The record a merged one ended in, following the chain (at most a few hops). */
function survivorOf<T extends { key: string; mergedInto?: string | undefined }>(
  rec: T,
  find: (key: string) => T | undefined,
): T | undefined {
  let at: T = rec;
  for (let hop = 0; hop < 8 && at.mergedInto !== undefined; hop += 1) {
    const next = find(at.mergedInto);
    if (!next) return undefined;
    at = next;
  }
  return at;
}

const CUSTOM_LABELS: Record<string, string> = {
  org_size: 'Organization size',
  seats: 'Seats',
  use_cases: 'Use cases',
  industry: 'Industry',
  regions: 'Regions',
  languages: 'Languages',
  existing_customer: 'Existing customer',
};
const labelOfCustom = (key: string): string =>
  CUSTOM_LABELS[key] ?? key.replace(/_/g, ' ').replace(/^./, (c) => c.toUpperCase());

const same = (a: unknown, b: unknown): boolean => JSON.stringify(a) === JSON.stringify(b);
const empty = (v: unknown): boolean =>
  v === null || v === undefined || v === '' || (Array.isArray(v) && v.length === 0);

/** The field rows whose values differ; the default keeps the survivor unless it is empty. */
function diffRows(
  keys: { key: string; label: string }[],
  valueOf: (side: 'loser' | 'survivor', key: string) => unknown,
): MergeFieldDiff[] {
  const rows: MergeFieldDiff[] = [];
  for (const { key, label } of keys) {
    const loser = valueOf('loser', key) ?? null;
    const survivor = valueOf('survivor', key) ?? null;
    if (same(loser, survivor)) continue;
    rows.push({
      key,
      label,
      loser_value: loser,
      survivor_value: survivor,
      default: empty(survivor) && !empty(loser) ? 'loser' : 'survivor',
    });
  }
  return rows;
}

const COMPANY_FIELDS = [
  { key: 'name', label: 'Name' },
  { key: 'website', label: 'Website' },
  { key: 'owner_id', label: 'Owner' },
  { key: 'source', label: 'Source' },
  { key: 'relationship', label: 'Relationship' },
];

const companyValue = (rec: CompanyRec, key: string): unknown =>
  key.startsWith('custom.')
    ? rec.custom[key.slice(7)]
    : (rec as unknown as Record<string, unknown>)[key];

function companyFieldRows(loser: CompanyRec, survivor: CompanyRec): MergeFieldDiff[] {
  const custom = [...new Set([...Object.keys(loser.custom), ...Object.keys(survivor.custom)])].map(
    (k) => ({ key: `custom.${k}`, label: labelOfCustom(k) }),
  );
  return diffRows([...COMPANY_FIELDS, ...custom], (side, key) =>
    companyValue(side === 'loser' ? loser : survivor, key),
  );
}

const personTitle = (person: string): string | null =>
  mockCrm.companies.flatMap((c) => c.contacts).find((x) => x.person === person)?.title ?? null;

const PERSON_FIELDS = [
  { key: 'full_name', label: 'Name' },
  { key: 'phone', label: 'Phone' },
  { key: 'linkedin_url', label: 'LinkedIn' },
  { key: 'title', label: 'Title' },
];

function personValue(rec: PersonRec, key: string): unknown {
  if (key === 'title') return personTitle(rec.key);
  if (key.startsWith('custom.')) return rec.custom[key.slice(7)];
  return (rec as unknown as Record<string, unknown>)[key];
}

function personFieldRows(loser: PersonRec, survivor: PersonRec): MergeFieldDiff[] {
  const custom = [...new Set([...Object.keys(loser.custom), ...Object.keys(survivor.custom)])].map(
    (k) => ({ key: `custom.${k}`, label: labelOfCustom(k) }),
  );
  return diffRows([...PERSON_FIELDS, ...custom], (side, key) =>
    personValue(side === 'loser' ? loser : survivor, key),
  );
}

/** The open deals of both sides (one pipeline in the mock) when each has one. */
function dealConflicts(loser: CompanyRec, survivor: CompanyRec): MergePreview['deal_conflicts'] {
  const a = openDeal(loser.key);
  const b = openDeal(survivor.key);
  return a && b
    ? [{ pipeline: PIPELINE_SLUG, loser_deal: dealSummary(a), survivor_deal: dealSummary(b) }]
    : [];
}

type Block = { code: string; message: string };
function blockOf(
  loser: { key: string; mergedInto?: string | undefined },
  survivor: { key: string; mergedInto?: string | undefined } | undefined,
  what: string,
): Block | null {
  if (loser.mergedInto !== undefined)
    return { code: 'already_merged', message: `This ${what} was already merged.` };
  if (!survivor || survivor.mergedInto !== undefined)
    return { code: 'already_merged', message: `The ${what} to merge into was already merged.` };
  if (survivor.key === loser.key)
    return { code: 'same_record', message: `A ${what} cannot be merged into itself.` };
  return null;
}

const MERGE_REASONS: Record<string, string> = {
  already_merged: 'already_merged',
  same_record: 'same_record',
};

function mergeConflict(block: Block, survivor?: string): Response {
  return HttpResponse.json(
    {
      type: 'https://wrapt.example/problems/conflict',
      title: 'Conflict',
      status: 409,
      code: 'conflict',
      detail: block.message,
      reason: MERGE_REASONS[block.code] ?? block.code,
      ...(survivor === undefined ? {} : { survivor }),
    },
    { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
  );
}

function adminOnly(
  auth: Authed,
  needPii = false,
  what = 'Only admins can merge records',
): Response | undefined {
  if (auth.user.role !== 'admin') return problem(403, 'forbidden', what);
  if (needPii && !hasPii(auth)) return problem(403, 'forbidden', 'Merging people needs crm.pii');
  return undefined;
}

const refOf = (rec: { key: string }, name: string) => ({ key: rec.key, name });

function companyPreview(loser: CompanyRec, survivor: CompanyRec): MergePreview {
  const block = blockOf(loser, survivor, 'company');
  const conflicts = dealConflicts(loser, survivor);
  const loserDeals = dealsOf(loser.key);
  const moves: MergeMoves = {
    domains: loser.domains.length,
    contacts: loser.contacts.length,
    deals: loserDeals.length - conflicts.length,
    accounts: mockCrm.accounts.filter((a) => a.company === loser.key).length,
    timeline_items: mockCrm.timeline.filter((t) => t.company === loser.key).length,
  };
  return {
    from: refOf(loser, loser.name),
    into: refOf(survivor, survivor.name),
    fields: block ? [] : companyFieldRows(loser, survivor),
    deal_conflicts: block ? [] : conflicts,
    moves,
    blocked: block,
  };
}

function personPreview(loser: PersonRec, survivor: PersonRec): MergePreview {
  const block = blockOf(loser, survivor, 'person');
  const affiliations = mockCrm.companies.flatMap((c) =>
    c.contacts.filter((x) => x.person === loser.key),
  ).length;
  return {
    from: refOf(loser, loser.full_name),
    into: refOf(survivor, survivor.full_name),
    fields: block ? [] : personFieldRows(loser, survivor),
    deal_conflicts: [],
    moves: {
      emails: loser.emails.length,
      affiliations,
      timeline_items: 0,
    },
    blocked: block,
  };
}

const sideOf = (
  chosen: Record<string, MergeSide> | null | undefined,
  row: MergeFieldDiff,
): MergeSide => chosen?.[row.key] ?? row.default;

function mergeCompanyRows(
  loser: CompanyRec,
  survivor: CompanyRec,
  body: {
    fields?: Record<string, MergeSide> | null;
    deal_survivors?: { pipeline: string; deal: string }[] | null;
  },
): void {
  for (const row of companyFieldRows(loser, survivor)) {
    if (sideOf(body.fields, row) !== 'loser') continue;
    if (row.key.startsWith('custom.')) survivor.custom[row.key.slice(7)] = row.loser_value;
    else (survivor as unknown as Record<string, unknown>)[row.key] = row.loser_value;
  }
  // Deals: the conflicting pair keeps one (the survivor's by default); the other is merged into it.
  const conflicts = dealConflicts(loser, survivor);
  const dropped = new Set<string>();
  for (const c of conflicts) {
    const pick = body.deal_survivors?.find((d) => d.pipeline === c.pipeline)?.deal;
    const keep = pick === c.loser_deal.key ? c.loser_deal.key : c.survivor_deal.key;
    const drop = keep === c.loser_deal.key ? c.survivor_deal.key : c.loser_deal.key;
    const gone = dealByKey(drop);
    if (gone) {
      gone.status = 'merged';
      gone.mergedInto = keep;
      touch(gone);
    }
    dropped.add(drop);
  }
  for (const d of mockCrm.deals.filter((x) => x.company === loser.key && x.status !== 'merged'))
    d.company = survivor.key;
  for (const d of mockCrm.deals.filter((x) => x.company === survivor.key && x.status !== 'merged'))
    touch(d);
  for (const t of mockCrm.timeline.filter((x) => x.company === loser.key)) t.company = survivor.key;
  for (const a of mockCrm.accounts.filter((x) => x.company === loser.key)) a.company = survivor.key;
  for (const c of loser.contacts)
    if (!survivor.contacts.some((x) => x.person === c.person))
      survivor.contacts.push({ ...c, primary: false });
  for (const d of loser.domains)
    if (!survivor.domains.some((x) => x.domain === d.domain))
      survivor.domains.push({ ...d, is_primary: false });
  loser.contacts = [];
  loser.domains = [];
  loser.status = 'merged';
  loser.mergedInto = survivor.key;
  touch(loser);
  touch(survivor);
}

const mergeHandlers: HttpHandler[] = [
  http.get('/api/v1/companies/:key/merge-preview', ({ request, params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const refused = adminOnly(auth);
    if (refused) return refused;
    const into = new URL(request.url).searchParams.get('into') ?? '';
    const loser = companyByKey(String(params['key']));
    const survivor = companyByKey(into);
    if (!loser || !survivor) return notFound('Company');
    return json(companyPreview(loser, survivor));
  }),
  http.get('/api/v1/people/:key/merge-preview', ({ request, params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const refused = adminOnly(auth, true);
    if (refused) return refused;
    const into = new URL(request.url).searchParams.get('into') ?? '';
    const loser = personByKey(String(params['key']));
    const survivor = personByKey(into);
    if (!loser || !survivor) return notFound('Person');
    return json(personPreview(loser, survivor));
  }),
  http.post('/api/v1/companies/:key\\:merge', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const refused = adminOnly(auth);
    if (refused) return refused;
    const body = (await read(request)) as Response | Record<string, never>;
    if (body instanceof Response) return body;
    const input = body as unknown as {
      into: string;
      fields?: Record<string, MergeSide> | null;
      deal_survivors?: { pipeline: string; deal: string }[] | null;
    };
    const loser = companyByKey(String(params['key']));
    if (!loser) return notFound('Company');
    const survivor = companyByKey(input.into);
    const block = blockOf(loser, survivor, 'company');
    if (block || !survivor)
      return mergeConflict(
        block ?? { code: 'already_merged', message: 'Already merged.' },
        loser.mergedInto ?? survivor?.mergedInto,
      );
    mergeCompanyRows(loser, survivor, input);
    announce(
      ['collection:companies', 'collection:deals'],
      survivor.key,
      'updated',
      survivor.version,
      request,
      'crm.company.merged',
    );
    announce(
      ['collection:companies'],
      loser.key,
      'updated',
      loser.version,
      request,
      'crm.company.merged',
    );
    return entityResponse(companyDto(survivor, auth));
  }),
  http.post('/api/v1/people/:key\\:merge', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const refused = adminOnly(auth, true);
    if (refused) return refused;
    const body = await read(request);
    if (body instanceof Response) return body;
    const input = body as unknown as { into: string; fields?: Record<string, MergeSide> | null };
    const loser = personByKey(String(params['key']));
    if (!loser) return notFound('Person');
    const survivor = personByKey(input.into);
    const block = blockOf(loser, survivor, 'person');
    if (block || !survivor)
      return mergeConflict(
        block ?? { code: 'already_merged', message: 'Already merged.' },
        loser.mergedInto ?? survivor?.mergedInto,
      );
    for (const row of personFieldRows(loser, survivor)) {
      if (sideOf(input.fields, row) !== 'loser') continue;
      if (row.key === 'title') {
        const contact = mockCrm.companies
          .flatMap((c) => c.contacts)
          .find((x) => x.person === survivor.key);
        if (contact && typeof row.loser_value === 'string') contact.title = row.loser_value;
      } else if (row.key.startsWith('custom.')) survivor.custom[row.key.slice(7)] = row.loser_value;
      else (survivor as unknown as Record<string, unknown>)[row.key] = row.loser_value;
    }
    for (const company of mockCrm.companies) {
      const has = company.contacts.some((x) => x.person === survivor.key);
      company.contacts = company.contacts.flatMap((x) =>
        x.person !== loser.key ? [x] : has ? [] : [{ ...x, person: survivor.key }],
      );
    }
    for (const e of loser.emails)
      if (!survivor.emails.some((x) => x.email === e.email))
        survivor.emails.push({ ...e, primary: false });
    loser.mergedInto = survivor.key;
    touch(loser);
    touch(survivor);
    announce(
      ['collection:people'],
      survivor.key,
      'updated',
      survivor.version,
      request,
      'crm.person.merged',
    );
    announce(
      ['collection:people'],
      loser.key,
      'updated',
      loser.version,
      request,
      'crm.person.merged',
    );
    return entityResponse(personDto(survivor, auth));
  }),
];

export const crmHandlers: HttpHandler[] = [
  ...mergeHandlers,
  // ---- companies --------------------------------------------------------------------------
  http.get('/api/v1/companies', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, [
      'project',
      'q',
      'view',
      'sort',
      'limit',
      'cursor',
      'include_total',
    ]);
    if (params instanceof Response) return params;
    const view = params.get('view');
    if (view !== null && !['relevant', 'all', 'hidden', 'customers'].includes(view))
      return problem(422, 'invalid_query', 'view is relevant, all, hidden or customers');
    const q = parseQuery(params.get('q'), auth);
    if (q instanceof Response) return q;
    const rows = sorted(
      mockCrm.companies.filter((c) => companyMatches(c, q, view)),
      params.get('sort') ?? 'name',
      {
        name: (c) => c.name,
        stage: (c) => STAGES.findIndex((s) => s.key === (openDeal(c.key)?.stage ?? 'zz')),
        updated_at: (c) => c.updated_at,
        last_activity_at: (c) => c.last_activity_at ?? '',
        seats: (c) => (typeof c.custom['seats'] === 'number' ? c.custom['seats'] : 0),
        'custom.seats': (c) => (typeof c.custom['seats'] === 'number' ? c.custom['seats'] : 0),
      },
    );
    const page = pageOf(rows, params);
    return page instanceof Response ? page : json({ ...page, items: page.items.map(companyRow) });
  }),
  http.get('/api/v1/companies/views', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const views: CompanyView[] = [
      { key: 'relevant', name: 'Relevant', default: true },
      { key: 'all', name: 'All', default: false },
      { key: 'hidden', name: 'Hidden', default: false },
      { key: 'customers', name: 'Customers', default: false },
    ];
    return json(views);
  }),
  http.post('/api/v1/companies\\:query', async ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const body = (await request.json().catch(() => ({}))) as {
      text?: string | null;
      limit?: number;
      cursor?: string | null;
      include_total?: boolean;
    };
    const view = new URL(request.url).searchParams.get('view');
    const q = parseQuery(body.text ?? null, auth);
    if (q instanceof Response) return q;
    const params = new URLSearchParams();
    if (body.limit) params.set('limit', String(body.limit));
    if (body.cursor) params.set('cursor', body.cursor);
    if (body.include_total) params.set('include_total', 'true');
    const rows = mockCrm.companies.filter((c) => companyMatches(c, q, view));
    const page = pageOf(rows, params);
    return page instanceof Response ? page : json({ ...page, items: page.items.map(companyRow) });
  }),
  http.post('/api/v1/companies', async ({ request }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    // The backend keeps the answer of a key (validation and conflicts included): the same key
    // with the same body replays it, with another body it is `idempotency_key_reused`.
    const key = request.headers.get('Idempotency-Key');
    const raw = await request.clone().text();
    const kept = key === null ? undefined : mockCrm.idempotency.get(key);
    if (kept) {
      if (kept.body !== raw)
        return problem(
          422,
          'idempotency_key_reused',
          'The idempotency key was used with another request.',
        );
      return new HttpResponse(kept.text, {
        status: kept.status,
        headers: { 'Content-Type': kept.type },
      });
    }
    const keep = async (response: Response): Promise<Response> => {
      if (key !== null && response.status < 500)
        mockCrm.idempotency.set(key, {
          body: raw,
          status: response.status,
          text: await response.clone().text(),
          type: response.headers.get('Content-Type') ?? 'application/json',
        });
      return response;
    };
    const body = await read(request);
    if (body instanceof Response) return keep(body);
    const made = mintCompany(body as unknown as CreateCompany, auth);
    if (made instanceof Response) return keep(made);
    announce(
      ['collection:companies', 'collection:deals'],
      made.key,
      'created',
      1,
      request,
      'crm.company.created',
    );
    return keep(
      json(companyDto(made, auth), 201, {
        ...etag(made.version),
        Location: `/api/v1/companies/${made.key}`,
      }),
    );
  }),
  http.get('/api/v1/companies/:key', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (rec?.mergedInto) {
      const survivor = survivorOf(rec, companyByKey);
      return survivor && survivor !== rec
        ? entityResponse({ ...companyDto(survivor, auth), redirected_from: rec.key })
        : notFound('Company');
    }
    return rec && rec.status !== 'merged'
      ? entityResponse(companyDto(rec, auth))
      : notFound('Company');
  }),
  http.patch('/api/v1/companies/:key', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const body = await read(request);
    if (body instanceof Response) return body;
    const stale = precondition(request, rec, () => ({ current: companyDto(rec, auth) }));
    if (stale) return stale;
    const patch = body as CompanyPatch;
    if (typeof patch.name === 'string') {
      if (patch.name.trim() === '' || patch.name.length > 200)
        return problem(422, 'validation_failed', 'Invalid name', {
          errors: [
            { pointer: '/name', code: 'invalid', message: 'The name is 1 to 200 characters.' },
          ],
        });
      rec.name = patch.name.trim();
    }
    if ('owner_id' in patch) rec.owner_id = patch.owner_id ?? null;
    if ('source' in patch) rec.source = patch.source ?? null;
    if ('website' in patch) rec.website = patch.website ?? null;
    if (patch.relationship) rec.relationship = patch.relationship;
    if (patch.status) rec.status = patch.status;
    if (patch.custom) rec.custom = mergeCustom(rec.custom, patch.custom);
    touch(rec);
    announce(
      ['collection:companies', 'collection:deals'],
      rec.key,
      'updated',
      rec.version,
      request,
      'crm.company.updated',
    );
    return entityResponse(companyDto(rec, auth));
  }),
  http.delete('/api/v1/companies/:key', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const stale = precondition(request, rec, () => ({ current: companyDto(rec, auth) }));
    if (stale) return stale;
    rec.status = 'hidden';
    touch(rec);
    announce(
      ['collection:companies', 'collection:deals'],
      rec.key,
      'deleted',
      rec.version,
      request,
      'crm.company.deleted',
    );
    return new HttpResponse(null, { status: 204 });
  }),
  http.post('/api/v1/companies/:key\\:restore', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    rec.status = 'active';
    touch(rec);
    announce(
      ['collection:companies', 'collection:deals'],
      rec.key,
      'updated',
      rec.version,
      request,
      'crm.company.restored',
    );
    return entityResponse(companyDto(rec, auth));
  }),
  http.post('/api/v1/companies/:key/contacts', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const body = await read(request);
    if (body instanceof Response) return body;
    const add = body as unknown as AddContact;
    const person = add.person;
    let target: PersonRec | undefined;
    if (typeof person === 'string') target = personByKey(person);
    else if (typeof person === 'object' && 'full_name' in person) {
      for (const e of person.emails ?? []) {
        const held = mockCrm.persons.find((p) => p.emails.some((x) => x.email === e.email));
        if (held) return existingConflict(held.key, 'The email belongs to another person.');
      }
      const n = mockCrm.nextPerson++;
      const now = new Date().toISOString();
      target = {
        key: `P-${String(n)}`,
        number: n,
        id: fixtureId('p', n),
        full_name: person.full_name,
        emails: (person.emails ?? []).map((e) => ({ email: e.email, primary: e.primary ?? false })),
        phone: person.phone ?? null,
        linkedin_url: person.linkedin_url ?? null,
        custom: {},
        version: 1,
        last_meeting_at: null,
        created_at: now,
        updated_at: now,
      };
      mockCrm.persons.push(target);
    }
    if (!target) return problem(422, 'validation_failed', 'Unknown person');
    if (add.is_primary_contact) for (const c of rec.contacts) c.primary = false;
    rec.contacts.push({
      person: target.key,
      title: add.title ?? null,
      primary: add.is_primary_contact ?? false,
      current: true,
    });
    touch(rec);
    announce(
      ['collection:companies'],
      rec.key,
      'updated',
      rec.version,
      request,
      'crm.company.updated',
    );
    const contact = companyDto(rec, auth).contacts.find((c) => c.person.key === target.key);
    return json(contact, 201);
  }),
  http.patch('/api/v1/companies/:key/contacts/:person', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    const link = rec?.contacts.find((c) => c.person === String(params['person']).toUpperCase());
    if (!rec || !link) return notFound('Contact');
    const body = await read(request);
    if (body instanceof Response) return body;
    const patch = body as ContactPatch;
    if (patch.is_primary_contact) for (const c of rec.contacts) c.primary = false;
    if (patch.is_primary_contact !== undefined && patch.is_primary_contact !== null)
      link.primary = patch.is_primary_contact;
    if (patch.is_current != null) link.current = patch.is_current;
    if ('title' in patch) link.title = patch.title ?? null;
    touch(rec);
    announce(
      ['collection:companies'],
      rec.key,
      'updated',
      rec.version,
      request,
      'crm.company.updated',
    );
    return json(companyDto(rec, auth).contacts.find((c) => c.person.key === link.person));
  }),
  http.delete('/api/v1/companies/:key/contacts/:person', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const before = rec.contacts.length;
    rec.contacts = rec.contacts.filter((c) => c.person !== String(params['person']).toUpperCase());
    if (rec.contacts.length === before) return notFound('Contact');
    touch(rec);
    announce(
      ['collection:companies'],
      rec.key,
      'updated',
      rec.version,
      request,
      'crm.company.updated',
    );
    return new HttpResponse(null, { status: 204 });
  }),
  http.post('/api/v1/companies/:key/domains', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const body = await read(request);
    if (body instanceof Response) return body;
    const domain = domainOf(typeof body['domain'] === 'string' ? body['domain'] : '');
    if (domain === '') return problem(422, 'validation_failed', 'Invalid domain');
    const holder = companyByDomain(domain);
    if (holder && holder.key !== rec.key)
      return existingConflict(holder.key, `${domain} belongs to ${holder.name}.`);
    if (!rec.domains.some((d) => d.domain === domain)) {
      if (body['primary'] === true) for (const d of rec.domains) d.is_primary = false;
      rec.domains.push({
        domain,
        is_primary: body['primary'] === true || rec.domains.length === 0,
        source: 'manual',
      });
    }
    touch(rec);
    announce(
      ['collection:companies'],
      rec.key,
      'updated',
      rec.version,
      request,
      'crm.company.updated',
    );
    return entityResponse(companyDto(rec, auth));
  }),
  http.delete('/api/v1/companies/:key/domains/:domain', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const domain = String(params['domain']).toLowerCase();
    if (rec.domains.find((d) => d.domain === domain)?.is_primary && rec.domains.length > 1)
      return problem(409, 'conflict', 'Primary domain', {
        detail: 'Make another domain primary first.',
      });
    rec.domains = rec.domains.filter((d) => d.domain !== domain);
    touch(rec);
    announce(
      ['collection:companies'],
      rec.key,
      'updated',
      rec.version,
      request,
      'crm.company.updated',
    );
    return entityResponse(companyDto(rec, auth));
  }),
  http.get('/api/v1/companies/:key/timeline', ({ request, params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const search = listParams(request, ['project', 'kinds', 'cursor', 'limit']);
    if (search instanceof Response) return search;
    const kinds = (search.get('kinds') ?? '').split(',').filter(Boolean);
    if (kinds.some((k) => !KIND_GROUPS.includes(k)))
      return problem(
        422,
        'invalid_query',
        'kinds are crm, meeting, task, note, signal, web, product, revenue and ab',
      );
    const rows = mockCrm.timeline
      .filter((t) => t.company === rec.key && (kinds.length === 0 || kinds.includes(t.group)))
      .sort((a, b) => b.occurred_at.localeCompare(a.occurred_at));
    // Revenue items need the data class (ADR-0009); like private meetings, they are only counted.
    const readable = rows.filter(
      (t) => t.private !== true && (t.group !== 'revenue' || holdsRevenue()),
    );
    const page = pageOf(readable, search);
    if (page instanceof Response) return page;
    const out: TimelinePage = {
      items: page.items.map(timelineItem),
      next_cursor: page.next_cursor,
      hidden_count: rows.length - readable.length,
    };
    return json(out);
  }),

  // ---- signals, revenue and accounts (CC5b) ------------------------------------------------
  http.get('/api/v1/crm/signals', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, [
      'project',
      'state',
      'company',
      'source',
      'owner',
      'cursor',
      'limit',
    ]);
    if (params instanceof Response) return params;
    const state = params.get('state') ?? 'new';
    if (state !== 'new' && state !== 'all')
      return problem(422, 'invalid_query', 'state is new or all');
    const source = params.get('source');
    if (source !== null && !['web', 'product', 'revenue', 'ab'].includes(source))
      return problem(422, 'invalid_query', 'source is web, product, revenue or ab');
    const company = params.get('company');
    const owner = ownerParam(params.get('owner'), auth);
    const matching = mockCrm.signals
      .filter(
        (s) =>
          (state === 'all' || s.acknowledged_at === null) &&
          ownerMatches(s, owner) &&
          (company === null || s.company === company) &&
          (source === null || s.source === source),
      )
      .sort((a, b) => b.occurred_at.localeCompare(a.occurred_at) || b.id.localeCompare(a.id));
    const readable = matching.filter((s) => s.source !== 'revenue' || holdsRevenue());
    const page = pageOf(readable, params);
    if (page instanceof Response) return page;
    const out: SignalPage = {
      items: page.items.map(signalDto),
      next_cursor: page.next_cursor,
      hidden_count: matching.length - readable.length,
    };
    return json(out);
  }),
  http.get('/api/v1/crm/signals\\:count', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['project', 'state', 'owner']);
    if (params instanceof Response) return params;
    const state = params.get('state') ?? 'new';
    if (state !== 'new' && state !== 'all')
      return problem(422, 'invalid_query', 'state is new or all');
    const owner = ownerParam(params.get('owner'), auth);
    return json({
      count: readableSignals().filter(
        (s) => (state === 'all' || s.acknowledged_at === null) && ownerMatches(s, owner),
      ).length,
    });
  }),
  http.post('/api/v1/crm/signals/:id\\:acknowledge', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = signalOf(String(params['id']));
    if (!rec || !readableSignals().includes(rec)) return notFound('Signal');
    // No body: the write is only recorded.
    mockCrm.writes.push({
      method: request.method,
      path: new URL(request.url).pathname,
      body: undefined,
      ifMatch: null,
    });
    acknowledge(rec, auth, request);
    return json(signalDto(rec));
  }),
  http.post('/api/v1/crm/signals/:id\\:followUp', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = signalOf(String(params['id']));
    if (!rec || !readableSignals().includes(rec)) return notFound('Signal');
    const body = await read(request);
    if (body instanceof Response) return body;
    const next = body as unknown as FollowUpSignal;
    if ((next.kind as string) !== 'follow_up' && (next.kind as string) !== 'meeting')
      return problem(422, 'validation_failed', 'Invalid kind', {
        errors: [
          { pointer: '/kind', code: 'invalid', message: 'The kind is follow_up or meeting.' },
        ],
      });
    if (!/^\d{4}-\d{2}-\d{2}$/.test(next.due))
      return problem(422, 'validation_failed', 'Invalid date', {
        errors: [{ pointer: '/due', code: 'invalid', message: 'Use a date as YYYY-MM-DD.' }],
      });
    const deal = openDeal(rec.company);
    if (!deal)
      return problem(409, 'conflict', 'Conflict', {
        detail: 'The company has no open deal.',
        reason: 'no_open_deal',
      });
    applyNextAction(deal, next);
    touch(deal);
    announce(
      ['collection:deals'],
      deal.key,
      'updated',
      deal.version,
      request,
      'crm.deal.next_action_changed',
    );
    acknowledge(rec, auth, request);
    return json(signalDto(rec));
  }),
  http.get('/api/v1/companies/:key/revenue', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    return rec && rec.status !== 'merged' ? json(revenuePanel(rec.key)) : notFound('Company');
  }),
  http.get('/api/v1/companies/:key/accounts', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    return rec ? json(accountsOf(rec.key)) : notFound('Company');
  }),
  http.post('/api/v1/companies/:key/accounts', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const body = await read(request);
    if (body instanceof Response) return body;
    const raw = (body as { account_ref?: unknown }).account_ref;
    const ref = typeof raw === 'string' ? raw : '';
    if (!/^[a-z][a-z0-9_]*:.+$/.test(ref))
      return problem(422, 'validation_failed', 'Invalid account', {
        errors: [
          {
            pointer: '/account_ref',
            code: 'invalid',
            message: 'Use namespace:id, for example workspace:acme.',
          },
        ],
      });
    const elsewhere = mockCrm.accounts.filter((a) => a.link.account_ref === ref);
    const wau = elsewhere[0]?.wau ?? 0;
    const touched = new Set([rec.key, ...elsewhere.map((a) => a.company)]);
    mockCrm.accounts = mockCrm.accounts.filter((a) => a.link.account_ref !== ref);
    const link: AccountLink = {
      account_ref: ref,
      link_source: 'manual',
      linked_at: new Date().toISOString(),
      name: ref.slice(ref.indexOf(':') + 1),
      status: 'linked',
    };
    mockCrm.accounts.push({ company: rec.key, link, wau });
    for (const key of touched) accountsChanged(key, request);
    return json(link);
  }),
  http.delete('/api/v1/companies/:key/accounts/:account_ref', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = companyByKey(String(params['key']));
    if (!rec) return notFound('Company');
    const ref = decodeURIComponent(String(params['account_ref']));
    const found = mockCrm.accounts.find((a) => a.company === rec.key && a.link.account_ref === ref);
    if (!found) return notFound('Account');
    // Unlinked by hand: the row stays, so automatic linking does not bring it back.
    found.link = { ...found.link, status: 'unlinked' };
    accountsChanged(rec.key, request);
    return new HttpResponse(null, { status: 204 });
  }),

  // ---- deals ------------------------------------------------------------------------------
  http.get('/api/v1/deals', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, [
      'project',
      'q',
      'sort',
      'limit',
      'cursor',
      'include_total',
    ]);
    if (params instanceof Response) return params;
    const q = parseQuery(params.get('q'), auth);
    if (q instanceof Response) return q;
    const rows = mockCrm.deals.filter((d) => dealMatches(d, q));
    const page = pageOf(rows, params);
    return page instanceof Response ? page : json({ ...page, items: page.items.map(dealCard) });
  }),
  http.post('/api/v1/deals\\:query', async ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const body = (await request.json().catch(() => ({}))) as {
      text?: string | null;
      limit?: number;
      cursor?: string | null;
      include_total?: boolean;
    };
    const q = parseQuery(body.text ?? null, auth);
    if (q instanceof Response) return q;
    const params = new URLSearchParams();
    if (body.limit) params.set('limit', String(body.limit));
    if (body.cursor) params.set('cursor', body.cursor);
    if (body.include_total) params.set('include_total', 'true');
    const page = pageOf(
      mockCrm.deals.filter((d) => dealMatches(d, q)),
      params,
    );
    return page instanceof Response ? page : json({ ...page, items: page.items.map(dealCard) });
  }),
  http.post('/api/v1/deals', async ({ request }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const body = await read(request);
    if (body instanceof Response) return body;
    const create = body as unknown as CreateDeal;
    const company = companyByKey(create.company);
    if (!company) return notFound('Company');
    const open = openDeal(company.key);
    if (open) return existingConflict(open.key, `${company.name} already has an open deal.`);
    const deal = mintDeal(
      company,
      create.stage ?? 'inbound',
      create.owner_id ?? company.owner_id,
      create.source ?? null,
    );
    announce(['collection:deals'], deal.key, 'created', 1, request, 'crm.deal.created');
    return entityResponse(dealDto(deal), 201);
  }),
  http.get('/api/v1/deals/:key', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const deal = dealByKey(String(params['key']));
    if (deal?.mergedInto) {
      const kept = survivorOf(deal, dealByKey);
      return kept && kept !== deal
        ? entityResponse({ ...dealDto(kept), redirected_from: deal.key })
        : notFound('Deal');
    }
    return deal ? entityResponse(dealDto(deal)) : notFound('Deal');
  }),
  http.patch('/api/v1/deals/:key', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const deal = dealByKey(String(params['key']));
    if (!deal) return notFound('Deal');
    const body = await read(request);
    if (body instanceof Response) return body;
    const stale = precondition(request, deal, () => ({ current: dealDto(deal) }));
    if (stale) return stale;
    const failed = applyDealPatch(deal, body);
    if (failed) return failed;
    touch(deal);
    announce(['collection:deals'], deal.key, 'updated', deal.version, request, 'crm.deal.updated');
    return entityResponse(dealDto(deal));
  }),
  http.post('/api/v1/deals/:key\\:move', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const deal = dealByKey(String(params['key']));
    if (!deal) return notFound('Deal');
    const body = await read(request);
    if (body instanceof Response) return body;
    const stale = precondition(request, deal, () => ({ current: dealDto(deal) }));
    if (stale) return stale;
    const move = body as MoveDeal;
    if (deal.status !== 'open')
      return problem(409, 'conflict', 'Closed deal', { detail: 'Reopen the deal to move it.' });
    const stage = move.stage ?? deal.stage;
    if (!stageOf(stage) || kindOf(stage) !== 'open')
      return problem(422, 'validation_failed', 'Invalid stage', {
        errors: [
          {
            pointer: '/stage',
            code: 'invalid',
            message: 'Move between open stages; use :close for Won and Lost.',
          },
        ],
      });
    const rank = rankFor(deal, stage, move);
    if (rank instanceof Response) return rank;
    if (stage !== deal.stage) {
      const from = deal.stage;
      deal.stage = stage;
      deal.stage_entered_at = new Date().toISOString();
      stageChanged(deal, from, stage);
    }
    deal.rank = rank;
    touch(deal);
    announce(
      ['collection:deals'],
      deal.key,
      'updated',
      deal.version,
      request,
      'crm.deal.stage_changed',
    );
    return entityResponse(dealDto(deal));
  }),
  http.post('/api/v1/deals/:key\\:close', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const deal = dealByKey(String(params['key']));
    if (!deal) return notFound('Deal');
    const body = await read(request);
    if (body instanceof Response) return body;
    const stale = precondition(request, deal, () => ({ current: dealDto(deal) }));
    if (stale) return stale;
    const close = body as unknown as CloseDeal;
    if ((close.outcome as string) !== 'won' && (close.outcome as string) !== 'lost')
      return problem(422, 'validation_failed', 'Invalid outcome', {
        errors: [{ pointer: '/outcome', code: 'invalid', message: 'The outcome is won or lost.' }],
      });
    const from = deal.stage;
    deal.stage = close.outcome;
    deal.status = close.outcome;
    deal.closed_at = new Date().toISOString();
    deal.stage_entered_at = deal.closed_at;
    deal.lost_reason = close.outcome === 'lost' ? (close.reason ?? null) : null;
    if (close.next_actions === 'complete') deal.next_action = null;
    deal.frozen = freezeOf(deal, from);
    stageChanged(deal, from, close.outcome);
    touch(deal);
    announce(
      ['collection:deals', 'collection:companies'],
      deal.key,
      'updated',
      deal.version,
      request,
      'crm.deal.closed',
    );
    return entityResponse(dealDto(deal));
  }),
  http.post('/api/v1/deals/:key\\:reopen', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const deal = dealByKey(String(params['key']));
    if (!deal) return notFound('Deal');
    const body = await read(request);
    if (body instanceof Response) return body;
    const stale = precondition(request, deal, () => ({ current: dealDto(deal) }));
    if (stale) return stale;
    const reopen = body as unknown as ReopenDeal;
    if (deal.status === 'open') return problem(409, 'conflict', 'The deal is open');
    if (!stageOf(reopen.stage) || kindOf(reopen.stage) !== 'open')
      return problem(422, 'validation_failed', 'Invalid stage', {
        errors: [
          { pointer: '/stage', code: 'invalid', message: 'Return the deal to an open stage.' },
        ],
      });
    const other = openDeal(deal.company);
    if (other) return existingConflict(other.key, 'The company has another open deal.');
    const from = deal.stage;
    deal.stage = reopen.stage;
    deal.status = 'open';
    deal.closed_at = null;
    deal.lost_reason = null;
    deal.rank = topRank(reopen.stage);
    deal.stage_entered_at = new Date().toISOString();
    deal.frozen = null;
    stageChanged(deal, from, reopen.stage);
    touch(deal);
    announce(
      ['collection:deals', 'collection:companies'],
      deal.key,
      'updated',
      deal.version,
      request,
      'crm.deal.reopened',
    );
    return entityResponse(dealDto(deal));
  }),
  http.post('/api/v1/deals/:key\\:setNextAction', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const deal = dealByKey(String(params['key']));
    if (!deal) return notFound('Deal');
    const body = await read(request);
    if (body instanceof Response) return body;
    const next = body as unknown as SetNextAction;
    if (deal.status !== 'open')
      return problem(409, 'conflict', 'Closed deal', {
        detail: 'A closed deal has no next action.',
      });
    if ((next.kind as string) !== 'follow_up' && (next.kind as string) !== 'meeting')
      return problem(422, 'validation_failed', 'Invalid kind', {
        errors: [
          { pointer: '/kind', code: 'invalid', message: 'The kind is follow_up or meeting.' },
        ],
      });
    if (!/^\d{4}-\d{2}-\d{2}$/.test(next.due))
      return problem(422, 'validation_failed', 'Invalid date', {
        errors: [{ pointer: '/due', code: 'invalid', message: 'Use a date as YYYY-MM-DD.' }],
      });
    applyNextAction(deal, next);
    touch(deal);
    announce(
      ['collection:deals'],
      deal.key,
      'updated',
      deal.version,
      request,
      'crm.deal.next_action_changed',
    );
    return entityResponse(dealDto(deal));
  }),

  // ---- people -----------------------------------------------------------------------------
  http.get('/api/v1/people', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, [
      'project',
      'q',
      'sort',
      'limit',
      'cursor',
      'include_total',
    ]);
    if (params instanceof Response) return params;
    const q = parseQuery(params.get('q'), auth);
    if (q instanceof Response) return q;
    const pii = hasPii(auth);
    const rows = sorted(
      mockCrm.persons.filter(
        (p) =>
          p.mergedInto === undefined &&
          matchesOwner(q, primaryCompanyOf(p.key)?.owner_id ?? null) &&
          q.text.every((t) => p.full_name.toLowerCase().includes(t)),
      ),
      params.get('sort') ?? 'full_name',
      { full_name: (p) => p.full_name, last_meeting_at: (p) => p.last_meeting_at ?? '' },
    );
    const page = pageOf(rows, params);
    return page instanceof Response
      ? page
      : json({ ...page, items: page.items.map((p) => personRow(p, pii)) });
  }),
  http.post('/api/v1/people\\:query', async ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const body = (await request.json().catch(() => ({}))) as {
      text?: string | null;
      limit?: number;
      cursor?: string | null;
      include_total?: boolean;
    };
    const params = new URLSearchParams();
    if (body.limit) params.set('limit', String(body.limit));
    if (body.cursor) params.set('cursor', body.cursor);
    if (body.include_total) params.set('include_total', 'true');
    const text = (body.text ?? '').toLowerCase().split(/\s+/).filter(Boolean);
    const rows = mockCrm.persons.filter((p) =>
      text.every((t) => p.full_name.toLowerCase().includes(t)),
    );
    const page = pageOf(rows, params);
    const pii = hasPii(auth);
    return page instanceof Response
      ? page
      : json({ ...page, items: page.items.map((p) => personRow(p, pii)) });
  }),
  http.post('/api/v1/people', async ({ request }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const body = await read(request);
    if (body instanceof Response) return body;
    const create = body as unknown as CreatePerson;
    if (typeof create.full_name !== 'string' || create.full_name.trim() === '')
      return problem(422, 'validation_failed', 'Invalid person', {
        errors: [{ pointer: '/full_name', code: 'invalid', message: 'The name is required.' }],
      });
    for (const e of create.emails ?? []) {
      const held = mockCrm.persons.find((p) => p.emails.some((x) => x.email === e.email));
      if (held) return existingConflict(held.key, 'The email belongs to another person.');
    }
    const n = mockCrm.nextPerson++;
    const now = new Date().toISOString();
    const rec: PersonRec = {
      key: `P-${String(n)}`,
      number: n,
      id: fixtureId('p', n),
      full_name: create.full_name.trim(),
      emails: (create.emails ?? []).map((e) => ({ email: e.email, primary: e.primary ?? false })),
      phone: create.phone ?? null,
      linkedin_url: create.linkedin_url ?? null,
      custom: {},
      version: 1,
      last_meeting_at: null,
      created_at: now,
      updated_at: now,
    };
    mockCrm.persons.push(rec);
    announce(['collection:people'], rec.key, 'created', 1, request, 'crm.person.created');
    return json(personDto(rec, auth), 201, etag(1));
  }),
  http.get('/api/v1/people/:key', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const rec = personByKey(String(params['key']));
    if (rec?.mergedInto) {
      const survivor = survivorOf(rec, personByKey);
      return survivor && survivor !== rec
        ? entityResponse({ ...personDto(survivor, auth), redirected_from: rec.key })
        : notFound('Person');
    }
    return rec ? entityResponse(personDto(rec, auth)) : notFound('Person');
  }),
  http.patch('/api/v1/people/:key', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const rec = personByKey(String(params['key']));
    if (!rec) return notFound('Person');
    const body = await read(request);
    if (body instanceof Response) return body;
    const stale = precondition(request, rec, () => ({ current: personDto(rec, auth) }));
    if (stale) return stale;
    const patch = body as PersonPatch;
    if (typeof patch.full_name === 'string') rec.full_name = patch.full_name;
    if (patch.emails)
      rec.emails = patch.emails.map((e) => ({ email: e.email, primary: e.primary ?? false }));
    if ('phone' in patch) rec.phone = patch.phone ?? null;
    if ('linkedin_url' in patch) rec.linkedin_url = patch.linkedin_url ?? null;
    if (patch.custom) rec.custom = mergeCustom(rec.custom, patch.custom);
    touch(rec);
    announce(['collection:people'], rec.key, 'updated', rec.version, request, 'crm.person.updated');
    return entityResponse(personDto(rec, auth));
  }),

  // ---- pipelines and the board ------------------------------------------------------------
  http.get('/api/v1/crm/pipelines', () => {
    const auth = authenticate();
    return auth instanceof Response ? auth : json([pipelineDto()]);
  }),
  http.get('/api/v1/crm/pipelines/:slug/board', ({ request, params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (params['slug'] !== PIPELINE_SLUG) return notFound('Pipeline');
    const search = listParams(request, BOARD_PARAMS);
    if (search instanceof Response) return search;
    const q = parseQuery(search.get('q'), auth);
    if (q instanceof Response) return q;
    const raw = search.get('limit_per_stage');
    const limit = raw === null ? mockCrm.boardLimit : Number(raw);
    if (!Number.isInteger(limit) || limit < 1 || limit > 200)
      return problem(422, 'invalid_query', 'limit_per_stage must be from 1 to 200');
    const board: Board = {
      pipeline: pipelineDto(),
      stages: STAGES.map((s) => column(s.key, q, 0, limit)),
    };
    return json(board);
  }),
  http.get('/api/v1/crm/pipelines/:slug/board/stages/:key', ({ request, params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (params['slug'] !== PIPELINE_SLUG) return notFound('Pipeline');
    const stage = String(params['key']);
    if (!stageOf(stage)) return notFound('Stage');
    const search = listParams(request, COLUMN_PARAMS);
    if (search instanceof Response) return search;
    const q = parseQuery(search.get('q'), auth);
    if (q instanceof Response) return q;
    let offset = 0;
    const cursor = search.get('cursor');
    if (cursor !== null) {
      const decoded = decodeCursor(cursor) as { stage?: string; offset?: number } | undefined;
      if (decoded?.stage !== stage || typeof decoded.offset !== 'number')
        return problem(422, 'invalid_cursor', 'The cursor belongs to another stage');
      offset = decoded.offset;
    }
    const raw = search.get('limit');
    const limit = raw === null ? 50 : Number(raw);
    if (!Number.isInteger(limit) || limit < 1 || limit > 200)
      return problem(422, 'invalid_query', 'limit must be from 1 to 200');
    return json(column(stage, q, offset, limit));
  }),
  http.get('/api/v1/crm/pipelines/:slug', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return params['slug'] === PIPELINE_SLUG ? entityResponse(pipelineDto()) : notFound('Pipeline');
  }),
  http.patch('/api/v1/crm/pipelines/:slug', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    if (params['slug'] !== PIPELINE_SLUG) return notFound('Pipeline');
    const body = await read(request);
    if (body instanceof Response) return body;
    const stale = precondition(request, { version: mockCrm.pipelineVersion }, () => ({
      current: pipelineDto(),
    }));
    if (stale) return stale;
    let rule: PricingRule | undefined;
    if ('pricing' in body) {
      // The rule is admin only and a replacement object: `null` is not allowed (ADR-0111).
      const refused = adminOnly(auth, false, 'Only admins can change the pricing rule');
      if (refused) return refused;
      const checked = validateRule(body['pricing'], mockPricing.rule);
      if (Array.isArray(checked)) return pricingInvalid(checked);
      rule = checked;
    }
    if (Array.isArray(body['lost_reasons'])) mockCrm.lostReasons = body['lost_reasons'].map(String);
    if ('lead_user_id' in body)
      mockCrm.leadUserId = (body['lead_user_id'] as string | null) ?? null;
    if (rule) applyRule(rule);
    mockCrm.pipelineVersion += 1;
    if (rule)
      commitChange(['collection:deals', 'collection:companies'], {
        ref: PIPELINE_SLUG,
        op: 'updated',
        version: mockCrm.pipelineVersion,
        event_type: 'crm.pipeline.updated',
      });
    return entityResponse(pipelineDto());
  }),
  http.get('/api/v1/crm/pipelines/:slug/stage-hints', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    return params['slug'] === PIPELINE_SLUG ? json(stageHints()) : notFound('Pipeline');
  }),
  http.post('/api/v1/crm/pipelines/:slug\\:previewPricing', async ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const refused = adminOnly(auth, false, 'Only admins can change the pricing rule');
    if (refused) return refused;
    if (params['slug'] !== PIPELINE_SLUG) return notFound('Pipeline');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const checked = validateRule(body['pricing'], mockPricing.rule);
    if (Array.isArray(checked)) return pricingInvalid(checked);
    const deals = mockCrm.deals.filter((d) => d.status !== 'merged').map(pricingDeal);
    return json(previewRule(mockPricing.rule, checked, deals));
  }),
  http.post('/api/v1/crm/pipelines/:slug\\:linkDeals', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const refused = adminOnly(auth, false, 'Only admins can link deals to prices');
    if (refused) return refused;
    if (params['slug'] !== PIPELINE_SLUG) return notFound('Pipeline');
    const body = await read(request);
    if (body instanceof Response) return body;
    const keys = body['deals'];
    if (
      !Array.isArray(keys) ||
      keys.length > 500 ||
      !keys.every((k) => typeof k === 'string') ||
      typeof body['price_id'] !== 'string'
    )
      return problem(422, 'validation_failed', 'Invalid link', {
        errors: [
          { pointer: '/deals', code: 'invalid', message: 'Send up to 500 deal keys and a price.' },
        ],
      });
    const price = catalogPriceById(body['price_id']);
    if (!price || !isOffered(mockPricing.rule, price))
      return problem(422, 'crm.price_not_offered', 'This price is not offered', {
        errors: [
          {
            pointer: '/price_id',
            code: 'not_offered',
            message: 'The pipeline does not offer this price.',
          },
        ],
      });
    const linked: string[] = [];
    const skipped: { deal: string; reason: string }[] = [];
    for (const key of keys) {
      const deal = dealByKey(key);
      if (!deal || deal.status === 'merged') {
        skipped.push({ deal: key, reason: 'not_found' });
        continue;
      }
      const why = linkSkip(mockPricing.rule, price, pricingDeal(deal));
      if (why) {
        skipped.push({ deal: deal.key, reason: why });
        continue;
      }
      linked.push(deal.key);
      if (body['dry_run'] === true) continue;
      // The snapshot is recorded; the value does not change, so there is no value event.
      deal.price = snapshotOf(price, mockPricing.rule);
      touch(deal);
      commitChange(['collection:deals', `entity:${deal.key}`], {
        ref: deal.key,
        op: 'updated',
        version: deal.version,
        event_type: 'crm.deal.updated',
      });
    }
    return json({ linked, skipped });
  }),
  http.patch('/api/v1/crm/pipelines/:slug/stages/:key', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    if (params['slug'] !== PIPELINE_SLUG) return notFound('Pipeline');
    const stage = stageOf(String(params['key']));
    if (!stage) return notFound('Stage');
    const body = await read(request);
    if (body instanceof Response) return body;
    const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
    if (name === '' || name.length > 40)
      return problem(422, 'validation_failed', 'Invalid name', {
        errors: [{ pointer: '/name', code: 'invalid', message: 'The name is 1 to 40 characters.' }],
      });
    stageName.set(stage.key, name);
    mockCrm.pipelineVersion += 1;
    commitChange(['collection:deals'], {
      ref: PIPELINE_SLUG,
      op: 'updated',
      version: mockCrm.pipelineVersion,
      event_type: 'crm.pipeline.updated',
    });
    return entityResponse(pipelineDto());
  }),

  // ---- the rest of /crm -------------------------------------------------------------------
  http.get('/api/v1/crm/resolve', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['project', 'domain', 'email']);
    if (params instanceof Response) return params;
    const domainParam = params.get('domain');
    const emailParam = params.get('email');
    if (domainParam === null && emailParam === null)
      return problem(422, 'invalid_query', 'Give a domain or an email');
    if (emailParam !== null && !hasPii(auth))
      return problem(403, 'forbidden', 'Looking up an email needs dc:crm.pii');
    const out: Resolution = { rule: 'domain_exact' };
    if (emailParam !== null) {
      const person = mockCrm.persons.find((p) =>
        p.emails.some((e) => e.email.toLowerCase() === emailParam.toLowerCase()),
      );
      if (person) {
        out.person = { key: person.key, name: person.full_name };
        out.rule = 'email_exact';
      }
    }
    const domain = domainOf(domainParam ?? emailParam?.split('@')[1] ?? '');
    if (['gmail.com', 'outlook.com', 'yahoo.com'].includes(domain))
      return json({ rule: 'free_mail' } satisfies Resolution);
    const company = companyByDomain(domain);
    if (company) out.company = { key: company.key, name: company.name };
    return json(out);
  }),
  http.get('/api/v1/crm/fields', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const entity = new URL(request.url).searchParams.get('entity');
    const defs: CustomFieldDefinition[] = [
      {
        entity: 'company',
        key: 'org_size',
        label: 'Org size',
        type: 'number',
        options: { integer: true, min: 0 },
        position: 0,
        required: false,
      },
      {
        entity: 'company',
        key: 'seats',
        label: 'Seats',
        type: 'number',
        options: { integer: true, min: 0 },
        position: 1,
        required: false,
      },
      {
        entity: 'company',
        key: 'use_cases',
        label: 'Use cases',
        type: 'multi_select',
        options: { choices: ['Sales', 'Operations', 'Support', 'Marketing'], allow_other: true },
        position: 2,
        required: false,
      },
      {
        entity: 'company',
        key: 'support_channels',
        label: 'Support channels',
        type: 'multi_select',
        options: {
          choices: ['Email', 'Chat', 'Phone', 'Social media', 'Forum'],
          allow_other: true,
          visible_if: { field: 'use_cases', in: ['Support'] },
        },
        position: 3,
        required: false,
      },
      {
        entity: 'company',
        key: 'industry',
        label: 'Industry',
        type: 'multi_select',
        options: {
          choices: ['Software', 'Retail', 'Finance', 'Healthcare', 'Logistics'],
          allow_other: true,
        },
        position: 4,
        required: false,
      },
      {
        entity: 'company',
        key: 'regions',
        label: 'Regions',
        type: 'multi_select',
        options: {
          choices: [
            'North America',
            'Europe',
            'Asia-Pacific',
            'Latin America',
            'Middle East and Africa',
          ],
          allow_other: true,
        },
        position: 5,
        required: false,
      },
      {
        entity: 'company',
        key: 'languages',
        label: 'Languages',
        type: 'multi_select',
        options: { choices: ['English', 'German', 'French', 'Spanish'], allow_other: true },
        position: 6,
        required: false,
      },
      {
        entity: 'company',
        key: 'existing_customer',
        label: 'Existing customer',
        type: 'checkbox',
        options: {},
        position: 7,
        required: false,
      },
      {
        entity: 'deal',
        key: 'pilot_start',
        label: 'Pilot start',
        type: 'date',
        options: {},
        position: 0,
        required: false,
      },
    ];
    return json(entity === null ? defs : defs.filter((d) => d.entity === entity));
  }),
  http.get('/api/v1/crm/suggestions', () => {
    const auth = authenticate();
    return auth instanceof Response
      ? auth
      : json(mockCrm.suggestions.filter((s) => s.state === 'open'));
  }),
  http.post('/api/v1/crm/suggestions/:domain\\:add', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const suggestion = mockCrm.suggestions.find(
      (s) => s.domain === params['domain'] && s.state === 'open',
    );
    if (!suggestion) return notFound('Suggestion');
    const body = await read(request);
    if (body instanceof Response) return body;
    const add = body as AddSuggestion;
    const made = mintCompany(
      {
        name: add.name ?? suggestion.derived_name,
        domains: [suggestion.domain],
        website: null,
        deal: add.create_deal === false ? null : {},
        origin: 'meeting',
      },
      auth,
    );
    if (made instanceof Response) return made;
    suggestion.state = 'added';
    announce(
      ['collection:companies', 'collection:deals'],
      made.key,
      'created',
      1,
      request,
      'crm.company.created',
    );
    return json(companyDto(made, auth), 201, etag(made.version));
  }),
  http.post('/api/v1/crm/suggestions/:domain\\:ignore', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const suggestion = mockCrm.suggestions.find(
      (s) => s.domain === params['domain'] && s.state === 'open',
    );
    if (!suggestion) return notFound('Suggestion');
    suggestion.state = 'ignored';
    return new HttpResponse(null, { status: 204 });
  }),
  http.post('/api/v1/crm/match-overrides', async ({ request }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const body = await read(request);
    if (body instanceof Response) return body;
    const set = body as unknown as SetMatchOverride;
    const rec: MatchOverride = {
      id: `0192f3c0-0000-7000-8700-${String(mockCrm.overrides.length + 1).padStart(12, '0')}`,
      subject_kind: set.subject_kind,
      subject_key: set.subject_kind === 'email' ? maskEmail(set.subject_key) : set.subject_key,
      target: set.target ?? null,
      created_at: new Date().toISOString(),
      created_by: auth.user.user.id,
    };
    mockCrm.overrides.push(rec);
    return json(rec, 201);
  }),
  http.delete('/api/v1/crm/match-overrides/:id', async ({ request, params }) => {
    const auth = await writeGate(request);
    if (auth instanceof Response) return auth;
    const before = mockCrm.overrides.length;
    mockCrm.overrides = mockCrm.overrides.filter((o) => o.id !== params['id']);
    return mockCrm.overrides.length === before
      ? notFound('Override')
      : new HttpResponse(null, { status: 204 });
  }),
  http.get('/api/v1/crm/export', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const entity = new URL(request.url).searchParams.get('entity');
    if (entity !== 'companies' && entity !== 'contacts' && entity !== 'deals')
      return problem(422, 'invalid_query', 'entity is companies, contacts or deals');
    const pii = hasPii(auth);
    const lines =
      entity === 'companies'
        ? [
            'key,name,website',
            ...mockCrm.companies.map((c) => `${c.key},${c.name},${c.website ?? ''}`),
          ]
        : entity === 'deals'
          ? ['key,company,stage', ...mockCrm.deals.map((d) => `${d.key},${d.company},${d.stage}`)]
          : [
              'key,name,email',
              ...mockCrm.persons.map(
                (p) =>
                  `${p.key},${p.full_name},${pii ? (p.emails[0]?.email ?? '') : maskEmail(p.emails[0]?.email ?? 'x@x')}`,
              ),
            ];
    return new HttpResponse(`${lines.join('\n')}\n`, { headers: { 'Content-Type': 'text/csv' } });
  }),
];

/** `C-n`, `P-n` and `D-n` for the shell's ref resolver (chips, hover cards, search): the stage is the chip state. */
export function resolveMockCrmRef(ref: string, userId: string): ResolvedRefDto | undefined {
  const m = /^([CPD])-(\d+)$/i.exec(ref);
  if (!m) return undefined;
  const user = findMockUser(userId);
  if (!user || user.role === 'guest') return undefined;
  const kind = (m[1] ?? '').toUpperCase();
  const key = `${kind}-${m[2] ?? ''}`;
  if (kind === 'C') {
    const c = companyByKey(key);
    if (!c) return undefined;
    const into = c.mergedInto ? survivorOf(c, companyByKey) : undefined;
    if (into && into !== c)
      return {
        ref: c.key,
        canonical_ref: into.key,
        id: null,
        module: 'crm',
        entity_type: 'company',
        title: null,
        chip_state: 'merged',
        state: 'merged',
        url: null,
      };
    return {
      ref: c.key,
      canonical_ref: c.key,
      id: c.id,
      module: 'crm',
      entity_type: 'company',
      title: c.name,
      chip_state: openDeal(c.key)?.stage ?? dealsOf(c.key)[0]?.stage ?? null,
      state: c.status === 'active' ? 'active' : 'archived',
      url: `/crm/companies/${c.key}`,
    };
  }
  if (kind === 'D') {
    const d = dealByKey(key);
    const c = d && companyByKey(d.company);
    if (!d || !c) return undefined;
    return {
      ref: d.key,
      canonical_ref: d.key,
      id: d.id,
      module: 'crm',
      entity_type: 'deal',
      title: c.name,
      chip_state: d.stage,
      state: 'active',
      url: `/crm/deals/${d.key}`,
    };
  }
  const p = personByKey(key);
  if (!p) return undefined;
  const into = p.mergedInto ? survivorOf(p, personByKey) : undefined;
  if (into && into !== p)
    return {
      ref: p.key,
      canonical_ref: into.key,
      id: null,
      module: 'crm',
      entity_type: 'person',
      title: null,
      chip_state: 'merged',
      state: 'merged',
      url: null,
    };
  return {
    ref: p.key,
    canonical_ref: p.key,
    id: p.id,
    module: 'crm',
    entity_type: 'person',
    title: p.full_name,
    chip_state: null,
    state: 'active',
    url: `/crm/people/${p.key}`,
  };
}

/** One search hit of the CRM kinds, as `GET /api/v1/search` answers it (`crates/.../crm/impl/src/search.rs`). */
export interface MockCrmHit {
  ref: string;
  kind: 'company' | 'person' | 'deal';
  title: string;
  subtitle: string | null;
  chip: { status: string | null };
}

/**
 * The CRM's search documents for `dev:mock` (P5): companies by name and domain, people by name,
 * deals by company name. Guests find nothing, as the resolver treats them.
 */
export function searchMockCrm(
  needle: string,
  kinds: readonly string[] | undefined,
  userId: string,
): MockCrmHit[] {
  const q = needle.trim().toLowerCase();
  const user = findMockUser(userId);
  if (q === '' || !user || user.role === 'guest') return [];
  const want = (kind: string) => !kinds || kinds.includes(kind);
  const hits: MockCrmHit[] = [];
  if (want('company'))
    for (const c of mockCrm.companies) {
      const domains = c.domains.map((d) => d.domain);
      if (c.status !== 'active') continue;
      if (![c.name, ...domains].some((t) => t.toLowerCase().includes(q))) continue;
      hits.push({
        ref: c.key,
        kind: 'company',
        title: c.name,
        subtitle: domains[0] ?? null,
        chip: { status: openDeal(c.key)?.stage ?? null },
      });
    }
  if (want('person'))
    for (const p of mockCrm.persons.filter((x) => x.mergedInto === undefined)) {
      if (!p.full_name.toLowerCase().includes(q)) continue;
      const contact = mockCrm.companies
        .flatMap((c) =>
          c.contacts.filter((k) => k.person === p.key && k.current).map((k) => ({ c, k })),
        )
        .at(0);
      const subtitle = [contact?.k.title, contact?.c.name].filter(Boolean).join(' · ');
      hits.push({
        ref: p.key,
        kind: 'person',
        title: p.full_name,
        subtitle: subtitle || null,
        chip: { status: null },
      });
    }
  if (want('deal'))
    for (const d of mockCrm.deals) {
      const c = companyByKey(d.company);
      if (d.status !== 'open' || !c || !c.name.toLowerCase().includes(q)) continue;
      hits.push({
        ref: d.key,
        kind: 'deal',
        title: c.name,
        subtitle: `Deal · ${stageOf(d.stage)?.name ?? d.stage}`,
        chip: { status: d.stage },
      });
    }
  return hits;
}

/**
 * The CRM company holding `domain`, as the Web analytics mock shows it (a `CompanyRef` with the
 * open deal's stage label), or null when the CRM has none.
 */
export function mockCrmCompanyByDomain(
  domain: string,
): { id: string; key: string; name: string; stage: { key: string; label: string } | null } | null {
  const rec = companyByDomain(domain);
  if (!rec) return null;
  const open = openDeal(rec.key);
  return {
    id: rec.id,
    key: rec.key,
    name: rec.name,
    stage: open ? { key: open.stage, label: stageName.get(open.stage) ?? open.stage } : null,
  };
}

/** The CRM person key holding `email`, or null. */
export function mockCrmPersonKey(email: string): string | null {
  const wanted = email.toLowerCase();
  return (
    mockCrm.persons.find(
      (p) => p.mergedInto === undefined && p.emails.some((e) => e.email.toLowerCase() === wanted),
    )?.key ?? null
  );
}

/** What `recordMockEmailSent` needs to know about a send (ADR-0110 section 5: `email.sent`; `userKey` is the sender's user UUID). */
export interface MockEmailSent {
  sender: { userKey: string; name: string };
  subject: string;
  to: readonly string[];
  cc: readonly string[];
  subjectRefs: readonly string[];
  /** `campaignRef` is the `MC-` key beside a partner source's `ref` (the partner's UUID). */
  source: { kind: string; ref?: string | null; label?: string | null; campaignRef?: string | null };
}

/**
 * The CRM consumer of `integrations.action.executed` (kind `email`): `subject_refs` first (the
 * company or person the sender clicked from), then the recipients by address and domain. One
 * `email.sent` item per company reached; a send that matches nothing writes none (it stays in the
 * sender's Sent panel). Returns the keys of the companies that got an item.
 */
export function recordMockEmailSent(sent: MockEmailSent): string[] {
  const persons = new Map<string, PersonRec>();
  const companies = new Map<string, CompanyRec>();
  for (const ref of sent.subjectRefs) {
    const company = ref.toUpperCase().startsWith('C-') ? companyByKey(ref) : undefined;
    if (company) companies.set(company.key, company);
    const person = ref.toUpperCase().startsWith('P-') ? personByKey(ref) : undefined;
    if (person) {
      persons.set(person.key, person);
      const home = primaryCompanyOf(person.key);
      if (home) companies.set(home.key, home);
    }
  }
  const names = (list: readonly string[]) =>
    list.map((address) => {
      const wanted = address.toLowerCase();
      const person = mockCrm.persons.find(
        (p) => p.mergedInto === undefined && p.emails.some((e) => e.email.toLowerCase() === wanted),
      );
      if (person) {
        persons.set(person.key, person);
        const home = primaryCompanyOf(person.key);
        if (home) companies.set(home.key, home);
        return person.full_name;
      }
      const byDomain = companyByDomain(wanted.split('@')[1] ?? '');
      if (byDomain) companies.set(byDomain.key, byDomain);
      return address;
    });
  const toNames = names(sent.to);
  const ccNames = names(sent.cc);
  const person = [...persons.values()][0];
  for (const company of companies.values()) {
    mockCrm.timeline.push({
      id: `0192f3c0-0000-7000-8600-${String(mockCrm.timeline.length + 1).padStart(12, '0')}`,
      company: company.key,
      kind: 'email.sent',
      occurred_at: new Date().toISOString(),
      payload: {
        sender: { user_key: sent.sender.userKey, name: sent.sender.name },
        subject: sent.subject,
        to_names: toNames,
        cc_names: ccNames,
        source: {
          kind: sent.source.kind,
          ...(sent.source.ref ? { ref: sent.source.ref } : {}),
          ...(sent.source.campaignRef ? { campaign_ref: sent.source.campaignRef } : {}),
          ...(sent.source.label ? { label: sent.source.label } : {}),
        },
      },
      person: person?.key ?? null,
      source_module: 'outreach',
      subject_ref: sent.source.ref ?? null,
      group: 'email',
    });
  }
  return [...companies.keys()];
}
