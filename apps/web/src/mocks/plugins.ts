import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse } from 'msw';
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
} from './http';
import { mockInstalled } from './installed';

/**
 * The mock of `GET /api/v1/plugins/availability` (PL2, ADR-0115): every first-party plugin is
 * `enabled`, so every existing screen and test is unchanged. A test or the visual spec switches
 * one with `setMockPluginState`.
 */

export type MockPluginState = 'enabled' | 'disabled' | 'maintenance' | 'purged';

/** The plugin ids of `plugins.lock`, in lock order; those of a Wrapt without plugins in its build. */
export const MOCK_PLUGIN_IDS: readonly string[] = __WRAPT_CORE__
  ? ['shell', 'loops', 'threads']
  : [
      'shell',
      'notes',
      'tasks',
      'loops',
      'threads',
      'meetings',
      'crm',
      'analytics',
      'ab-tests',
      'web-analytics',
      'product-analytics',
      'revenue',
      'boards',
      'campaigns',
      'mail',
    ];

const overrides = new Map<string, MockPluginState>();

export function setMockPluginState(id: string, state: MockPluginState): void {
  overrides.set(id, state);
}

type PluginView =
  Paths['/api/v1/plugins']['get']['responses'][200]['content']['application/json']['items'][number];

const NAMES: Record<string, string> = {
  shell: 'Shell',
  notes: 'Notes',
  tasks: 'Tasks',
  loops: 'Loops',
  threads: 'Threads',
  meetings: 'Meetings',
  crm: 'CRM',
  analytics: 'Analytics',
  'ab-tests': 'A/B Tests',
  'web-analytics': 'Web Analytics',
  'product-analytics': 'Product Analytics',
  revenue: 'Revenue Analytics',
  boards: 'Boards',
  campaigns: 'Campaigns',
  mail: 'Mail',
};

/** For the other mocks: a plugin's name and state as this one has them. */
export const mockPluginName = (id: string): string => NAMES[id] ?? id;
export const mockPluginState = (id: string): MockPluginState => overrides.get(id) ?? 'enabled';

const REQUIRES: Record<string, string[]> = {
  threads: ['loops'],
};
const CORE = new Set(['shell', 'loops', 'threads']);
/** First-party plugins whose manifest says `removable` (PL5: Meetings; PL7: Tasks, Boards, Notes, Revenue, Analytics, Web Analytics, Product Analytics, CRM, A/B Tests, Campaigns, Mail). */
const REMOVABLE = new Set([
  'meetings',
  'boards',
  'notes',
  'revenue',
  'tasks',
  'analytics',
  'web-analytics',
  'product-analytics',
  'mail',
  'campaigns',
  'ab-tests',
  'crm',
]);
const UPDATED = '2026-11-20T10:00:00Z';

const firstParty = (id: string): PluginView => ({
  id,
  name: NAMES[id] ?? id,
  version: '0.1.0',
  tier: 'native',
  kind: 'module',
  state: 'enabled',
  removable: REMOVABLE.has(id),
  core: CORE.has(id),
  requires: REQUIRES[id] ?? [],
  marketplace: 'first-party',
  updated_at: UPDATED,
});

/**
 * The 15 first-party plugins plus three fictional extras for states no real plugin has yet: a
 * removable one in maintenance, a disabled one that needs it, and a purged one.
 */
function initialPlugins(): PluginView[] {
  if (__WRAPT_CORE__) return MOCK_PLUGIN_IDS.map(firstParty);
  return [
    ...MOCK_PLUGIN_IDS.map(firstParty),
    {
      id: 'ledger',
      name: 'Ledger',
      version: '0.3.2',
      tier: 'sandboxed',
      kind: 'service',
      state: 'maintenance',
      removable: true,
      core: false,
      requires: [],
      marketplace: 'repo.example/ledger-plugin',
      updated_at: UPDATED,
    },
    {
      id: 'survey-forms',
      name: 'Survey forms',
      version: '1.1.0',
      tier: 'sandboxed',
      kind: 'module',
      state: 'disabled',
      removable: true,
      core: false,
      requires: ['ledger'],
      marketplace: 'repo.example/survey-forms',
      updated_at: UPDATED,
    },
    {
      id: 'legacy-import',
      name: 'Legacy import',
      version: '0.9.0',
      tier: 'sandboxed',
      kind: 'service',
      state: 'purged',
      removable: true,
      core: false,
      requires: [],
      marketplace: 'repo.example/legacy-import',
      updated_at: UPDATED,
    },
  ];
}

