import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { GMAIL_SEND_SCOPE } from '@wrapt/api-client/platform';
import { MOCK_USERS } from './fixtures';
import { authenticate, authenticateUnsafe, jsonBody, object, problem, roleOf } from './http';

type Json<P extends keyof Paths, M extends 'get' | 'post'> =
  Paths[P] extends Record<M, { responses: { 200: { content: { 'application/json': infer R } } } }>
    ? R
    : never;
type Connection = Json<'/api/v1/integrations/connections:connect', 'post'>;
type Catalog = Json<'/api/v1/integrations/catalog', 'get'>;

const noStore = { 'Cache-Control': 'no-store' };
const GITHUB_ID = '0192f3a0-0000-7000-8000-0000000c0001';
const GRANOLA_ID = '0192f3a0-0000-7000-8000-0000000c0002';
const NEW_ID = (n: number) => `0192f3a0-0000-7000-8000-0000000c${String(n + 1).padStart(4, '0')}`;
const GOOGLE_SCOPES = [
  'openid',
  'https://www.googleapis.com/auth/userinfo.email',
  'https://www.googleapis.com/auth/calendar.events.readonly',
];

/**
 * Whether a person's Google connection is granted `gmail.send` when they connect (ADR-0110): the
 * first persona (Maya) has email on, the second (Tom) has it off, everyone else off. A connect
 * with `features: ['email']` grants it whatever the toggle says. Tests flip it with
 * `setMockEmailGrant`; `resetMockIntegrations` restores the defaults.
 */
function initialEmailGrants(): Map<string, boolean> {
  return new Map(MOCK_USERS.map((u, index) => [u.user.id, index === 0]));
}
let emailGrants = initialEmailGrants();

/** For tests: the next Google connect or reconnect of `userId` grants `gmail.send` (or not). */
export function setMockEmailGrant(userId: string, granted: boolean): void {
  emailGrants.set(userId, granted);
}

function googleScopes(userId: string, features: unknown): string[] {
  const wantsEmail = Array.isArray(features) && features.includes('email');
  return wantsEmail || emailGrants.get(userId) === true
    ? [...GOOGLE_SCOPES, GMAIL_SEND_SCOPE]
    : [...GOOGLE_SCOPES];
}

/** A personal Acme key the mock provider refuses (fictional); any other token is accepted. */
export const MOCK_BAD_ACME_KEY = 'acm_revoked_example';
const FOLDER_PATTERN = '^[Ff][Oo][Ll]_[A-Za-z0-9]{14}$';

