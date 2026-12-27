import type {
  AddMachineChoice,
  AddMachineOption,
  DestroyMode,
  ProfileWork,
  RunnerHelmToken,
  RunnerJoin,
  RunnerPairing,
  RunnerServer,
  RunnerServerConnection,
  RunnerServerList,
  RunnerServerOptions,
  ServerDestroyCheck,
} from '@wrapt/api-client/platform';
import type { ProblemDocument } from '@wrapt/api-client/query';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  idempotencyStore,
  object,
  problem,
  roleOf,
  type Authed,
} from './http';
import { cloudRunner, mockRunners, pairedRunner } from './runners';
import {
  BURST_PROFILE_SEEDS,
  DO_REGIONS,
  DO_SIZES,
  burstServers,
  ORG_CONNECTION_ID,
  OWN_CONNECTION_ID,
  REFUSED_MESSAGE,
  REFUSED_SIZE,
  SERVER_CLOCK,
  SERVER_FINGERPRINT,
  helmLine,
  laptopHelmLine,
  type StoredServer,
} from './runner-servers-fixtures';
import { mockState } from './state';

/*
 * The cloud runner API (mockup `cloud-runners.js`): `GET/POST /admin/runner-servers`, `GET
 * /admin/runner-servers/options`, `.../digitalocean/choices`, `GET .../{id}`, `.../{id}/destroy-check`,
 * `:purge`, `:destroy`, and `POST /admin/runner-pairing-tokens:helm`. The servers live on
 * `mockRunners.servers`, so `resetMockRunners()` restores them. A server created through the mock
 * moves one state on with each `GET` of it: `requested`, `creating`, `running`, then `running`
 * with a pending pairing (and a new, disabled runner profile of its name). Test toggles live on
 * `mockRunners`: `cloudAvailability` and `cloudError`. A guard registered before the runners
 * handlers refuses `:unpair` for a runner whose server still holds work.
 */

/** The label of the company's DigitalOcean account (the mockup's `CR_ACC.org`). */
const ORG_LABEL = 'Example Team (ops@example.com)';
const NAME = /^[a-z][a-z0-9-]{0,39}$/;
const NOT_SET_UP: Record<string, string> = {
  digitalocean: 'Not set up on this server: the server’s operator adds a DigitalOcean app.',
  aws: 'Not set up on this server: the server’s operator adds an AWS template.',
  kubernetes: 'Not set up on this server: the server’s operator adds a runner image.',
};
const NEEDS_ADDRESS = 'Needs Wrapt on a server with its own address.';
/** What a laptop Wrapt says when the link or the AWS installer copy is not set (`installer_missing`). */
const LAPTOP_NOT_SET_UP: Record<string, string> = {
  digitalocean: 'Not set up on this computer: the operator still has to set seat_key.',
  aws: 'Not set up on this computer: the operator still has to set aws_installer_url.',
  kubernetes: 'Not set up on this computer: the operator still has to set seat_key.',
};
/** The port Wrapt dials on a server made from a laptop. */
const LINK_PORT = 8097;
const JOIN_EXPIRES = '2026-12-04T10:00:00.000Z';
const ADDRESS_RULE = 'Use the server’s host name or IP address, with a port when it is not 8097.';
const TOKEN_USED = 'This server’s one-time token was used or has expired. Create the server again.';
const HOST = /^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$/;
const NEEDS_SIGN_IN = 'Sign in again to change a server.';
const FAILED = 'DigitalOcean did not create the server.';

const store = idempotencyStore();
/** The first id after the fixtures; a server and its pairing take one each. */
const idOf = (n: number): string => `019b0000-0000-7000-8000-${String(n).padStart(12, '0')}`;
const nextId = (): number => {
  mockRunners.serverSeq += 1;
  return mockRunners.serverSeq;
};

const reason = (value: string) => ({ reason: value }) as unknown as Partial<ProblemDocument>;
const forbidden = () => problem(403, 'forbidden', 'This request was refused');
const notFound = () => problem(404, 'not_found', 'Server not found');
const stepUp = () =>
  problem(403, 'step_up_required', 'Confirm it is you', { detail: NEEDS_SIGN_IN });
