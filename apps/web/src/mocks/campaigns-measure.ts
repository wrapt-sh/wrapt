import { http, HttpResponse, type HttpHandler } from 'msw';
import {
  addDays,
  commit,
  currentGoal,
  guardFailed,
  invalid,
  isAdmin,
  isAgent,
  json,
  mockCampaigns,
  moduleProblem,
  nowIso,
  proposed,
  record,
  respond,
  spendTotals,
  textOr,
  todayIso,
  touch,
  userRef,
  withCampaign,
  type Json,
  type Money,
  type Rec,
} from './campaigns';
import { PARTNER_DIRECTORY } from './campaigns-fixtures';
import {
  MEASURE_PEOPLE,
  emptyMeasureFixture,
  type MeasureBasis,
  type MeasureFixture,
  type MeasureLead,
  type MeasureReadout,
} from './campaigns-measure-fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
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

/*
 * The measurement routes of the Campaigns mock (CM3b G1): the CM3a read contract over the fixtures of
 * `campaigns-measure-fixtures.ts`. Pacing, views, cost per stage and the readout windows are
 * derived from the campaign and the fixture, as the server derives them. Errors are the
 * server's: `409 campaigns.lead_exists`, `422 campaigns.evidence_required`, `409
 * campaigns.person_erased`, `409 campaigns.alias_conflict`, `409 campaigns.window_not_ready`,
 * `422 campaigns.override_reason_required`, `403 campaigns.agent_unsupported` (an agent cannot
 * take or waive a window), `409 campaigns.guard_failed` (guard `readouts`). The windows list has
 * no draft text and no ids of drafts (plan decision 7).
 *
 * Request headers that switch a viewer state on: `x-mock-no-pii: 1` (no `dc:crm.pii`: lead
 * `person` is `null`) and `x-mock-no-revenue: 1` (no `dc:revenue`: `won.amount` is `null`).
 * Money is one company currency: spend in other currencies is ignored.
 * Lead and readout writes emit events without changing the campaign version.
 */

const LEAD_MODELS = ['sourced', 'influenced', 'last_non_direct'];
const BASES = ['touch', 'self_reported', 'event_import', 'code', 'manual'];
const WINDOW_KEYS = ['launch_30', 'launch_90', 'stop_30', 'stop_90'];
const COMPANY_CURRENCY = 'USD';
const COMPANIES: Readonly<Record<string, string>> = {
  'C-801': 'Northwind Labs',
  'C-802': 'Orbit Works',
  'C-803': 'Lumen Systems',
  'C-804': 'Harbor Analytics',
};

const state = () => mockCampaigns.measure;
const fixtureOf = (rec: Rec): MeasureFixture =>
  state().fixtures.get(rec.key) ?? emptyMeasureFixture();
const leadsOf = (rec: Rec): MeasureLead[] => {
  let list = state().leads.get(rec.key);
  if (!list) {
    list = [];
    state().leads.set(rec.key, list);
  }
  return list;
};
const aliasesOf = (rec: Rec) => {
  let list = state().aliases.get(rec.key);
  if (!list) {
    list = [];
    state().aliases.set(rec.key, list);
  }
  return list;
};
const readoutsOf = (rec: Rec): Map<string, MeasureReadout> => {
  let map = state().readouts.get(rec.key);
  if (!map) {
    map = new Map();
    state().readouts.set(rec.key, map);
  }
  return map;
};

const noPii = (request: Request): boolean => request.headers.get('x-mock-no-pii') === '1';
const noRevenue = (request: Request): boolean => request.headers.get('x-mock-no-revenue') === '1';

const round1 = (n: number): number => Math.round(n * 10) / 10;
const dayCount = (from: string, to: string): number =>
  Math.round((Date.parse(`${to}T00:00:00Z`) - Date.parse(`${from}T00:00:00Z`)) / 86_400_000);

const noContent = (): Response =>
  new HttpResponse(null, { status: 204, headers: { 'Cache-Control': 'no-store' } });

const agentUnsupported = (): Response =>
  moduleProblem(403, 'campaigns.agent_unsupported', 'Agents cannot do this yet');

/** The company-currency spend of the campaign, or `undefined` without spend. */
function companySpend(rec: Rec): Money | undefined {
  const totals = spendTotals(rec);
  return totals.find((m) => m.currency === COMPANY_CURRENCY) ?? totals[0];
}

// ---- leads -------------------------------------------------------------------------------