let plugins: PluginView[] = initialPlugins();

/**
 * Adds the synthetic `fixture-fixed` plugin: first-party in the list but never removable. A test
 * that needs a "not removable" example calls this, so it does not depend on which first-party
 * module is removable at the time. `resetMockPlugins` drops it again.
 */
export function addMockFixedPlugin(): void {
  plugins = [
    ...plugins,
    {
      id: 'fixture-fixed',
      name: 'Fixture (fixed)',
      version: '0.1.0',
      tier: 'native',
      kind: 'module',
      state: 'enabled',
      removable: false,
      core: false,
      requires: [],
      marketplace: 'first-party',
      updated_at: UPDATED,
    },
  ];
}

/** Adds an installed plugin to the mock list (an install from a marketplace). */
export function addMockPlugin(plugin: PluginView): void {
  plugins = [...plugins.filter((p) => p.id !== plugin.id), plugin];
}

/**
 * Adds the synthetic `fixture-dependent` plugin, which requires `analytics`: no first-party
 * manifest requires a removable plugin any more, so the drawer's dependents view (visual spec)
 * needs one. `resetMockPlugins` drops it again.
 */
export function addMockDependentPlugin(): void {
  plugins = [
    ...plugins,
    {
      id: 'fixture-dependent',
      name: 'Fixture dependent',
      version: '0.1.0',
      tier: 'native',
      kind: 'module',
      state: 'enabled',
      removable: false,
      core: false,
      requires: ['analytics'],
      marketplace: 'first-party',
      updated_at: UPDATED,
    },
  ];
}

/**
 * Adds a fictional foundation chain for the visual spec of the foundation screens (DR2b): the
 * foundation `directory`, `fixture-people` that requires it, `fixture-reports` that requires
 * `fixture-people` (so it needs the foundation transitively), and `fixture-digest` that only uses
 * it when installed. With `off`, the foundation is switched off and the two plugins that need it
 * went down with it (`cascade_from`), `fixture-reports` needing the disabled `fixture-sheets`
 * instead of `fixture-people`: the restore dialog offers one and blocks the other.
 * `resetMockPlugins` drops them again.
 */
export function addMockFoundationPlugins(off = false): void {
  const state = off ? 'disabled' : 'enabled';
  const extra = (id: string, name: string, over: Partial<PluginView>): PluginView => ({
    id,
    name,
    version: '0.1.0',
    tier: 'native',
    kind: 'module',
    state: 'enabled',
    removable: false,
    core: false,
    requires: [],
    marketplace: 'first-party',
    updated_at: UPDATED,
    ...over,
  });
  const cascade = off ? { cascade_from: 'directory' } : {};
  plugins = [
    ...plugins,
    extra('directory', 'Directory', { removable: true, foundation: true, state }),
    extra('fixture-people', 'People', { requires: ['directory'], state, ...cascade }),
    extra('fixture-reports', 'Reports', {
      requires: off ? ['directory', 'fixture-sheets'] : ['fixture-people'],
      state,
      ...cascade,
    }),
    extra('fixture-digest', 'Digest', { optional: ['directory'], removable: true }),
    ...(off
      ? [extra('fixture-sheets', 'Sheets', { removable: true, state: 'disabled' as const })]
      : []),
  ];
}

/** The fixture list of `GET /api/v1/plugins`, for stories. */
export const mockPluginList = (): { items: PluginView[] } => ({ items: initialPlugins() });

export function resetMockPlugins(): void {
  overrides.clear();
  plugins = initialPlugins();
  services.clear();
  panelDocs.clear();
  credentialSeq = 0;
}

const stateOf = (p: PluginView): MockPluginState => overrides.get(p.id) ?? p.state;
const view = (p: PluginView): PluginView => ({ ...p, state: stateOf(p) });
const noStore = { 'Cache-Control': 'no-store' };

/** The admin check of the plugin and marketplace routes: the response to send, or undefined. */
export function requireAdmin(request?: Request): Response | undefined {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? undefined : problem(403, 'forbidden');
}