const invalid = (pointer: string, message: string) =>
  problem(422, 'validation_failed', 'Invalid request', {
    detail: message,
    errors: [{ pointer, code: 'invalid_value', message }],
  });
/** A refusal with a stable `reason`, as the server's `ThreadsError` codes arrive. */
const refusal = (status: number, code: string, why: string, detail: string) =>
  problem(status, code, 'This cannot be done now', { detail, ...reason(why) });

function adminOnly(auth: Authed | Response): Authed | Response {
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? auth : forbidden();
}

async function body(request: Request): Promise<unknown> {
  const text = await request.text();
  if (text === '') return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return Symbol.for('invalid-json');
  }
}

/**
 * A write: session and CSRF, administrators only, the log (`mockRunners.writes`), and the
 * `Idempotency-Key` replay. An answer that must not be stored (`Cache-Control: no-store`: the AWS
 * link, the Helm token) is not kept for a replay.
 */
async function write(
  request: Request,
  run: (input: Record<string, unknown>, auth: Authed) => Response,
): Promise<Response> {
  const auth = adminOnly(authenticateUnsafe(request));
  if (auth instanceof Response) return auth;
  const raw = await body(request);
  mockRunners.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    body: typeof raw === 'symbol' ? undefined : raw,
  });
  if (typeof raw === 'symbol' || (raw !== undefined && !object(raw)))
    return invalid('', 'The body must be a JSON object.');
  const input = raw ?? {};
  const user = auth.session.userId;
  const release = await store.lock(request, user);
  try {
    const replay = store.replay(request, user, input);
    if (replay) return replay;
    const response = run(input, auth);
    return response.ok && response.headers.get('Cache-Control') !== 'no-store'
      ? store.remember(request, user, input, response)
      : response;
  } finally {
    release();
  }
}

const read = (): Authed | Response => adminOnly(authenticate());
const NO_STORE = { 'Cache-Control': 'no-store' };

/**
 * Adds the temporary runners of the mockup (`burst-runners.js`): six servers and the runner
 * profiles five of them serve. Not part of the default world: a screen test or a story that wants
 * them calls this after the mock is reset (`resetMockRunners()` takes them away again).
 */
export function addBurstFixtures(): void {
  mockRunners.servers.push(...burstServers());
  for (const seed of BURST_PROFILE_SEEDS) mockRunners.runners.push(cloudRunner(seed));
}

const live = (s: StoredServer): boolean =>
  s.view.state !== 'destroyed' && s.view.state !== 'released';
const find = (id: string): StoredServer | undefined =>
  mockRunners.servers.find((s) => s.view.id === id);

/** The answer for a server: its pairing follows the pairing the mock holds for it. */
function viewOf(s: StoredServer): RunnerServer {
  const pairing =
    s.pairingId === null ? undefined : mockRunners.pairings.find((p) => p.id === s.pairingId);
  const join = s.view.join ? mockRunners.joins.get(s.view.join.token_id) : undefined;
  const view = join ? { ...s.view, join } : s.view;
  return pairing
    ? { ...view, pairing: { state: pairing.state, fingerprint: pairing.fingerprint } }
    : view;
}

/** A new join for a one-time token: nothing dialled yet (`waiting`, no address). */
function newJoin(): RunnerJoin {
  const join: RunnerJoin = {
    token_id: idOf(nextId()),
    state: 'waiting',
    expires_at: JOIN_EXPIRES,
  };
  mockRunners.joins.set(join.token_id, join);
  return join;
}

/** `host` or `host:port` as the server keeps it: the port is 8097 when none is typed. */
function cleanAddress(raw: string): string | null {
  const typed = raw.trim();
  const at = typed.lastIndexOf(':');
  const host = at < 0 ? typed : typed.slice(0, at);
  const port = at < 0 ? String(LINK_PORT) : typed.slice(at + 1);
  if (!HOST.test(host) || !/^\d{1,5}$/.test(port)) return null;
  return `${host}:${port}`;
}