/** The catalog as the server serves it: the schemas are the connectors' own. */
const CATALOG: Catalog = [
  {
    id: 'github',
    name: 'GitHub',
    mark: 'GH',
    auth_mode: 'app_installation',
    config_schema: {
      type: 'object',
      properties: {
        installation_id: {
          anyOf: [
            { type: 'string', minLength: 1 },
            { type: 'integer', minimum: 1 },
          ],
        },
      },
      required: ['installation_id'],
      additionalProperties: false,
    },
    max_body_bytes: 1_048_576,
    required_secrets: [],
    scope_kinds: ['org'],
    secret_names: ['webhook_secret'],
    streams: ['github_pull_request', 'github_branch'],
    configured: true,
  },
  {
    id: 'granola',
    name: 'Granola',
    mark: 'Gr',
    auth_mode: 'api_key',
    config_schema: {
      type: 'object',
      properties: {
        folder_id: { type: 'string', pattern: FOLDER_PATTERN },
        backfill_days: { type: 'integer', minimum: 1, maximum: 3650, default: 90 },
        reconcile_lookback_days: { type: 'integer', minimum: 1, maximum: 90, default: 30 },
      },
      required: ['folder_id'],
      additionalProperties: false,
    },
    max_body_bytes: 262_144,
    required_secrets: ['api_key'],
    scope_kinds: ['org'],
    secret_names: ['api_key'],
    streams: ['granola_note', 'granola_note_changes'],
    configured: true,
  },
  {
    id: 'acme',
    name: 'Acme',
    mark: 'Ac',
    auth_mode: 'service_token',
    config_schema: {
      type: 'object',
      properties: {
        base_url: { type: 'string', minLength: 1, maxLength: 300 },
        product_id: { type: 'string', minLength: 1, maxLength: 100 },
        environment_id: { type: 'string', maxLength: 100 },
      },
      required: ['base_url'],
      'x-required-for': { product_id: ['org'] },
      additionalProperties: false,
    },
    max_body_bytes: 262_144,
    required_secrets: ['token'],
    scope_kinds: ['org', 'user'],
    secret_names: ['token'],
    streams: [],
    configured: true,
  },
  {
    id: 'google',
    name: 'Google Calendar',
    mark: 'G',
    auth_mode: 'oauth2',
    config_schema: { type: 'object', additionalProperties: false },
    max_body_bytes: 1_048_576,
    required_secrets: [],
    scope_kinds: ['user'],
    secret_names: [],
    streams: ['google_calendar_event'],
    configured: true,
  },
  {
    // OB3: per person, OAuth for identity only. No scopes, no streams, no config, no secrets,
    // and Wrapt keeps no access token. The step on `/welcome` is called `github`.
    id: 'github_user',
    name: 'GitHub account',
    mark: 'GH',
    auth_mode: 'oauth2',
    config_schema: { type: 'object', additionalProperties: false },
    max_body_bytes: 1_048_576,
    required_secrets: [],
    scope_kinds: ['user'],
    secret_names: [],
    streams: [],
    configured: true,
  },
];

const minutesAgo = (n: number) => new Date(Date.now() - n * 60_000).toISOString();
const daysAgo = (n: number) => new Date(Date.now() - n * 86_400_000).toISOString();

/** Another person's own GitHub login (OB3): the admin's GitHub card lists it. */
function githubLogin(
  id: string,
  userId: string,
  name: string,
  login: string,
  connectedDaysAgo: number,
): Connection {
  return {
    id,
    provider: 'github_user',
    provider_name: 'GitHub account',
    scope_kind: 'user',
    display_name: login,
    external_account_id: `ghu_${userId}`,
    config: {},
    configured_by_environment: false,
    granted_scopes: [],
    status: 'active',
    status_detail: null,
    last_error: null,
    owner: { id: userId, name },
    streams: [],
    webhook_path: null,
    created_at: daysAgo(connectedDaysAgo),
    updated_at: daysAgo(connectedDaysAgo),
  };
}

function initialConnections(): Connection[] {
  return [
    {
      id: GITHUB_ID,
      provider: 'github',
      provider_name: 'GitHub',
      scope_kind: 'org',
      display_name: 'acme-labs',
      external_account_id: '4200001',
      config: { installation_id: '4200001' },
      configured_by_environment: true,
      granted_scopes: [
        'actions:read',
        'checks:read',
        'contents:write',
        'metadata:read',
        'pull_requests:write',
      ],
      status: 'active',
      status_detail: null,
      last_error: null,
      owner: null,
      streams: ['github_pull_request', 'github_branch'].map((stream) => ({
        stream,
        status: 'idle',
        last_run_at: minutesAgo(2),
        last_success_at: minutesAgo(2),
        last_error: null,
      })),
      webhook_path: '/v1/github/whk_7Qm2xR9t',
      created_at: daysAgo(25),
      updated_at: minutesAgo(2),
    },
    {
      id: GRANOLA_ID,
      provider: 'granola',
      provider_name: 'Granola',
      scope_kind: 'org',
      display_name: 'Granola · Customer calls',
      external_account_id: 'workspace',
      config: { folder_id: 'fol_8Kd2mQ4xZ7pL1v', backfill_days: 120, reconcile_lookback_days: 45 },
      configured_by_environment: false,
      granted_scopes: [],
      status: 'needs_reauth',
      status_detail: 'the provider rejected the credentials',
      last_error: 'unauthorized',
      owner: null,
      streams: [
        {
          stream: 'granola_note',
          status: 'paused',
          last_run_at: daysAgo(1),
          last_success_at: daysAgo(1),
          last_error: null,
        },
        {
          stream: 'granola_note_changes',
          status: 'paused',
          last_run_at: daysAgo(1),
          last_success_at: daysAgo(1),
          last_error: 'unauthorized',
        },
      ],
      webhook_path: null,
      created_at: daysAgo(13),
      updated_at: daysAgo(1),
    },
    githubLogin(
      '0192f3a0-0000-7000-8000-0000000c0003',
      '0192f3a0-0000-7000-8000-000000000004',
      'Ines Moreau',
      'ines-moreau-example',
      4,
    ),
    githubLogin(
      '0192f3a0-0000-7000-8000-0000000c0004',
      '0192f3a0-0000-7000-8000-000000000005',
      'Omar Haddad',
      'omar-haddad-example',
      3,
    ),
  ];
}