const refuse = (moduleCode: string, extra: Record<string, unknown> = {}) =>
  problem(409, 'conflict', 'Conflict', { module_code: moduleCode, ...extra } as never);

type Action = 'enable' | 'disable' | 'remove' | 'purge';

/** The server's rules for one change, as far as the mock keeps them (ADR-0115). */
function change(p: PluginView, action: Action, body?: Record<string, unknown>): Response {
  const state = stateOf(p);
  if (p.core) return refuse('plugin_core');
  const enabledDependents = plugins
    .filter((i) => i.requires.includes(p.id) && stateOf(i) === 'enabled')
    .map((i) => i.id);
  const next: MockPluginState = {
    enable: 'enabled',
    disable: 'disabled',
    remove: 'maintenance',
    purge: 'purged',
  }[action] as MockPluginState;
  if (action === 'enable') {
    const missing = p.requires.filter((id) => {
      const r = plugins.find((i) => i.id === id);
      return !r || stateOf(r) !== 'enabled';
    });
    if (state === 'enabled' || state === 'purged') return refuse('plugin_invalid_state');
    if (missing.length > 0) return refuse('plugin_requires_disabled', { requires: missing });
  }
  if (action === 'disable') {
    if (state !== 'enabled') return refuse('plugin_invalid_state');
    if (enabledDependents.length > 0)
      return refuse('plugin_required_by', { required_by: enabledDependents });
  }
  if (action === 'remove') {
    if (!p.removable) return refuse('plugin_not_removable');
    if (state !== 'enabled' && state !== 'disabled') return refuse('plugin_invalid_state');
    if (enabledDependents.length > 0)
      return refuse('plugin_required_by', { required_by: enabledDependents });
  }
  if (action === 'purge') {
    if (state !== 'maintenance') return refuse('plugin_not_in_maintenance');
    if (body?.['confirm'] !== p.id) return problem(422, 'validation_failed');
  }
  p.state = next;
  p.updated_at = new Date().toISOString();
  overrides.set(p.id, next);
  return HttpResponse.json(view(p), { headers: noStore });
}

async function act(request: Request, id: string, action: Action): Promise<Response> {
  const denied = requireAdmin(request);
  if (denied) return denied;
  const p = plugins.find((i) => i.id === id);
  if (!p) return problem(404, 'not_found');
  if (action === 'purge') {
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    return change(p, action, body);
  }
  return change(p, action);
}

// ---------------------------------------------------------------- service plugins (PL8-2)
// Fictional service plugins for the Admin Service section and the panel data routes. None is in the
// default list (the plugin counts of existing tests stay); a test or story adds one with
// `addMockServicePlugin`, and `resetMockPlugins` drops them again.

type ServiceView =
  Paths['/api/v1/plugins/{id}/service']['get']['responses'][200]['content']['application/json'];
type DeliveryView =
  Paths['/api/v1/plugins/{id}/deliveries']['get']['responses'][200]['content']['application/json']['items'][number];
type ToolsView =
  Paths['/api/v1/plugins/{id}:refreshTools']['post']['responses'][200]['content']['application/json'];
type DataDoc =
  Paths['/api/v1/plugins/{id}/panel-data/{collection}/{key}']['get']['responses'][200]['content']['application/json'];

export type MockServiceId = 'acme.scoring' | 'acme.enrich' | 'acme.relay';

interface MockService {
  view: ServiceView;
  deliveries: DeliveryView[];
  /** What a tool refresh answers as warnings. */
  refreshWarnings: unknown[];
}

const services = new Map<string, MockService>();
const panelDocs = new Map<string, DataDoc>();
let credentialSeq = 0;

const uuid = (group: string, n: number): string =>
  `019b${group}-0000-7000-8000-${String(n).padStart(12, '0')}`;

const delivery = (
  plugin: string,
  n: number,
  eventType: string,
  status: string,
  attempts: number,
  createdAt: string,
  lastError?: string,
): DeliveryView => ({
  id: uuid('0d00', n),
  plugin_id: plugin,
  event_id: uuid('0e00', n),
  event_type: eventType,
  status,
  attempts,
  created_at: createdAt,
  ...(lastError === undefined ? {} : { last_error: lastError }),
});

