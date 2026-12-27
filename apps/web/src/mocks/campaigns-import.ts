import type { CampaignImportSummary } from '@wrapt/api-client/platform';
import { http, type HttpHandler } from 'msw';
import {
  addDays,
  canWrite,
  invalid,
  isAdmin,
  isAgent,
  json,
  mockCampaigns,
  moduleProblem,
  nowIso,
  todayIso,
  withCampaign,
} from './campaigns';
import {
  importMock,
  runId,
  type MockAdAccount,
  type MockAdObject,
  type MockAdRun,
} from './campaigns-import-fixtures';
import { authenticate, authenticateUnsafe, jsonBody, problem, roleOf, type Authed } from './http';
import { commitChange } from './realtime';

/**
 * The ad-spend import routes of CM6a and CM6d (ADR-0108), served until the screens run against the
 * backend: the accounts (list, switch on or off by an admin, resync), the ad objects (list by
 * state, map, clear, ignore, take back), the runs, the unattributed spend, the connector list and
 * the per-campaign summary. The state is in `campaigns-import-fixtures.ts`.
 *
 * Choices where the contract is silent: an account can be switched on from `off` only (an account
 * in another currency or one that needs attention answers `422` on `/status`); a switch on asks a
 * `backfill` run, a resync a `resync` run (both stay `requested`: nothing here reads a platform);
 * a mapping about a campaign emits a `change` on the campaigns collection, as the backend's
 * `campaigns.import.object_mapped` does; the overlaps of a summary are worked out from the hand
 * entries of the campaign, so "Remove the manual entry" can delete a real one. Agents get `403
 * campaigns.agent_unsupported`, as everywhere in the import.
 *
 * Registered before `campaignHandlers`: `/campaigns/import/...` would otherwise read as a key.
 */

const OBJECT_STATES = ['queue', 'all', 'unmapped', 'ambiguous', 'mapped', 'ignored'];
const DEFAULT_WINDOW_DAYS = 90;
const MAX_REASON = 500;

const agentUnsupported = (): Response =>
  moduleProblem(403, 'campaigns.agent_unsupported', 'Agents cannot do this yet');
const notAdmin = (): Response =>
  moduleProblem(403, 'campaigns.not_admin', 'Only an admin can do this');

const isDate = (value: unknown): value is string =>
  typeof value === 'string' &&
  /^\d{4}-\d{2}-\d{2}$/.test(value) &&
  new Date(`${value}T00:00:00Z`).toISOString().slice(0, 10) === value;

/** A person who may read the import: signed in, not a guest, not an agent. */
function reader(request: Request): Authed | Response {
  if (isAgent(request)) return agentUnsupported();
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'guest'
    ? problem(403, 'forbidden', 'Guests cannot read the import')
    : auth;
}

/** The same for a write (checks the CSRF token). */
function writer(request: Request): Authed | Response {
  if (isAgent(request)) return agentUnsupported();
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'guest'
    ? problem(403, 'forbidden', 'Guests cannot change the import')
    : auth;
}

const findAccount = (id: string): MockAdAccount | undefined =>
  importMock.accounts.find((a) => a.id === id);
const findObject = (id: string): MockAdObject | undefined =>
  importMock.objects.find((o) => o.id === id);

function requestRun(account: MockAdAccount, kind: string, from: string, to: string): MockAdRun {
  const n = importMock.nextRun;
  importMock.nextRun += 1;
  const run: MockAdRun = {
    id: runId(n),
    account_id: account.id,
    kind,
    status: 'requested',
    window_from: from,
    window_to: to,
    requested_at: nowIso(),
    started_at: null,
    finished_at: null,
    days_read: 0,
    days_changed: 0,
    entries_written: 0,
    error_code: null,
  };
  importMock.runs.unshift(run);
  return run;
}

// ---- accounts ------------------------------------------------------------------------------