let connections = initialConnections();
let created = 4;

/**
 * Visual builds: the first two personas (Maya, Tom) already hold their own Google connection, as if
 * they had connected it earlier. Maya's grants `gmail.send`, Tom's does not (see `initialEmailGrants`).
 * Opt-in and idempotent; the default mock keeps Maya unconnected.
 */
export function seedMockGoogleConnections(): void {
  const google = CATALOG.find((c) => c.id === 'google');
  for (const [index, { user }] of MOCK_USERS.slice(0, 2).entries()) {
    if (connections.some((c) => c.provider === 'google' && c.owner?.id === user.id)) continue;
    created += 1;
    const at = daysAgo(3);
    connections = [
      ...connections,
      {
        id: NEW_ID(created),
        provider: 'google',
        provider_name: 'Google Calendar',
        scope_kind: 'user',
        display_name: 'me@acme.example',
        external_account_id: 'me@acme.example',
        config: {},
        configured_by_environment: false,
        granted_scopes: googleScopes(user.id, index === 0 ? ['email'] : []),
        status: 'active',
        status_detail: null,
        last_error: null,
        owner: { id: user.id, name: user.display_name },
        streams: google ? streamsOf(google) : [],
        webhook_path: null,
        created_at: at,
        updated_at: at,
      },
    ];
  }
}

/** A Stripe key the mock refuses (fictional); any other is accepted. */
export const MOCK_BAD_STRIPE_KEY = 'rk_test_refused_example';

const STRIPE: Catalog[number] = {
  id: 'stripe',
  name: 'Stripe',
  mark: 'St',
  auth_mode: 'api_key',
  config_schema: {
    type: 'object',
    properties: {
      account_id: { type: 'string', pattern: '^acct_[A-Za-z0-9]{1,60}$' },
      label: { type: 'string', minLength: 1, maxLength: 100, default: 'Default' },
      currency: { type: 'string', pattern: '^[a-z]{3}$' },
    },
    required: ['account_id'],
    additionalProperties: false,
  },
  max_body_bytes: 262_144,
  required_secrets: ['api_key'],
  scope_kinds: ['org'],
  secret_names: ['api_key', 'webhook_secret'],
  streams: ['stripe_event'],
  configured: true,
};

/** For tests: a Stripe account somebody connected before, in the settings or in another project. */
export function addMockStripeConnection(account: string, name: string): Connection {
  addMockStripeProvider();
  created += 1;
  const at = daysAgo(3);
  const connection: Connection = {
    id: NEW_ID(created),
    provider: 'stripe',
    provider_name: 'Stripe',
    scope_kind: 'org',
    display_name: `Stripe · ${name}`,
    external_account_id: account,
    config: { account_id: account, label: name },
    configured_by_environment: false,
    granted_scopes: [],
    status: 'active',
    status_detail: null,
    last_error: null,
    owner: null,
    streams: streamsOf(STRIPE),
    webhook_path: null,
    created_at: at,
    updated_at: at,
  };
  connections = [...connections, connection];
  return connection;
}