const serviceView = (over: Partial<ServiceView>): ServiceView => ({
  status: 'unknown',
  consecutive_failures: 0,
  warnings: [],
  panels: [],
  events_publish: [],
  events_consume: [],
  data_collections: [],
  tools: [],
  ...over,
});

function serviceFixture(id: MockServiceId): {
  name: string;
  requires: string[];
  service: MockService;
} {
  if (id === 'acme.scoring') {
    return {
      name: 'Lead Scoring',
      requires: ['crm'],
      service: {
        view: serviceView({
          endpoint: 'https://scoring.acme.example',
          status: 'healthy',
          checked_at: '2026-11-24T09:41:00Z',
          panels: [
            {
              id: 'overview',
              title: 'Scoring overview',
              url: 'https://scoring.acme.example/panels/overview',
            },
          ],
          events_publish: ['lead.scored'],
          events_consume: ['crm.person.created', 'crm.person.updated'],
          data_collections: [
            { name: 'scores', data_class: 'crm.pii' },
            { name: 'model_runs', data_class: 'analytics.pii' },
          ],
          tools: ['acme.scoring.score_lead', 'acme.scoring.explain_score'],
        }),
        deliveries: [
          delivery(id, 1, 'crm.person.created', 'delivered', 1, '2026-11-24T09:40:00Z'),
          delivery(id, 2, 'crm.person.updated', 'delivered', 1, '2026-11-24T09:12:00Z'),
          delivery(id, 3, 'crm.person.updated', 'retrying', 2, '2026-11-24T08:57:00Z', 'HTTP 502'),
          delivery(id, 4, 'crm.person.created', 'dead', 6, '2026-11-23T17:20:00Z', 'HTTP 503'),
          delivery(
            id,
            5,
            'crm.person.updated',
            'cancelled_unauthorized',
            1,
            '2026-11-23T11:05:00Z',
            'Token rotated',
          ),
        ],
        refreshWarnings: [{ tool: 'score_lead_beta', reason: 'not_approved' }],
      },
    };
  }
  if (id === 'acme.enrich') {
    return {
      name: 'Contact Enrichment',
      requires: [],
      service: {
        view: serviceView({
          endpoint: 'https://enrich.acme.example',
          status: 'unhealthy',
          consecutive_failures: 12,
          last_error: 'timeout',
          checked_at: '2026-11-24T09:44:00Z',
          panels: [
            {
              id: 'queue',
              title: 'Enrichment queue',
              url: 'https://enrich.acme.example/panels/queue',
            },
          ],
          events_publish: ['person.enriched'],
          events_consume: ['crm.person.created'],
          data_collections: [{ name: 'lookups', data_class: 'crm.pii' }],
          tools: ['acme.enrich.enrich_person'],
          warnings: [{ tool: 'enrich_person_v2', reason: 'not_approved' }],
        }),
        deliveries: [
          delivery(id, 1, 'crm.person.created', 'delivered', 1, '2026-11-24T07:30:00Z'),
          delivery(id, 2, 'crm.person.created', 'retrying', 3, '2026-11-24T09:20:00Z', 'timeout'),
          delivery(id, 3, 'crm.person.created', 'dead', 6, '2026-11-24T08:02:00Z', 'timeout'),
        ],
        refreshWarnings: [],
      },
    };
  }
  return {
    name: 'Webhook Relay',
    requires: [],
    service: {
      view: serviceView({
        endpoint: 'https://relay.acme.example',
        events_consume: ['loop.run.finished'],
      }),
      deliveries: [],
      refreshWarnings: [],
    },
  };
}

/**
 * Adds a fictional installed service plugin (tier `service`, enabled) with its health, events,
 * collections, tools and deliveries. `acme.scoring` is healthy with one dead delivery and a panel;
 * `acme.enrich` is unhealthy with a warning; `acme.relay` was never checked and has no panel.
 */
export function addMockServicePlugin(id: MockServiceId): void {
  const fixture = serviceFixture(id);
  services.set(id, fixture.service);
  addMockPlugin({
    id,
    name: fixture.name,
    version: '1.0.0',
    tier: 'service',
    kind: 'connector',
    state: 'enabled',
    removable: true,
    core: false,
    requires: fixture.requires,
    marketplace: 'acme-plugins',
    updated_at: UPDATED,
  });
}