/** The person's own DigitalOcean account, as the signed-in mock person has it. */
function ownLabel(auth: Authed): string {
  return `${auth.user.user.display_name} (${auth.user.user.email})`;
}

function connectionOf(id: string, auth: Authed): RunnerServerConnection | null {
  if (id === ORG_CONNECTION_ID) return { scope: 'org', label: ORG_LABEL };
  if (id === OWN_CONNECTION_ID)
    return { scope: 'user', owner_name: auth.user.user.display_name, label: ownLabel(auth) };
  return null;
}

/**
 * A server made from a computer with no stable address (a firewall, or a join) whose dial the
 * laptop captures hold (`joinDial`, but not `joined`): Wrapt never gets through, so it never
 * pairs.
 */
const dialHeld = (view: RunnerServer): boolean =>
  mockRunners.joinDial !== null &&
  mockRunners.joinDial !== 'joined' &&
  (view.firewall_port != null || view.join != null);

/** One step of a created server's life; a pending pairing (and a new runner) on the third. */
function advance(s: StoredServer): void {
  if (!s.advances) return;
  const view = s.view;
  if (view.state === 'requested') {
    if (s.willFail) {
      s.view = { ...view, state: 'failed', error: FAILED };
      return;
    }
    const address = view.provider === 'aws' ? '198.51.100' : '203.0.113';
    s.view = { ...view, state: 'creating', public_ipv4: `${address}.${String(40 + s.steps)}` };
  } else if (view.state === 'creating') {
    s.view = { ...view, state: 'running' };
  } else if (view.state === 'running' && s.pairingId === null && !dialHeld(view)) {
    const name = view.name;
    const id = idOf(nextId());
    const address = view.public_ipv4 ?? '203.0.113.40';
    const pairing: RunnerPairing = {
      id,
      state: 'pending',
      method: 'token',
      profile: name,
      adopting: false,
      fingerprint: SERVER_FINGERPRINT,
      hostname: name,
      address,
      kind: 'docker',
      backend_identity: `docker:daemon-${name}`,
      created_at: SERVER_CLOCK,
      created_by: MOCK_USERS[0]?.user.id ?? null,
      confirmed_at: null,
      confirmed_by: null,
    };
    mockRunners.pairings.unshift(pairing);
    // A laptop capture may have listed the runner at the create already (`joinDial` `joined`).
    if (!mockRunners.runners.some((r) => r.name === name))
      mockRunners.runners.push(pairedRunner(name, address, SERVER_CLOCK));
    // The claim of the server's own token makes its profile the first member (plan D7).
    s.view = { ...view, profiles: [name] };
    s.work.push({ name, remaining: [], hidden: [] });
    s.pairingId = id;
  }
  s.steps += 1;
}

/** What a server's runners still hold, `purging` work included; allowed once nothing is left. */
function checkOf(s: StoredServer): ServerDestroyCheck {
  const purgeable = s.work
    .flatMap((w) => w.remaining)
    .filter((r) => r.kind === 'kept')
    .reduce((n, r) => n + r.holds.filter((h) => h === 'workspace' || h === 'snapshot').length, 0);
  return {
    allowed: s.work.every((w) => w.remaining.length === 0 && w.hidden.length === 0),
    purgeable,
    profiles: structuredClone(s.work),
  };
}

const heldBy = (s: StoredServer, profile: string): ProfileWork | undefined =>
  s.work.find((w) => w.name === profile && (w.remaining.length > 0 || w.hidden.length > 0));

function destroyDetail(check: ServerDestroyCheck): string {
  const threads = new Set(check.profiles.flatMap((p) => p.remaining.map((r) => r.thread))).size;
  const hidden = check.profiles.reduce((n, p) => n + p.hidden.reduce((m, h) => m + h.count, 0), 0);
  const total = threads + hidden;
  return `${String(total)} ${total === 1 ? 'thread still holds' : 'threads still hold'} work on this server.`;
}