/** The setup's scenarios: the workspace can connect Stripe. Off by default, for the other captures. */
export function addMockStripeProvider(): void {
  if (!CATALOG.some((c) => c.id === STRIPE.id)) CATALOG.push(STRIPE);
}

/** Restores the fixture connections and forgets the ones made since. */
export function resetMockIntegrations(): void {
  connections = initialConnections();
  created = 4;
  emailGrants = initialEmailGrants();
  const stripe = CATALOG.indexOf(STRIPE);
  if (stripe >= 0) CATALOG.splice(stripe, 1);
  for (const entry of CATALOG) entry.configured = true;
}

/** For tests: whether the server holds what a provider needs. */
export function setMockCatalogConfigured(id: string, configured: boolean): void {
  const entry = CATALOG.find((c) => c.id === id);
  if (entry) entry.configured = configured;
}

/** For tests: another admin, a sync or a credential failure changes a connection behind the screen. */
export function setMockConnectionStatus(
  id: string,
  status: Connection['status'],
  detail: string | null = null,
): void {
  replace(id, { status, status_detail: detail });
}

function replace(id: string, change: Partial<Connection>): Connection | undefined {
  const index = connections.findIndex((c) => c.id === id);
  const current = connections[index];
  if (!current) return undefined;
  const next = { ...current, ...change, updated_at: new Date().toISOString() };
  connections[index] = next;
  return next;
}

const notFound = () => problem(404, 'not_found', 'Connection not found');
const reasoned = (status: number, reason: string, title: string) =>
  problem(status, 'validation_failed', title, { reason });

function text(value: unknown): string {
  return typeof value === 'string' || typeof value === 'number' ? String(value).trim() : '';
}

const some = (v: unknown) => object(v) && Object.keys(v).length > 0;

/** The connector's check of the settings: the shape, and the schema's required members. */
function validateConfig(
  entry: Catalog[number],
  config: unknown,
  scope?: 'org' | 'user',
): Response | null {
  if (config !== undefined && !object(config))
    return reasoned(422, 'invalid_config', 'config must be an object');
  if (entry.auth_mode === 'oauth2')
    return some(config) ? reasoned(422, 'invalid_config', 'This provider takes no settings') : null;
  const required = (entry.config_schema['required'] ?? []) as string[];
  const given = object(config) ? config : {};
  // `x-required-for` lists fields required in some scopes only (Acme's product: org).
  const scoped = (entry.config_schema['x-required-for'] ?? {}) as Record<string, string[]>;
  const needed = [
    ...required,
    ...Object.entries(scoped)
      .filter(([, scopes]) => scope !== undefined && scopes.includes(scope))
      .map(([key]) => key),
  ];
  const missing = needed.find((key) => text(given[key]) === '');
  // As production: a 422 `invalid_config` with the field's pointer.
  return missing
    ? problem(422, 'validation_failed', `${missing} is required`, {
        reason: 'invalid_config',
        errors: [
          { pointer: `/config/${missing}`, code: 'required', message: `${missing} is required` },
        ],
      })
    : null;
}

/** The secrets a first connect needs; a reconnect keeps the stored ones. */
function validateSecrets(entry: Catalog[number], secrets: unknown): Response | null {
  if (secrets !== undefined && !object(secrets))
    return reasoned(422, 'invalid_config', 'secrets must be an object');
  if (entry.auth_mode === 'oauth2')
    return some(secrets) ? reasoned(422, 'invalid_config', 'This provider takes no secrets') : null;
  const have = object(secrets) ? secrets : {};
  const lacking = entry.required_secrets.find((name) => text(have[name]) === '');
  return lacking ? reasoned(422, 'missing_secret', `${lacking} is required`) : null;
}