const serviceOf = (id: string): MockService | undefined => services.get(id);

const nextCredentials = () => {
  credentialSeq += 1;
  const n = String(credentialSeq).padStart(2, '0');
  return {
    token: `hrn_plg_mock${n}Kq2mXv9Rt4LbN8cZw1YdF6sGhJ3pA0e`,
    token_prefix: `hrn_plg_mock${n}`,
    signing_secret: `hrn_whs_mock${n}Qe5Tn2Vb8LxM1cRy7ZdK4uWj9HgFs3Ap`,
    expires_at: '2027-11-24T09:00:00Z',
  };
};

/** A service plugin's route after the admin check: the plugin's mock service, or the refusal. */
function withService(
  request: Request | undefined,
  id: string,
  run: (service: MockService) => Response | Promise<Response>,
): Response | Promise<Response> {
  const denied = requireAdmin(request);
  if (denied) return denied;
  const service = serviceOf(id);
  return service ? run(service) : problem(404, 'not_found');
}

const docKey = (id: string, collection: string, key: string) => `${id}/${collection}/${key}`;

/** The panel-data routes: any signed-in person, for an enabled service plugin with panels. */
function panelPlugin(id: string): Response | undefined {
  const service = serviceOf(id);
  const plugin = plugins.find((p) => p.id === id);
  return service && plugin && stateOf(plugin) === 'enabled' ? undefined : problem(404, 'not_found');
}

const mergePatch = (target: unknown, patch: unknown): unknown => {
  if (!object(patch)) return patch;
  const merged = new Map(Object.entries(object(target) ? target : {}));
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) merged.delete(k);
    else merged.set(k, mergePatch(merged.get(k), v));
  }
  return Object.fromEntries(merged);
};

const serviceHandlers = [
  http.get('/api/v1/plugins/:id/service', ({ params }) =>
    withService(undefined, String(params['id']), (s) =>
      HttpResponse.json(s.view, { headers: noStore }),
    ),
  ),
  http.get('/api/v1/plugins/:id/deliveries', ({ params, request }) =>
    withService(undefined, String(params['id']), (s) => {
      const status = new URL(request.url).searchParams.get('status');
      const query = new URL(request.url).searchParams;
      // Like the server: a missing limit is not "all"; it clamps to one row (a client sends 50).
      const limit = Math.min(Math.max(Number(query.get('limit') ?? 0) || 1, 1), 200);
      const start = Number(query.get('cursor') ?? 0) || 0;
      const matching = s.deliveries.filter((d) => status === null || d.status === status);
      const items = matching.slice(start, start + limit);
      const next = start + limit < matching.length ? String(start + limit) : null;
      return HttpResponse.json({ items, next_cursor: next }, { headers: noStore });
    }),
  ),
  http.post('/api/v1/plugins/:id/deliveries/:delivery\\:retry', ({ params, request }) =>
    withService(request, String(params['id']), (s) => {
      const found = s.deliveries.find((d) => d.id === params['delivery']);
      if (!found) return problem(404, 'not_found');
      if (found.status !== 'dead') return refuse('delivery_not_dead');
      found.status = 'retrying';
      found.attempts += 1;
      return HttpResponse.json(found, { headers: noStore });
    }),
  ),
  http.post('/api/v1/plugins/:id\\:refreshTools', ({ params, request }) =>
    withService(request, String(params['id']), (s) => {
      s.view = { ...s.view, warnings: s.refreshWarnings };
      const body: ToolsView = { tools: s.view.tools, warnings: s.refreshWarnings };
      return HttpResponse.json(body, { headers: noStore });
    }),
  ),
  http.post('/api/v1/plugins/:id\\:rotateCredentials', ({ params, request }) =>
    withService(request, String(params['id']), () => {
      const plugin = plugins.find((p) => p.id === params['id']);
      if (!plugin) return problem(404, 'not_found');
      return HttpResponse.json(
        { ...view(plugin), credentials: nextCredentials() },
        { headers: noStore },
      );
    }),
  ),
  http.get('/api/v1/plugins/:id/panel-data/:collection', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const id = String(params['id']);
    const missing = panelPlugin(id);
    if (missing) return missing;
    const prefix = `${id}/${String(params['collection'])}/`;
    const items = [...panelDocs.entries()]
      .filter(([k]) => k.startsWith(prefix))
      .map(([, doc]) => doc)
      .sort((a, b) => a.key.localeCompare(b.key));
    return HttpResponse.json({ items, next_cursor: null }, { headers: noStore });
  }),
  http.get('/api/v1/plugins/:id/panel-data/:collection/:key', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const id = String(params['id']);
    const missing = panelPlugin(id);
    if (missing) return missing;
    const doc = panelDocs.get(docKey(id, String(params['collection']), String(params['key'])));
    return doc
      ? HttpResponse.json(doc, { headers: { ...noStore, ...etag(doc.version) } })
      : problem(404, 'not_found');
  }),
  http.patch('/api/v1/plugins/:id/panel-data/:collection/:key', async ({ params, request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const id = String(params['id']);
    const missing = panelPlugin(id);
    if (missing) return missing;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const key = docKey(id, String(params['collection']), String(params['key']));
    const current = panelDocs.get(key);
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected !== undefined && (current === undefined || current.version !== expected)) {
      return current ? versionConflict(current) : problem(404, 'not_found');
    }
    const now = new Date().toISOString();
    const next: DataDoc = {
      collection: String(params['collection']),
      key: String(params['key']),
      doc: mergePatch(current?.doc, body['doc']),
      version: (current?.version ?? 0) + 1,
      project_id: uuid('0a00', 1),
      created_at: current?.created_at ?? now,
      updated_at: now,
    };
    panelDocs.set(key, next);
    return HttpResponse.json(next, {
      status: current ? 200 : 201,
      headers: { ...noStore, ...etag(next.version) },
    });
  }),
  http.delete('/api/v1/plugins/:id/panel-data/:collection/:key', ({ params, request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const id = String(params['id']);
    const missing = panelPlugin(id);
    if (missing) return missing;
    const key = docKey(id, String(params['collection']), String(params['key']));
    const current = panelDocs.get(key);
    if (!current) return problem(404, 'not_found');
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected !== undefined && current.version !== expected) return versionConflict(current);
    panelDocs.delete(key);
    return new HttpResponse(null, { status: 204 });
  }),
];