async function patchAccount(request: Request, id: string): Promise<Response> {
  const auth = writer(request);
  if (auth instanceof Response) return auth;
  if (!isAdmin(auth)) return notAdmin();
  const account = findAccount(id);
  if (!account) return problem(404, 'not_found', 'Ad account not found');
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  const status = body['status'] ?? null;
  const given = body['backfill_from'] ?? null;
  if (status !== null && status !== 'on' && status !== 'off')
    return invalid('/status', 'status is on or off');
  if (given !== null && !isDate(given)) return invalid('/backfill_from', 'backfill_from is a day');
  const from = isDate(given) ? given : null;
  if (status === null && from === null) return invalid('/status', 'Say what to change');
  if (status === 'on' && account.status !== 'active') {
    if (account.status === 'blocked_currency')
      return invalid('/status', 'This account is billed in another currency than the company');
    if (account.status !== 'off')
      return invalid('/status', 'This account needs attention before it can be switched on');
    account.status = 'active';
    account.status_detail = '';
    requestRun(
      account,
      'backfill',
      from ?? addDays(todayIso(), -DEFAULT_WINDOW_DAYS),
      addDays(todayIso(), -1),
    );
  } else if (status === 'off' && account.status === 'active') {
    account.status = 'off';
  }
  if (from !== null) account.backfill_from = from;
  return json(account);
}

async function resyncAccount(request: Request, id: string): Promise<Response> {
  const auth = writer(request);
  if (auth instanceof Response) return auth;
  if (!isAdmin(auth)) return notAdmin();
  const account = findAccount(id);
  if (!account) return problem(404, 'not_found', 'Ad account not found');
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  const fromGiven = body['from'] ?? null;
  const toGiven = body['to'] ?? null;
  if (fromGiven !== null && !isDate(fromGiven)) return invalid('/from', 'from is a day');
  if (toGiven !== null && !isDate(toGiven)) return invalid('/to', 'to is a day');
  if (account.status !== 'active') return invalid('/account', 'Only an active account is read');
  const end = isDate(toGiven) ? toGiven : addDays(todayIso(), -1);
  const start = isDate(fromGiven) ? fromGiven : addDays(end, 1 - DEFAULT_WINDOW_DAYS);
  if (start > end) return invalid('/from', 'The window ends before it starts');
  return json(requestRun(account, 'resync', start, end), 202);
}

// ---- objects -------------------------------------------------------------------------------

/** The object as the REST shows it: the campaign only while it is mapped. */
const objectDto = (o: MockAdObject): MockAdObject => ({
  ...o,
  campaign: o.state === 'mapped' ? (o.campaign ?? null) : null,
});

const inState = (o: MockAdObject, state: string): boolean =>
  state === 'all' ||
  (state === 'queue' ? o.state === 'unmapped' || o.state === 'ambiguous' : o.state === state);

function listObjects(request: Request): Response {
  const auth = reader(request);
  if (auth instanceof Response) return auth;
  const state = new URL(request.url).searchParams.get('state') ?? 'queue';
  if (!OBJECT_STATES.includes(state)) return invalid('/state', 'Unknown state');
  const items = importMock.objects
    .filter((o) => inState(o, state))
    .sort((a, b) => (b.spend_30d?.amount_minor ?? 0) - (a.spend_30d?.amount_minor ?? 0))
    .map(objectDto);
  return json({ items, truncated: false });
}

/** A change on the campaigns collection about the campaign an object moved to or from. */
function emitMapped(key: string | null | undefined): void {
  const rec = key === null || key === undefined ? undefined : mockCampaigns.items.get(key);
  if (!rec) return;
  commitChange(['collection:campaigns', `entity:${rec.key}`], {
    ref: rec.key,
    event_type: 'campaigns.import.object_mapped',
    op: 'updated',
    version: rec.version,
  });
}

async function patchObject(request: Request, id: string): Promise<Response> {
  const auth = writer(request);
  if (auth instanceof Response) return auth;
  const target = findObject(id);
  if (!target) return problem(404, 'not_found', 'Ad object not found');
  const body = await jsonBody(request);
  if (body instanceof Response) return body;
  const ignored = body['ignored'];
  const mapping = body['campaign'] !== undefined;
  const ignoring = typeof ignored === 'boolean';
  if (mapping === ignoring) return invalid('/campaign', 'Send exactly one of campaign or ignored');
  const before = target.campaign;
  if (ignoring) {
    if (ignored) {
      const given = body['ignore_reason'];
      const reason = typeof given === 'string' ? given.trim() : '';
      if (reason === '') return invalid('/ignore_reason', 'Say why it is ignored');
      if (reason.length > MAX_REASON) return invalid('/ignore_reason', 'At most 500 characters');
      Object.assign(target, { state: 'ignored', ignore_reason: reason, campaign: null, how: null });
    } else {
      Object.assign(target, { state: 'unmapped', ignore_reason: null });
    }
  } else if (body['campaign'] === null) {
    Object.assign(target, { state: 'unmapped', campaign: null, how: null, suggestion: null });
  } else {
    const named = body['campaign'];
    const key = typeof named === 'string' ? named.trim().toUpperCase() : '';
    const rec = mockCampaigns.items.get(key);
    if (!rec) return problem(404, 'not_found', 'Campaign not found');
    if (rec.status === 'closed')
      return moduleProblem(409, 'campaigns.closed', 'This campaign is closed and read-only');
    if (!canWrite(rec, auth)) return problem(403, 'forbidden', 'You cannot change this campaign');
    Object.assign(target, {
      state: 'mapped',
      campaign: rec.key,
      how: 'manual',
      ignore_reason: null,
      suggestion: null,
    });
  }
  if (mapping) {
    emitMapped(before);
    emitMapped(target.campaign);
  }
  return json(objectDto(target));
}