function accountOf(
  entry: Catalog[number],
  config: Record<string, unknown>,
  scope: 'org' | 'user',
  person: { id: string; name: string },
) {
  switch (entry.id) {
    case 'github_user':
      // The login Wrapt learns: stable per person, fictional.
      return {
        external: `ghu_${person.id}`,
        display: `${person.name.toLowerCase().replace(/[^a-z0-9]+/g, '-')}-example`,
      };
    case 'github':
      return { external: text(config['installation_id']), display: 'acme-labs' };
    case 'stripe':
      return { external: text(config['account_id']), display: `Stripe · ${text(config['label'])}` };
    case 'granola':
      return { external: 'workspace', display: 'Granola · Customer calls' };
    case 'acme':
      if (scope === 'user')
        return { external: 'usr_maya_chen_example', display: 'Acme · Maya Chen' };
      return {
        external: text(config['product_id']),
        display: `Acme ${text(config['product_id'])}`,
      };
    default:
      return { external: 'me@acme.example', display: 'me@acme.example' };
  }
}

function streamsOf(entry: Catalog[number], status: 'idle' | 'paused' = 'idle') {
  const at = new Date().toISOString();
  return entry.streams.map((stream) => ({
    stream,
    status,
    last_run_at: at,
    last_success_at: at,
    last_error: null,
  }));
}

/**
 * The `email` field of a Google user connection (ML1 plan section 3.1): `reconnect_needed` iff the
 * status is `needs_reauth`, else `enabled` iff `gmail.send` is granted, else `not_enabled`. Other
 * connections carry none.
 */
function withEmail(connection: Connection): Connection {
  if (connection.provider !== 'google' || connection.scope_kind !== 'user') return connection;
  const state =
    connection.status === 'needs_reauth'
      ? 'reconnect_needed'
      : connection.granted_scopes.includes(GMAIL_SEND_SCOPE)
        ? 'enabled'
        : 'not_enabled';
  return { ...connection, email: { state } };
}

function oauthStart(connection: Connection) {
  return HttpResponse.json(
    {
      authorize_url: `/settings/connections?oauth=connected&provider=${connection.provider}&connection=${connection.id}`,
      expires_at: new Date(Date.now() + 600_000).toISOString(),
    },
    { status: 202, headers: noStore },
  );
}