/** The profile a destroy retires: unpaired for good, its pending pairings cancelled. */
function retire(name: string): void {
  const runner = mockRunners.runners.find((r) => r.name === name);
  if (runner) {
    runner.retired_at = SERVER_CLOCK;
    runner.enabled = false;
    runner.draining_since = null;
    runner.health = 'offline';
    runner.running = 0;
    runner.version += 1;
    runner.updated_at = SERVER_CLOCK;
  }
  for (const p of mockRunners.pairings)
    if (p.profile === name && p.state === 'pending') p.state = 'cancelled';
}

function optionsFor(): RunnerServerOptions {
  const mode = mockRunners.cloudAvailability;
  const choice = (id: AddMachineChoice): AddMachineOption => {
    if (id === 'machine') return { choice: id, available: true };
    const laptop = mode === 'no_address' || mode === 'no_address_not_set_up';
    if (laptop && id === 'other_provider')
      return { choice: id, available: false, code: 'stable_address_needed', reason: NEEDS_ADDRESS };
    if (mode === 'no_address_not_set_up') {
      const unset = LAPTOP_NOT_SET_UP[id];
      if (unset !== undefined)
        return { choice: id, available: false, code: 'installer_missing', reason: unset };
    }
    const text = NOT_SET_UP[id];
    if (mode === 'not_set_up' && text !== undefined)
      return { choice: id, available: false, code: 'not_set_up', reason: text };
    return { choice: id, available: true };
  };
  return {
    choices: (['machine', 'digitalocean', 'aws', 'other_provider', 'kubernetes'] as const).map(
      choice,
    ),
    stable_address: mode !== 'no_address' && mode !== 'no_address_not_set_up',
  };
}