// ---- the campaign summary ------------------------------------------------------------------

/**
 * The summary of a campaign: the fixed sources and reach, and the overlaps worked out from the
 * hand entries (a channel that names the platform, on a day the platform was imported).
 */
function summaryOf(key: string): CampaignImportSummary {
  const held = importMock.summaries.get(key);
  const rec = mockCampaigns.items.get(key);
  if (!held || !rec) return { sources: [], reach: [], overlaps: [] };
  const overlaps = held.sources.flatMap((source) => {
    const first = source.first_day ?? null;
    const through = source.imported_through ?? null;
    if (first === null || through === null) return [];
    return rec.spend
      .filter(
        (s) =>
          (s.channel ?? '').toLowerCase().includes(source.platform) &&
          s.date >= first &&
          s.date <= through,
      )
      .map((s) => ({
        entry_id: s.id,
        amount: s.amount,
        channel: s.channel ?? '',
        date: s.date,
        platform: source.platform,
      }));
  });
  return { ...held, overlaps };
}

// ---- handlers ------------------------------------------------------------------------------

/**
 * A browser-only switch for the visual specs: `localStorage['wrapt.mock.adImport']` is `none`
 * (no ad connector installed) or `connect` (one installed, not connected). Anything else, and
 * every unit test, serves the connected fixtures.
 */
function scenario(): string | null {
  try {
    return localStorage.getItem('wrapt.mock.adImport');
  } catch {
    return null;
  }
}

export const campaignImportHandlers: HttpHandler[] = [
  http.get('/api/v1/campaigns/import/accounts', ({ request }) => {
    const auth = reader(request);
    if (auth instanceof Response) return auth;
    return json({ items: scenario() === null ? importMock.accounts : [] });
  }),
  http.patch<{ id: string }>('/api/v1/campaigns/import/accounts/:id', ({ request, params }) =>
    patchAccount(request, params.id),
  ),
  http.post<{ id: string }>(
    '/api/v1/campaigns/import/accounts/:id\\:resync',
    ({ request, params }) => resyncAccount(request, params.id),
  ),
  http.get('/api/v1/campaigns/import/connectors', ({ request }) => {
    const auth = reader(request);
    if (auth instanceof Response) return auth;
    const mode = scenario();
    if (mode === null) return json({ items: importMock.connectors });
    return json({
      items: importMock.connectors.map((c, i) => ({
        ...c,
        installed: mode === 'connect' && i === 0,
        connected: false,
      })),
    });
  }),
  http.get('/api/v1/campaigns/import/objects', ({ request }) => listObjects(request)),
  http.patch<{ id: string }>('/api/v1/campaigns/import/objects/:id', ({ request, params }) =>
    patchObject(request, params.id),
  ),
  http.get('/api/v1/campaigns/import/runs', ({ request }) => {
    const auth = reader(request);
    if (auth instanceof Response) return auth;
    const account = new URL(request.url).searchParams.get('account');
    const items = importMock.runs.filter((r) => account === null || r.account_id === account);
    return json({ items, truncated: false });
  }),
  http.get('/api/v1/campaigns/import/unattributed', ({ request }) => {
    const auth = reader(request);
    if (auth instanceof Response) return auth;
    return json({ items: scenario() === null ? importMock.unattributed : [] });
  }),
  http.get<{ key: string }>('/api/v1/campaigns/:key/import', ({ request, params }) => {
    if (isAgent(request)) return agentUnsupported();
    return withCampaign(request, params.key, false, ({ rec }) => json(summaryOf(rec.key)));
  }),
];