const isRetracted = (l: MeasureLead): boolean =>
  l.bases.length > 0 && l.bases.every((b) => b.retracted_at !== null);
const activeLeads = (rec: Rec): MeasureLead[] => leadsOf(rec).filter((l) => !isRetracted(l));

function basisDto(b: MeasureBasis): Json {
  return {
    basis: b.basis,
    link_id: null,
    evidence: b.evidence,
    created_by: b.created_by === null ? null : userRef(b.created_by),
    at: b.at,
    retracted_at: b.retracted_at,
    retract_reason: b.retract_reason,
  };
}

function leadDto(l: MeasureLead, hidePii: boolean): Json {
  return {
    person_key: l.person_key,
    person: hidePii ? null : { name: l.name },
    company: l.company,
    bases: l.bases.map(basisDto),
    models: l.models,
    first_touch_at: l.first_touch_at,
    last_touch_at: l.last_touch_at,
    touch_count: l.touch_count,
    retracted: isRetracted(l),
  };
}

const lastAt = (l: MeasureLead): string =>
  l.bases
    .map((b) => b.at)
    .sort()
    .at(-1) ?? '';

function views(rec: Rec): Json {
  const live = activeLeads(rec);
  const count = (model: string): number =>
    live.filter((l) => l.models.includes(model as never)).length;
  return {
    sourced: count('sourced'),
    influenced: count('influenced'),
    last_non_direct: count('last_non_direct'),
    also_linked: live.filter((l) =>
      l.bases.some((b) => b.basis !== 'touch' && b.retracted_at === null),
    ).length,
    no_crm_person: fixtureOf(rec).noCrmPerson,
    note: 'influenced counts are not additive across campaigns',
  };
}