/** `POST /admin/runner-servers`: the availability, then the name, the account, the provider's answer. */
function create(input: Record<string, unknown>, auth: Authed): Response {
  if (mockState.stepUpRequired) return stepUp();
  const provider = input['provider'] === 'aws' ? 'aws' : 'digitalocean';
  const mode = mockRunners.cloudAvailability;
  const laptop = mode === 'no_address' || mode === 'no_address_not_set_up';
  if (mode === 'no_address_not_set_up')
    return refusal(503, 'unavailable', 'installer_missing', LAPTOP_NOT_SET_UP[provider] ?? '');
  if (mode === 'not_set_up')
    return refusal(503, 'unavailable', 'cloud_unavailable', NOT_SET_UP[provider] ?? '');
  const name = typeof input['name'] === 'string' ? input['name'] : '';
  if (!NAME.test(name))
    return invalid(
      '/name',
      'Use lowercase letters, digits and dashes, starting with a letter (up to 40).',
    );
  const region = typeof input['region'] === 'string' ? input['region'] : '';
  if (region === '') return invalid('/region', 'Choose one of the regions offered.');
  const connectionId = typeof input['connection'] === 'string' ? input['connection'] : '';
  let size = '';
  let hourly: number | null = null;
  let connection: RunnerServerConnection | null = null;
  if (provider === 'aws') {
    size = typeof input['instance_type'] === 'string' ? input['instance_type'] : '';
    if (size === '') return invalid('/instance_type', 'Choose an instance type.');
    hourly = 0.083;
  } else {
    if (connectionId === '')
      return invalid('/connection', 'Choose the DigitalOcean account to use.');
    connection = connectionOf(connectionId, auth);
    if (connection === null)
      return refusal(409, 'conflict', 'cloud_connection_missing', 'That account is not connected.');
    size = typeof input['size'] === 'string' ? input['size'] : '';
    const known = DO_SIZES.find((s) => s.slug === size);
    if (!known) return invalid('/size', 'Choose one of the sizes offered.');
    hourly = known.price_hourly;
  }
  const taken =
    mockRunners.runners.some((r) => r.name === name) ||
    mockRunners.servers.some(
      (s) =>
        live(s) &&
        s.view.state !== 'failed' &&
        (s.view.name === name || s.view.profiles.includes(name)),
    );
  if (taken)
    return problem(409, 'conflict', 'This cannot be done now', { detail: 'That name is in use.' });
  if (provider === 'digitalocean') {
    const error = mockRunners.cloudError;
    if (error === 'reauth')
      return refusal(
        409,
        'conflict',
        'cloud_reauth_needed',
        'DigitalOcean no longer accepts this account.',
      );
    if (error === 'rate_limited')
      return refusal(
        429,
        'rate_limited',
        'cloud_rate_limited',
        'DigitalOcean says there were too many requests.',
      );
    if (error === 'unreachable')
      return refusal(
        502,
        'bad_gateway',
        'cloud_unreachable',
        'Wrapt could not reach DigitalOcean.',
      );
    if (size === REFUSED_SIZE.size && region === REFUSED_SIZE.region)
      return refusal(422, 'validation_failed', 'cloud_refused', REFUSED_MESSAGE);
  }
  const id = idOf(nextId());
  // A temporary runner (OV5c): marked, with the usage it starts with.
  const burst = input['burst'] === true;
  const view: RunnerServer = {
    id,
    name,
    provider,
    region,
    size,
    price_hourly: hourly,
    state: 'requested',
    connection,
    pairing: null,
    // No member until its machine pairs: the profile joins with the claim (`advance`).
    profiles: [],
    created_at: SERVER_CLOCK,
    created_by: auth.user.user.display_name,
    // Made from a laptop: DigitalOcean's firewall opens one port; an AWS server waits for an address.
    ...(laptop && provider === 'digitalocean' ? { firewall_port: LINK_PORT } : {}),
    ...(laptop && provider === 'aws' ? { join: newJoin() } : {}),
    ...(burst
      ? {
          burst: true,
          usage: {
            as_of: SERVER_CLOCK,
            cost_so_far: 0,
            cost_state: 'growing' as const,
            price_hourly: hourly,
          },
        }
      : {}),
    ...(provider === 'aws'
      ? {
          stack_url: `https://console.aws.example/cloudformation/home?region=${region}#/stacks?filteringText=wrapt-server-${name}`,
        }
      : {}),
  };
  mockRunners.servers.push({
    view,
    work: [],
    advances: true,
    steps: 0,
    pairingId: null,
    willFail: provider === 'digitalocean' && mockRunners.cloudError === 'failed',
  });
  // The laptop fingerprint capture: the runner is in the list the create refreshes, as a real
  // Wrapt's change event would bring it, so the fingerprint step finds it.
  if (laptop && provider === 'digitalocean' && mockRunners.joinDial === 'joined')
    mockRunners.runners.push(pairedRunner(name, '203.0.113.40', SERVER_CLOCK));
  if (provider === 'aws') {
    // The link holds the one-time token: shown in this answer only, never stored.
    const aws_link = `https://console.aws.example/cloudformation/home?region=${region}#/stacks/quickcreate?stackName=wrapt-server-${name}&param_InstanceType=${size}&param_RunnerName=${name}&param_PairingToken=wrpt_pair_Qa7Nw3KxLm5Rt2Vz`;
    return HttpResponse.json({ ...view, aws_link }, { status: 201, headers: NO_STORE });
  }
  return HttpResponse.json(view, { status: 202 });
}