export const integrationsHandlers: HttpHandler[] = [
  http.get('/api/v1/integrations/catalog', () => {
    const auth = authenticate();
    return auth instanceof Response ? auth : HttpResponse.json(CATALOG, { headers: noStore });
  }),
  http.get('/api/v1/integrations/connections', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const seen =
      roleOf(auth) === 'admin'
        ? connections
        : connections.filter((c) => c.owner?.id === auth.user.user.id);
    return HttpResponse.json(seen.map(withEmail), { headers: noStore });
  }),
  http.post('/api/v1/integrations/connections\\:connect', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const entry = CATALOG.find((c) => c.id === body['provider']);
    const scope = body['scope_kind'];
    if (!entry || (scope !== 'org' && scope !== 'user') || !entry.scope_kinds.includes(scope))
      return reasoned(
        422,
        entry ? 'unsupported_scope' : 'unknown_provider',
        'Unknown provider or scope',
      );
    if (!entry.configured)
      return reasoned(422, 'provider_not_configured', 'Provider not configured');
    const invalid =
      validateConfig(entry, body['config'], scope) ?? validateSecrets(entry, body['secrets']);
    if (invalid) return invalid;
    const given = object(body['secrets']) ? body['secrets'] : {};
    if (entry.id === 'stripe' && text(given['api_key']) === MOCK_BAD_STRIPE_KEY)
      return reasoned(422, 'provider_rejected', 'The provider refused the connection');
    if (entry.id === 'acme' && text(given['token']) === MOCK_BAD_ACME_KEY)
      return reasoned(422, 'provider_rejected', 'The provider refused the connection');
    const config = object(body['config']) ? body['config'] : {};
    const { external, display } = accountOf(entry, config, scope, {
      id: auth.user.user.id,
      name: auth.user.user.display_name,
    });
    const now = new Date().toISOString();
    const fields: Partial<Connection> = {
      display_name: display,
      config,
      status: 'active',
      status_detail: null,
      last_error: null,
      streams: streamsOf(entry),
      granted_scopes:
        entry.id === 'google'
          ? googleScopes(auth.user.user.id, body['features'])
          : entry.id === 'github'
            ? ['contents:write', 'metadata:read', 'pull_requests:write']
            : [],
    };
    const existing = connections.find(
      (c) =>
        c.provider === entry.id &&
        c.scope_kind === scope &&
        c.external_account_id === external &&
        (scope === 'org' || c.owner?.id === auth.user.user.id),
    );
    let connection: Connection | undefined;
    if (existing && existing.status === 'revoked') {
      connection = replace(existing.id, { ...fields, created_at: now });
    } else if (existing) {
      connection = replace(existing.id, fields);
    } else {
      created += 1;
      connection = {
        id: NEW_ID(created),
        provider: entry.id,
        provider_name: entry.name,
        scope_kind: scope,
        external_account_id: external,
        owner:
          scope === 'user' ? { id: auth.user.user.id, name: auth.user.user.display_name } : null,
        webhook_path: entry.id === 'github' ? `/v1/github/whk_mock${String(created)}` : null,
        configured_by_environment: false,
        created_at: now,
        updated_at: now,
        ...fields,
      } as Connection;
      connections = [...connections, connection];
    }
    if (!connection) return notFound();
    return entry.auth_mode === 'oauth2'
      ? oauthStart(connection)
      : HttpResponse.json(connection, { headers: noStore });
  }),
  http.post('/api/v1/integrations/connections/:id\\:connect', async ({ params, request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const current = connections.find((c) => c.id === params['id']);
    const entry = CATALOG.find((c) => c.id === current?.provider);
    if (!current || !entry) return notFound();
    if (entry.auth_mode === 'oauth2') {
      // A Google reconnect with `features: ['email']` (or a person whose toggle is on) adds the
      // scope; the mock grants it when the flow starts, the server when the person returns.
      if (current.provider === 'google' && current.owner) {
        const granted = googleScopes(current.owner.id, body['features']);
        const merged = [...new Set([...current.granted_scopes, ...granted])];
        return oauthStart(replace(current.id, { granted_scopes: merged }) ?? current);
      }
      return oauthStart(current);
    }
    const have = object(body['secrets']) ? body['secrets'] : {};
    if (
      current.provider === 'granola' &&
      current.status === 'needs_reauth' &&
      text(have['api_key']) === ''
    )
      return reasoned(422, 'provider_rejected', 'The provider refused the connection');
    const invalid =
      body['config'] === undefined
        ? null
        : validateConfig(entry, body['config'], current.scope_kind);
    if (invalid) return invalid;
    const next = replace(current.id, {
      status: 'active',
      status_detail: null,
      last_error: null,
      streams: streamsOf(entry),
      ...(object(body['config']) ? { config: body['config'] } : {}),
    });
    return next ? HttpResponse.json(next, { headers: noStore }) : notFound();
  }),
  http.post('/api/v1/integrations/connections/:id\\:disconnect', ({ params, request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const current = connections.find((c) => c.id === params['id']);
    const next = current
      ? replace(current.id, {
          status: 'revoked',
          status_detail: 'Disconnected',
          streams: current.streams.map((s) => ({ ...s, status: 'paused' })),
        })
      : undefined;
    return next ? HttpResponse.json(next, { headers: noStore }) : notFound();
  }),
];

/** Whether `userId` has an active Google connection with `gmail.send` (the mail fake's check). */
export function mockHasGmailSend(userId: string): boolean {
  return connections.some(
    (c) =>
      c.provider === 'google' &&
      c.scope_kind === 'user' &&
      c.owner?.id === userId &&
      c.status === 'active' &&
      c.granted_scopes.includes(GMAIL_SEND_SCOPE),
  );
}

/** The live connections of the mock, read-only (onboarding derives its checklist from them). */
export const currentMockConnections = (): readonly Connection[] => connections;

/** The catalog and connections as fresh copies, for stories. */
export const mockCatalog = (): Catalog => structuredClone(CATALOG);
export const mockConnections = (): Connection[] => initialConnections();