function leadEvent(rec: Rec, event: 'linked' | 'unlinked'): void {
  commitChange(['collection:campaigns', `entity:${rec.key}`], {
    ref: rec.key,
    event_type: `campaigns.lead.${event}`,
    op: 'updated',
    version: rec.version,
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

function listLeads(request: Request, rec: Rec): Response {
  const q = listParams(request, ['basis', 'model', 'include_retracted', 'cursor', 'limit']);
  if (q instanceof Response) return q;
  const limit = pageLimit(q);
  if (limit instanceof Response) return limit;
  const model = q.get('model');
  if (model !== null && !LEAD_MODELS.includes(model))
    return problem(422, 'invalid_query', 'model must be sourced, influenced or last_non_direct');
  const basis = q.get('basis');
  if (basis !== null && !BASES.includes(basis))
    return problem(422, 'invalid_query', `basis must be one of ${BASES.join(', ')}`);
  const offset = offsetOf(q.get('cursor'));
  if (offset instanceof Response) return offset;
  const withRetracted = q.get('include_retracted') === 'true';
  const rows = leadsOf(rec)
    .filter((l) => withRetracted || !isRetracted(l))
    .filter((l) => model === null || l.models.includes(model as never))
    .filter(
      (l) =>
        basis === null ||
        l.bases.some((b) => b.basis === basis && (withRetracted || b.retracted_at === null)),
    )
    .sort((a, b) => lastAt(b).localeCompare(lastAt(a)) || a.person_key.localeCompare(b.person_key));
  const hide = noPii(request);
  return json({
    items: rows.slice(offset, offset + limit).map((l) => leadDto(l, hide)),
    next_cursor: offset + limit < rows.length ? encodeCursor({ offset: offset + limit }) : null,
  });
}

const personOf = (key: string): { name: string; erased?: true } | undefined =>
  MEASURE_PEOPLE[key] ??
  (() => {
    const p = PARTNER_DIRECTORY.find((d) => d.key === key);
    return p ? { name: p.name } : undefined;
  })();

const evidenceOf = (value: unknown) => {
  const raw = object(value) ? value : {};
  const field = (name: string): string | null => {
    const v = raw[name];
    return typeof v === 'string' && v.trim() !== '' ? v.trim() : null;
  };
  return { text: field('text'), url: field('url'), quote: field('quote') };
};

async function addLead(request: Request, rec: Rec, hide: boolean, by: string): Promise<Response> {
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  const key = textOr(body['person_key'], '');
  if (!/^P-\d+$/.test(key)) return invalid('/person_key', 'person_key must look like P-12');
  const person = personOf(key);
  if (!person) return moduleProblem(422, 'campaigns.unknown_person', 'That person was not found');
  if (person.erased) return moduleProblem(409, 'campaigns.person_erased', 'This person was erased');
  const evidence = evidenceOf(body['evidence']);
  if (evidence.text === null && evidence.url === null && evidence.quote === null)
    return moduleProblem(422, 'campaigns.evidence_required', 'A manual link needs evidence');
  if (evidence.url !== null && !/^https?:\/\//.test(evidence.url))
    return invalid('/evidence/url', 'The link must start with http:// or https://');
  if (body['basis'] != null && body['basis'] !== 'manual')
    return invalid('/basis', 'Only a manual link is made by hand');
  const companyKey = body['company_key'];
  if (companyKey != null && (typeof companyKey !== 'string' || !(companyKey in COMPANIES)))
    return invalid('/company_key', 'Unknown company');
  const list = leadsOf(rec);
  const existing = list.find((l) => l.person_key === key);
  if (existing?.bases.some((b) => b.basis === 'manual' && b.retracted_at === null))
    return moduleProblem(409, 'campaigns.lead_exists', 'This person is already linked by hand');
  const at = nowIso();
  const basis: MeasureBasis = {
    basis: 'manual',
    evidence,
    created_by: by,
    at,
    retracted_at: null,
    retract_reason: null,
  };
  let target = existing;
  if (target) target.bases.push(basis);
  else {
    target = {
      person_key: key,
      name: person.name,
      company:
        typeof companyKey === 'string'
          ? { key: companyKey, name: COMPANIES[companyKey] ?? '' }
          : null,
      bases: [basis],
      models: [],
      first_touch_at: null,
      last_touch_at: null,
      touch_count: 0,
    };
    list.push(target);
  }
  leadEvent(rec, 'linked');
  return json(leadDto(target, hide), 201);
}

async function retractLead(request: Request, rec: Rec, hide: boolean): Promise<Response> {
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  const key = textOr(body['person_key'], '');
  const basis = textOr(body['basis'], '');
  if (!BASES.includes(basis)) return invalid('/basis', 'Unknown basis');
  const reason = textOr(body['reason'], '').trim();
  if (reason === '') return invalid('/reason', 'A reason is required');
  const lead = leadsOf(rec).find((l) => l.person_key === key);
  const target = lead?.bases.filter((b) => b.basis === basis);
  if (!lead || !target || target.length === 0) return problem(404, 'not_found', 'Lead not found');
  const open = target.filter((b) => b.retracted_at === null);
  // Retracting a basis that is already retracted changes nothing.
  if (open.length === 0) return json(leadDto(lead, hide));
  const at = nowIso();
  for (const b of open) {
    b.retracted_at = at;
    b.retract_reason = reason;
  }
  if (basis === 'touch') lead.models = [];
  leadEvent(rec, 'unlinked');
  return json(leadDto(lead, hide));
}

// ---- aliases -----------------------------------------------------------------------------

const normalise = (answer: unknown): string =>
  typeof answer === 'string' ? answer.trim().toLowerCase().replace(/\s+/g, ' ') : '';

function aliasOwner(answer: string): string | undefined {
  for (const [key, list] of state().aliases) if (list.some((a) => a.answer === answer)) return key;
  return undefined;
}

const aliasDto = (a: { answer: string; created_at: string; created_by: string }): Json => ({
  answer: a.answer,
  created_at: a.created_at,
  created_by: userRef(a.created_by),
});

function addAlias(rec: Rec, answer: string, by: string): Response {
  if (answer === '' || answer.length > 200)
    return invalid('/answer', 'The answer must be 1 to 200 characters');
  const owner = aliasOwner(answer);
  if (owner !== undefined && owner !== rec.key)
    return moduleProblem(
      409,
      'campaigns.alias_conflict',
      'That answer belongs to another campaign',
    );
  const list = aliasesOf(rec);
  let alias = list.find((a) => a.answer === answer);
  if (!alias) {
    alias = { answer, created_at: nowIso(), created_by: by };
    list.push(alias);
    commitChange(['collection:campaigns', `entity:${rec.key}`], {
      ref: rec.key,
      event_type: 'campaigns.alias.added',
      op: 'updated',
      version: rec.version,
    });
  }
  return json(aliasDto(alias), 201);
}

// ---- measurement -------------------------------------------------------------------------

function goalProgress(rec: Rec, fx: MeasureFixture): Json | null {
  const g = currentGoal(rec);
  if (!g) return null;
  const launched = rec.launched_at !== null;
  const measured = launched && fx.current !== null;
  const model = fx.goalModel ?? g.model;
  return {
    metric_key: g.metric_key,
    metric_name: g.metric_name,
    metric_version: g.metric_version,
    model,
    target: g.target,
    direction: g.direction,
    due_date: g.due_date,
    window_days: g.window_days,
    lookback_days: 90,
    current: measured ? fx.current : null,
    state: measured ? 'measured' : 'unmeasured',
    unmeasured_reason: measured ? null : launched ? 'unavailable' : 'not_launched',
    label: model === 'observational' ? 'not attributed' : null,
  };
}

function pacingOf(rec: Rec, fx: MeasureFixture): Json | null {
  const g = currentGoal(rec);
  if (!g || rec.launched_at === null) return null;
  const from = rec.launched_at.slice(0, 10);
  const total = Math.max(1, dayCount(from, g.due_date) - fx.pausedDays);
  const end = todayIso() < g.due_date ? todayIso() : g.due_date;
  const elapsed = Math.min(total, Math.max(0, dayCount(from, end) - fx.pausedDays));
  const expected = round1((g.target * elapsed) / total);
  const measured = fx.current !== null;
  const current = fx.current ?? 0;
  const ratio = expected > 0 ? current / expected : null;
  let label = 'on_pace';
  if (!measured || current === 0) label = 'no_data';
  else if (ratio === null) label = 'ahead';
  else if (g.direction === 'up')
    label = ratio >= 1.1 ? 'ahead' : ratio < 0.9 ? 'behind' : 'on_pace';
  else label = ratio <= 0.9 ? 'ahead' : ratio >= 1.1 ? 'behind' : 'on_pace';
  return {
    label,
    expected_today: expected,
    current,
    ratio: ratio === null ? null : round1(ratio * 100) / 100,
    forecast: measured && elapsed > 0 ? round1((current * total) / elapsed) : null,
    forecast_label: 'projection',
    thresholds: { ahead_pct: 110, behind_pct: 90 },
    curve: fx.curve,
    paused_days: fx.pausedDays,
  };
}

const coverageDto = (fx: MeasureFixture): Json => ({
  persons: {
    attributed_here: fx.coverage.attributed_here,
    attributed_elsewhere: fx.coverage.attributed_elsewhere,
    converted_no_tracked_touch: fx.coverage.converted_no_tracked_touch,
  },
  events: { all_conversions: fx.coverage.all_conversions, by_consented: fx.coverage.by_consented },
  reconcilable: fx.coverage.reconcilable,
  label: fx.coverage.label,
});

function measurement(rec: Rec): Json {
  const fx = fixtureOf(rec);
  const launched = rec.launched_at !== null;
  const asOf = nowIso();
  const corrections = leadsOf(rec)
    .flatMap((l) => l.bases)
    .filter((b) => b.basis === 'touch' && b.retracted_at !== null).length;
  return {
    as_of: asOf,
    data_through: launched ? asOf : null,
    goal: goalProgress(rec, fx),
    pacing: pacingOf(rec, fx),
    views: views(rec),
    coverage: coverageDto(fx),
    corrections,
    impact:
      launched && fx.impact
        ? {
            annotation_id: `0198c00b-0000-7000-8000-${String(rec.number).padStart(12, '0')}`,
            method: 'pre/post (observational)',
            ...fx.impact,
          }
        : null,
    secondary: launched
      ? fx.secondary.map((m) => ({
          metric_key: m.metric_key,
          name: m.name,
          version: m.version,
          current: m.current,
          baseline: m.baseline,
        }))
      : [],
    guardrails: launched ? fx.guardrails.map((m) => ({ ...m })) : [],
  };
}

/** Spend per result of a stage: one company-currency spend over a count above zero. */
function costPer(
  spend: Money | undefined,
  count: number | null,
): { cost_per: Money | null; cost_reason: string | null } {
  if (spend === undefined) return { cost_per: null, cost_reason: 'no_spend' };
  if (count === null || count <= 0) return { cost_per: null, cost_reason: 'no_results' };
  return {
    cost_per: { amount_minor: Math.round(spend.amount_minor / count), currency: spend.currency },
    cost_reason: null,
  };
}

function funnel(rec: Rec, hideRevenue: boolean): Json {
  const fx = fixtureOf(rec);
  const spend = companySpend(rec);
  const stage = (key: string, over: Json = {}): Json => ({
    key,
    count: null,
    amount: null,
    cost_per: null,
    cost_reason: null,
    available: true,
    unavailable_reason: null,
    ...over,
  });
  const counted = (key: string, count: number | null, unavailable: string): Json =>
    count === null
      ? stage(key, { available: false, unavailable_reason: unavailable })
      : stage(key, { count, ...costPer(spend, count) });
  const pipelineMoney = fx.pipeline.find((m) => m.currency === COMPANY_CURRENCY);
  const stages = [
    stage('spend', { amount: spend ? [spend] : [] }),
    counted('reach', fx.reach, 'no_web_data'),
    counted('engagement', fx.engagement, 'engagement_unavailable'),
    stage('leads', { count: activeLeads(rec).length, ...costPer(spend, activeLeads(rec).length) }),
    counted('qualified', fx.qualified, 'no_crm_data'),
    stage('pipeline', { amount: pipelineMoney ? [pipelineMoney] : [] }),
    stage('won', {
      count: fx.won,
      amount: hideRevenue ? null : fx.wonAmount.filter((m) => m.currency === COMPANY_CURRENCY),
      ...costPer(spend, fx.won),
    }),
  ];
  return {
    stages,
    pipeline_per_spend:
      spend === undefined
        ? { ratio: null, currency: null, reason: 'no_spend' }
        : {
            ratio: round1((pipelineMoney?.amount_minor ?? 0) / spend.amount_minor),
            currency: spend.currency,
            reason: null,
          },
    per_link: rec.links
      .filter((l) => !l.archived)
      .map((l) => ({
        code: l.code,
        label: `${l.utm_source} · ${l.placement}`,
        sessions: fx.sessions[l.code] ?? 0,
      })),
    data_through: rec.launched_at === null ? null : nowIso(),
  };
}

function headline(rec: Rec): Json {
  const fx = fixtureOf(rec);
  const g = currentGoal(rec);
  const spend = companySpend(rec);
  const leads = activeLeads(rec).length;
  return {
    key: rec.key,
    status: rec.status,
    spend: spend ?? null,
    leads,
    cost_per_lead: leads > 0 && spend ? costPer(spend, leads).cost_per : null,
    goal: g
      ? {
          metric_key: g.metric_key,
          target: g.target,
          due_date: g.due_date,
          current: rec.launched_at !== null ? fx.current : null,
        }
      : null,
    data_through: rec.launched_at === null ? null : nowIso(),
  };
}

// ---- readouts ----------------------------------------------------------------------------

interface WindowDef {
  key: string;
  base: 'launch' | 'stop' | 'completion';
  days: number;
  due_date: string;
}

/** The derived windows: after launch from the launch, after stop or completion from that day. */
function windowsOf(rec: Rec): WindowDef[] {
  if (rec.launched_at === null) return [];
  const launch = rec.launched_at.slice(0, 10);
  const defs: WindowDef[] = [30, 90].map((days) => ({
    key: `launch_${String(days)}`,
    base: 'launch',
    days,
    due_date: addDays(launch, days),
  }));
  if (rec.stopped_at !== null) {
    const stopDay = rec.stopped_at.slice(0, 10);
    for (const days of [30, 90])
      defs.push({
        key: `stop_${String(days)}`,
        base: rec.stop ? 'stop' : 'completion',
        days,
        due_date: addDays(stopDay, days),
      });
  }
  return defs;
}

function computedOf(rec: Rec): Json | null {
  const g = currentGoal(rec);
  const fx = fixtureOf(rec);
  if (!g || rec.launched_at === null || fx.current === null) return null;
  return {
    value: fx.current,
    target: g.target,
    direction: g.direction,
    met: g.direction === 'up' ? fx.current >= g.target : fx.current <= g.target,
    data_through: nowIso(),
    metric_version: g.metric_version ?? 1,
    model: fx.goalModel ?? g.model,
  };
}

function windowDto(rec: Rec, def: WindowDef): Json {
  const taken = readoutsOf(rec).get(def.key);
  const windowState: string = taken
    ? taken.kind === 'waiver'
      ? 'waived'
      : 'taken'
    : def.due_date <= todayIso()
      ? 'ready'
      : 'scheduled';
  return {
    key: def.key,
    base: def.base,
    days: def.days,
    due_date: def.due_date,
    state: windowState,
    readout_id: taken?.kind === 'human' ? taken.id : null,
    taken_at: taken?.taken_at ?? null,
    numbers: taken?.kind === 'human' ? taken.numbers : null,
    draft_verdict: taken?.kind === 'human' ? computedOf(rec) : null,
    data_through: taken?.data_through ?? null,
    waiver: taken?.waiver
      ? { at: taken.waiver.at, by: userRef(taken.waiver.by), reason: taken.waiver.reason }
      : null,
  };
}

function readoutDto(r: MeasureReadout): Json {
  return {
    id: r.id,
    author: userRef(r.author),
    kind: r.kind,
    window: r.window,
    taken_at: r.taken_at,
    text: r.text ?? null,
    numbers: r.numbers,
    data_through: r.data_through,
    draft_verdict: r.draft_verdict,
  };
}

function freeze(rec: Rec, hideRevenue: boolean): Record<string, unknown> {
  const g = currentGoal(rec);
  const fx = fixtureOf(rec);
  const now = measurement(rec);
  const secondary = now['secondary'] as { metric_key: string; version: number }[];
  const guardrails = now['guardrails'] as { metric_key: string; version: number }[];
  const pin = (m: { metric_key: string; version: number }) => ({
    metric_key: m.metric_key,
    version: m.version,
  });
  return {
    goal: goalProgress(rec, fx),
    pacing: pacingOf(rec, fx),
    funnel: funnel(rec, hideRevenue),
    views: views(rec),
    coverage: coverageDto(fx),
    spend: spendTotals(rec),
    secondary,
    guardrails,
    // The server's shape: the goal's pin, then the secondary and guardrail pins.
    metric_versions: {
      goal: g ? { metric_key: g.metric_key, version: g.metric_version ?? 1 } : null,
      secondary: secondary.map(pin),
      guardrails: guardrails.map(pin),
    },
  };
}

function readoutEvent(rec: Rec, event: 'taken' | 'waived'): void {
  commitChange(['collection:campaigns', `entity:${rec.key}`], {
    ref: rec.key,
    event_type: `campaigns.readout.${event}`,
    op: 'updated',
    version: rec.version,
  });
}

function nextReadoutId(): string {
  const n = state().nextReadout;
  state().nextReadout += 1;
  return `0198c00a-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;
}

// ---- close -------------------------------------------------------------------------------

const DECISIONS = ['scale', 'iterate', 'stop'];

async function closeWithVerdict(request: Request, rec: Rec, auth: Authed): Promise<Response> {
  {
    const raw = await jsonBody(request);
    if (raw instanceof Response) return raw;
    if (isAgent(request)) return proposed();
    const version = expectedVersion(request);
    if (version instanceof Response) return version;
    if (version !== undefined && version !== rec.version)
      return versionConflict({ version: rec.version });
    if (rec.status !== 'measuring')
      return moduleProblem(409, 'campaigns.invalid_transition', 'This action is not available now');
    if (rec.owner !== auth.user.user.id && !isAdmin(auth))
      return problem(403, 'forbidden', 'Only the owner or an admin can do this');
    const verdict = raw['verdict'];
    if (!object(verdict)) return guardFailed('verdict');
    const decision = textOr(verdict['decision'], '');
    if (!DECISIONS.includes(decision))
      return invalid('/verdict/decision', 'Pick scale, iterate or stop');
    const learn = textOr(verdict['learn'], '').trim();
    if (learn === '') return invalid('/verdict/learn', 'Write what you learned');

    const defs = windowsOf(rec);
    const records = readoutsOf(rec);
    const pending = defs.filter((d) => !records.has(d.key));
    const waive = object(verdict['waive']) ? textOr(verdict['waive']['reason'], '').trim() : '';
    if (pending.length > 0 && waive === '') return guardFailed('readouts');

    const computed = computedOf(rec);
    const override = object(verdict['override']) ? verdict['override'] : null;
    const overrideReason = override ? textOr(override['reason'], '').trim() : '';
    const given = typeof verdict['met'] === 'boolean' ? verdict['met'] : undefined;
    if (computed === null && given === undefined)
      return invalid('/verdict/met', 'A goal that cannot be measured needs met');
    const met = given ?? computed?.['met'] === true;
    const differs = computed !== null && given !== undefined && given !== computed['met'];
    if ((differs || override) && overrideReason === '')
      return moduleProblem(
        422,
        'campaigns.override_reason_required',
        'Overriding the computed result needs a reason',
      );
    const cost = object(verdict['cost_per_result']) ? verdict['cost_per_result'] : null;
    const at = nowIso();
    const by = auth.user.user.id;
    for (const d of pending)
      records.set(d.key, {
        id: nextReadoutId(),
        kind: 'waiver',
        window: d.key,
        author: by,
        taken_at: at,
        text: null,
        numbers: null,
        data_through: null,
        draft_verdict: null,
        waiver: { at, by, reason: waive },
      });
    rec.verdict = {
      met,
      decision,
      learn,
      by: userRef(by),
      at,
      computed,
      corrections: [],
      cost_per_result: cost,
      override: override
        ? { to: textOr(override['to'], decision), reason: overrideReason }
        : differs
          ? { to: decision, reason: overrideReason }
          : null,
      waiver: pending.length > 0 ? { reason: waive, windows: pending.map((d) => d.key) } : null,
    };
    rec.status = 'closed';
    rec.closed_at = at;
    touch(rec);
    commit(rec, 'closed');
    return respond(rec, auth);
  }
}

// ---- handlers ----------------------------------------------------------------------------

type Key = { key: string };

/**
 * Registered before `campaignHandlers`: `/campaigns/:key` would read `unmapped-answers` and
 * `MC-1:headline` as keys.
 */
export const measureHandlers: HttpHandler[] = [
  // The unmapped-answers queue (all campaigns; people who can write only).
  http.get('/api/v1/campaigns/unmapped-answers', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return problem(403, 'forbidden', 'You cannot read this queue');
    return json([...state().unmapped].sort((a, b) => b.last_seen.localeCompare(a.last_seen)));
  }),
  http.post('/api/v1/campaigns/unmapped-answers\\:map', async ({ request }) => {
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const answer = normalise(body['answer']);
    const campaign = textOr(body['campaign'], '');
    if (answer === '' || campaign === '')
      return invalid('/answer', 'answer and campaign are required');
    return withCampaign(request, campaign, true, ({ auth, rec }) => {
      const index = state().unmapped.findIndex((u) => u.answer === answer);
      if (index < 0) return problem(404, 'not_found', 'Answer not found');
      const made = addAlias(rec, answer, auth.user.user.id);
      if (made.status !== 201) return made;
      state().unmapped.splice(index, 1);
      record(rec, auth, 'alias_added', `Mapped an answer to [[${rec.key}]]`);
      return json(
        aliasDto(
          aliasesOf(rec).find((a) => a.answer === answer) ?? {
            answer,
            created_at: nowIso(),
            created_by: auth.user.user.id,
          },
        ),
      );
    });
  }),
  http.post('/api/v1/campaigns/unmapped-answers\\:dismiss', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return problem(403, 'forbidden', 'You cannot change this queue');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const answer = normalise(body['answer']);
    const index = state().unmapped.findIndex((u) => u.answer === answer);
    if (index < 0) return problem(404, 'not_found', 'Answer not found');
    state().unmapped.splice(index, 1);
    return noContent();
  }),

  // Measurement, funnel, pacing, headline.
  http.get<Key>('/api/v1/campaigns/:key/measurement', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => json(measurement(rec))),
  ),
  http.get<Key>('/api/v1/campaigns/:key/funnel', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => json(funnel(rec, noRevenue(request)))),
  ),
  http.get<Key>('/api/v1/campaigns/:key/pacing', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => json(pacingOf(rec, fixtureOf(rec)))),
  ),
  http.get<Key>('/api/v1/campaigns/:key\\:headline', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => json(headline(rec))),
  ),

  // Leads.
  http.get<Key>('/api/v1/campaigns/:key/leads', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => listLeads(request, rec)),
  ),
  http.post<Key>('/api/v1/campaigns/:key/leads', ({ request, params }) =>
    withCampaign(request, params.key, true, ({ auth, rec }) =>
      addLead(request, rec, noPii(request), auth.user.user.id),
    ),
  ),
  http.post<Key>('/api/v1/campaigns/:key/leads\\:retract', ({ request, params }) =>
    withCampaign(request, params.key, true, ({ rec }) => retractLead(request, rec, noPii(request))),
  ),

  // Aliases.
  http.get<Key>('/api/v1/campaigns/:key/aliases', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) => json(aliasesOf(rec).map(aliasDto))),
  ),
  http.post<Key>('/api/v1/campaigns/:key/aliases', ({ request, params }) =>
    withCampaign(request, params.key, true, async ({ auth, rec }) => {
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const made = addAlias(rec, normalise(body['answer']), auth.user.user.id);
      if (made.status === 201) record(rec, auth, 'alias_added', `Added an alias to [[${rec.key}]]`);
      return made;
    }),
  ),
  http.delete<{ key: string; answer: string }>(
    '/api/v1/campaigns/:key/aliases/:answer',
    ({ request, params }) =>
      withCampaign(request, params.key, true, ({ rec }) => {
        const list = aliasesOf(rec);
        const index = list.findIndex((a) => a.answer === normalise(params.answer));
        if (index < 0) return problem(404, 'not_found', 'Alias not found');
        list.splice(index, 1);
        return noContent();
      }),
  ),

  // Readouts.
  http.get<Key>('/api/v1/campaigns/:key/readouts', ({ request, params }) =>
    withCampaign(request, params.key, false, ({ rec }) =>
      json(windowsOf(rec).map((d) => windowDto(rec, d))),
    ),
  ),
  http.post<{ key: string; window: string }>(
    '/api/v1/campaigns/:key/readouts/:window\\:take',
    ({ request, params }) =>
      withCampaign(request, params.key, true, async ({ auth, rec }) => {
        if (isAgent(request)) return agentUnsupported();
        if (!WINDOW_KEYS.includes(params.window))
          return problem(404, 'not_found', 'Unknown readout window');
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        if (body['from_draft'] != null) return invalid('/from_draft', 'There is no draft to adopt');
        const def = windowsOf(rec).find((d) => d.key === params.window);
        if (!def) return moduleProblem(409, 'campaigns.window_not_ready', 'Not ready yet');
        const records = readoutsOf(rec);
        const existing = records.get(def.key);
        if (existing?.kind === 'human') return json(readoutDto(existing));
        if (existing)
          return moduleProblem(409, 'campaigns.invalid_transition', 'This window was waived');
        if (def.due_date > todayIso())
          return moduleProblem(409, 'campaigns.window_not_ready', 'This window is not ready yet');
        const at = nowIso();
        const made: MeasureReadout = {
          id: nextReadoutId(),
          kind: 'human',
          window: def.key,
          author: auth.user.user.id,
          taken_at: at,
          text: body['text'] ?? null,
          numbers: freeze(rec, noRevenue(request)),
          data_through: at,
          draft_verdict: computedOf(rec),
          waiver: null,
        };
        records.set(def.key, made);
        readoutEvent(rec, 'taken');
        record(
          rec,
          auth,
          'readout_taken',
          `Took the ${def.key.replace('_', ' + ')} readout of [[${rec.key}]]`,
        );
        return json(readoutDto(made));
      }),
  ),
  http.post<{ key: string; window: string }>(
    '/api/v1/campaigns/:key/readouts/:window\\:waive',
    ({ request, params }) =>
      withCampaign(request, params.key, true, async ({ auth, rec }) => {
        if (isAgent(request)) return agentUnsupported();
        if (!WINDOW_KEYS.includes(params.window))
          return problem(404, 'not_found', 'Unknown readout window');
        const body = await jsonBody(request);
        if (body instanceof Response) return body;
        const reason = textOr(body['reason'], '').trim();
        if (reason === '') return invalid('/reason', 'A reason is required');
        const def = windowsOf(rec).find((d) => d.key === params.window);
        if (!def) return moduleProblem(409, 'campaigns.window_not_ready', 'Not ready yet');
        const records = readoutsOf(rec);
        if (records.has(def.key))
          return moduleProblem(409, 'campaigns.invalid_transition', 'This window is already done');
        const at = nowIso();
        const made: MeasureReadout = {
          id: nextReadoutId(),
          kind: 'waiver',
          window: def.key,
          author: auth.user.user.id,
          taken_at: at,
          text: null,
          numbers: null,
          data_through: null,
          draft_verdict: null,
          waiver: { at, by: auth.user.user.id, reason },
        };
        records.set(def.key, made);
        readoutEvent(rec, 'waived');
        record(
          rec,
          auth,
          'readout_waived',
          `Waived the ${def.key.replace('_', ' + ')} readout of [[${rec.key}]]`,
        );
        return json(readoutDto(made));
      }),
  ),

  // Close with the verdict.
  http.post<Key>('/api/v1/campaigns/:key\\:close', ({ request, params }) =>
    withCampaign(request, params.key, true, ({ auth, rec }) =>
      closeWithVerdict(request, rec, auth),
    ),
  ),
];