/** `:destroy`: the server's own order of refusals, then retire every runner it serves. */
function destroy(s: StoredServer, input: Record<string, unknown>, auth: Authed): Response {
  if (mockState.stepUpRequired) return stepUp();
  const mode = input['mode'];
  if (mode !== 'provider' && mode !== 'manual')
    return invalid('/mode', 'Choose who deletes the server.');
  const chosen: DestroyMode = mode;
  if (!live(s)) return HttpResponse.json(viewOf(s));
  const { provider, state } = s.view;
  // Wrapt is already deleting it: asking the provider again changes nothing; "I will delete it
  // myself" gives the server up (released).
  if (state === 'destroying' && chosen === 'provider') return HttpResponse.json(viewOf(s));
  if (state === 'requested' && provider === 'digitalocean')
    return refusal(409, 'conflict', 'server_state', 'The server is still being requested.');
  if (provider === 'aws' && chosen === 'provider')
    return invalid(
      '/mode',
      'A server at AWS is deleted in AWS: choose that you will delete it yourself.',
    );
  const owner = s.view.connection;
  if (
    provider === 'digitalocean' &&
    chosen === 'provider' &&
    owner?.scope === 'user' &&
    owner.owner_name !== auth.user.user.display_name
  )
    return refusal(
      403,
      'forbidden',
      'cloud_connection_not_yours',
      'That DigitalOcean account belongs to someone else.',
    );
  const check = checkOf(s);
  if (!check.allowed)
    return problem(409, 'conflict', 'This cannot be done now', {
      detail: destroyDetail(check),
      ...reason('server_in_use'),
      ...({ check } as unknown as Partial<ProblemDocument>),
    });
  s.view = {
    ...s.view,
    state: chosen === 'provider' ? 'destroyed' : 'released',
    destroyed_at: SERVER_CLOCK,
    destroyed_by: auth.user.user.display_name,
  };
  for (const name of s.view.profiles) retire(name);
  return HttpResponse.json(viewOf(s));
}