export const pluginHandlers = [
  ...serviceHandlers,
  // Any signed-in person, guests included: the answer holds ids and states only.
  http.get('/api/v1/plugins/availability', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    // The first-party ids, then the service plugins a test added (with their panels while enabled).
    const added = plugins.filter((p) => services.has(p.id));
    return HttpResponse.json(
      {
        items: [
          ...[...MOCK_PLUGIN_IDS, ...mockInstalled().map((p) => p.id)].map((id) => ({
            id,
            state: overrides.get(id) ?? 'enabled',
          })),
          ...added.map((p) => {
            const state = stateOf(p);
            const panels = state === 'enabled' ? (serviceOf(p.id)?.view.panels ?? []) : [];
            return { id: p.id, state, ...(panels.length > 0 ? { panels } : {}) };
          }),
        ],
      },
      { headers: { 'Cache-Control': 'no-store' } },
    );
  }),
  http.get('/api/v1/plugins', () => {
    const denied = requireAdmin();
    if (denied) return denied;
    return HttpResponse.json({ items: plugins.map(view) }, { headers: noStore });
  }),
  http.get('/api/v1/plugins/:id', ({ params }) => {
    const denied = requireAdmin();
    if (denied) return denied;
    const p = plugins.find((i) => i.id === params['id']);
    return p ? HttpResponse.json(view(p), { headers: noStore }) : problem(404, 'not_found');
  }),
  http.post('/api/v1/plugins/:id\\:enable', ({ request, params }) =>
    act(request, String(params['id']), 'enable'),
  ),
  http.post('/api/v1/plugins/:id\\:disable', ({ request, params }) =>
    act(request, String(params['id']), 'disable'),
  ),
  http.post('/api/v1/plugins/:id\\:remove', ({ request, params }) =>
    act(request, String(params['id']), 'remove'),
  ),
  http.post('/api/v1/plugins/:id\\:purge', ({ request, params }) =>
    act(request, String(params['id']), 'purge'),
  ),
];