export const runnerServerHandlers: HttpHandler[] = [
  // Before the runners handlers: a runner whose server still holds work cannot be unpaired. Any
  // other case falls through to the runner mock (which also asks for a recent sign-in first).
  http.post('/api/v1/admin/runners/:name\\:unpair', ({ params, request }) => {
    if (mockState.stepUpRequired) return undefined;
    const auth = adminOnly(authenticateUnsafe(request));
    if (auth instanceof Response) return undefined;
    const name = decodeURIComponent(String(params['name']));
    const runner = mockRunners.runners.find((r) => r.name === name);
    if (!runner || runner.retired_at !== null) return undefined;
    const holder = mockRunners.servers.find((s) => live(s) && heldBy(s, name));
    return holder
      ? refusal(
          409,
          'conflict',
          'server_in_use',
          'This runner’s server still holds work. Purge it or end the threads first.',
        )
      : undefined;
  }),

  http.get('/api/v1/admin/runner-servers/options', () => {
    const auth = read();
    if (auth instanceof Response) return auth;
    const options = optionsFor();
    const out: RunnerServerOptions =
      mockRunners.cloudAvailability === 'not_set_up' ||
      mockRunners.cloudAvailability === 'no_address_not_set_up'
        ? options
        : {
            ...options,
            digitalocean: {
              connections: [
                { id: ORG_CONNECTION_ID, label: ORG_LABEL, scope: 'org', state: 'active' },
                { id: OWN_CONNECTION_ID, label: ownLabel(auth), scope: 'user', state: 'active' },
              ],
            },
          };
    return HttpResponse.json(out, { headers: NO_STORE });
  }),

  http.get('/api/v1/admin/runner-servers/digitalocean/choices', ({ request }) => {
    const auth = read();
    if (auth instanceof Response) return auth;
    const connection = new URL(request.url).searchParams.get('connection') ?? '';
    if (connectionOf(connection, auth) === null)
      return refusal(409, 'conflict', 'cloud_connection_missing', 'That account is not connected.');
    if (mockRunners.cloudError === 'reauth')
      return refusal(
        409,
        'conflict',
        'cloud_reauth_needed',
        'DigitalOcean no longer accepts this account.',
      );
    return HttpResponse.json({ regions: DO_REGIONS, sizes: DO_SIZES }, { headers: NO_STORE });
  }),

  http.get('/api/v1/admin/runner-servers', () => {
    const auth = read();
    if (auth instanceof Response) return auth;
    const all = mockRunners.servers;
    const out: RunnerServerList = {
      servers: [...all.filter(live), ...all.filter((s) => !live(s))].map(viewOf),
    };
    return HttpResponse.json(out, { headers: NO_STORE });
  }),

  http.post('/api/v1/admin/runner-servers', ({ request }) => write(request, create)),

  http.get('/api/v1/admin/runner-servers/:id', ({ params }) => {
    const auth = read();
    if (auth instanceof Response) return auth;
    const found = find(String(params['id']));
    if (!found) return notFound();
    advance(found);
    return HttpResponse.json(viewOf(found), { headers: NO_STORE });
  }),

  http.get('/api/v1/admin/runner-servers/:id/destroy-check', ({ params }) => {
    const auth = read();
    if (auth instanceof Response) return auth;
    const found = find(String(params['id']));
    if (!found) return notFound();
    // A server whose destroy dialog is open stops moving, so the dialog (and its capture) never
    // changes under the person; the real server keeps its own pace.
    found.advances = false;
    // The check settles a purge: what was being released is gone by the next one.
    for (const w of found.work) w.remaining = w.remaining.filter((r) => r.kind !== 'purging');
    return HttpResponse.json(checkOf(found), { headers: NO_STORE });
  }),

  http.post('/api/v1/admin/runner-servers/:id\\:purge', ({ params, request }) =>
    write(request, () => {
      if (mockState.stepUpRequired) return stepUp();
      const found = find(String(params['id']));
      if (!found) return notFound();
      for (const w of found.work)
        for (const r of w.remaining) if (r.kind === 'kept') r.kind = 'purging';
      return HttpResponse.json(checkOf(found));
    }),
  ),

  http.post('/api/v1/admin/runner-servers/:id\\:destroy', ({ params, request }) =>
    write(request, (input, auth) => {
      const found = find(String(params['id']));
      return found ? destroy(found, input, auth) : notFound();
    }),
  ),

  http.get('/api/v1/admin/runner-pairing-tokens/:id/join', ({ params }) => {
    const auth = read();
    if (auth instanceof Response) return auth;
    const join = mockRunners.joins.get(String(params['id']));
    return join ? HttpResponse.json(join, { headers: NO_STORE }) : notFound();
  }),

  http.post('/api/v1/admin/runner-pairing-tokens/:id\\:address', ({ params, request }) =>
    write(request, (input) => {
      if (mockState.stepUpRequired) return stepUp();
      const join = mockRunners.joins.get(String(params['id']));
      if (!join) return notFound();
      if (join.state === 'expired' || join.state === 'joined')
        return problem(409, 'conflict', 'This cannot be done now', { detail: TOKEN_USED });
      const given = input['address'];
      const address = typeof given === 'string' ? cleanAddress(given) : null;
      if (address === null) return invalid('/address', ADDRESS_RULE);
      const next: RunnerJoin = { ...join, address, state: 'waiting', changed_at: SERVER_CLOCK };
      // The answer says nothing is dialled yet; a held dial (`joinDial`) is what the next read says.
      const dial = mockRunners.joinDial;
      mockRunners.joins.set(next.token_id, dial === null ? next : { ...next, state: dial });
      return HttpResponse.json(next);
    }),
  ),

  http.post('/api/v1/admin/runner-pairing-tokens\\:helm', ({ request }) =>
    write(request, (input) => {
      if (mockState.stepUpRequired) return stepUp();
      const given = input['name'];
      if (given !== undefined && given !== null && (typeof given !== 'string' || !NAME.test(given)))
        return invalid(
          '/name',
          'Use lowercase letters, digits and dashes, starting with a letter (up to 40).',
        );
      const token = 'wrpt_pair_Hm4Qz8TnVx2Lc7Ws';
      const name = typeof given === 'string' ? given : 'k8s-build';
      const laptop =
        mockRunners.cloudAvailability === 'no_address' ||
        mockRunners.cloudAvailability === 'no_address_not_set_up';
      const out: RunnerHelmToken = {
        token,
        expires_at: JOIN_EXPIRES,
        helm_command: laptop ? laptopHelmLine(name) : helmLine(name),
        ...(laptop ? { id: newJoin().token_id } : {}),
      };
      return HttpResponse.json(out, { status: 201, headers: NO_STORE });
    }),
  ),
];
