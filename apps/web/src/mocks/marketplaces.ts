import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse } from 'msw';
import { jsonBody, problem } from './http';
import { addMockPlugin, requireAdmin } from './plugins';

/**
 * The mock of the marketplace and install endpoints (PL3b-1, ADR-0115): four fictional
 * marketplaces (built-in, signed, unsigned and local) with plugins of every tier, a preview that
 * answers by the URL typed (`https://git.plugins.example/<name>` is a signed index, a name with
 * `unsigned` is unsigned, `missing`, `bad-signature` and `offline` are refused), and the rules of
 * the install: approve the plan digest, a native plugin needs an admin build, dependencies must be
 * satisfied. A test queues one refusal with `queueMockMarketplaceRefusal`.
 */

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;
type MarketplaceList = Json<Paths['/api/v1/marketplaces']['get']['responses'][200]>;
type MarketplaceView = MarketplaceList['items'][number];
type MarketplacePlugin = Json<
  Paths['/api/v1/marketplaces/{id}/plugins']['get']['responses'][200]
>['items'][number];
type MarketplaceVersion = MarketplacePlugin['versions'][number];
type MarketplacePreview = Json<Paths['/api/v1/marketplaces:preview']['post']['responses'][200]>;
type InstallPlan = Json<Paths['/api/v1/plugins:plan']['post']['responses'][200]>;
type InstallOutcome = Json<Paths['/api/v1/plugins:install']['post']['responses'][200]>;
type PendingBuildItem = Json<
  Paths['/api/v1/marketplaces/{id}/pending-builds']['get']['responses'][200]
>['items'][number];
type MarketplaceUsage = Json<Paths['/api/v1/marketplaces/{id}/usage']['get']['responses'][200]>;
type UsageState = MarketplaceUsage['plugins'][number]['state'];

/** The signing keys of the fixtures. `b` and `c` are what a keys-changed refresh proposes. */
export const MOCK_FINGERPRINTS = {
  a: 'SHA256:q3Zk0m7vT1b8XnH2wLcR5uYd9sEoPjA4fGi6KtVxNhM',
  b: 'SHA256:Hy2dR8cLw0vJb5eQnZ7oUa1tXk4gSmPf9iVrE3lKjDs',
  c: 'SHA256:b7TnW1xQe4yLk9zCpR2vA6oHs0mUdJf8gIiN5aXtYcE',
} as const;
const keyOf = (fingerprint: string) => ({
  fingerprint,
  key: `ssh-ed25519 AAAA${fingerprint.slice(7, 40)} example`,
});

type Lists = Record<string, string[]>;
const NONE: Lists = {
  scopes: [],
  data_classes: [],
  toolsets: [],
  egress: [],
  secrets: [],
  events_publish: [],
  events_consume: [],
  mcp_tools: [],
  jobs: [],
  settings: [],
};
const lists = (over: Lists): Lists => ({ ...NONE, ...over });

interface Dependency {
  id: string;
  required: string;
  installed: string | null;
}
interface MockPlugin {
  entry: Omit<MarketplacePlugin, 'versions' | 'latest_version' | 'installed_version'>;
  name: string;
  versions: MarketplaceVersion[];
  /** The permissions of every version, or of the newest. */
  permissions: Lists;
  /** The permissions of the installed version, for the upgrade diff. */
  installedPermissions?: Lists;
  dependencies: Dependency[];
  installed: string | null;
  /** The state of the installed copy; `enabled` unless a test moves it (usage reads it). */
  state?: UsageState;
  firstParty?: boolean;
}

/** Display names of the plugins the fixtures depend on (the server reads them from its catalog). */
const DEP_NAMES: Record<string, string> = {
  ledger: 'Ledger',
  crm: 'CRM',
  'survey-forms': 'Surveys',
  meetings: 'Meetings',
};

const version = (v: string, over: Partial<MarketplaceVersion> = {}): MarketplaceVersion => ({
  version: v,
  tag: `v${v}`,
  commit: `a1${v.replace(/\W/g, '')}5c3e90b7d41f2a68c05e1b9d37a40c8e2f6b1d`.slice(0, 40),
  sha256:
    `${v.replace(/\W/g, '')}e4b1c09a77d25f3860bd1a94c7e02f58a13d6b09c4e7f21a58d03b96e1c47a2f`.slice(
      0,
      64,
    ),
  yanked: false,
  compatible: true,
  ...over,
});

function plugin(
  id: string,
  name: string,
  o: {
    kind: string;
    tier: string;
    license: string;
    publisher: string;
    description: string;
    versions: MarketplaceVersion[];
    permissions?: Lists;
    installedPermissions?: Lists;
    dependencies?: Dependency[];
    installed?: string | null;
    firstParty?: boolean;
    repository?: string;
  },
): MockPlugin {
  return {
    name,
    entry: {
      id,
      name,
      repository: o.repository ?? `https://git.plugins.example/${id}`,
      subdir: '',
      description: o.description,
      kind: o.kind,
      tier: o.tier,
      license: o.license,
      publisher: o.publisher,
      prefixes: [],
    },
    versions: o.versions,
    permissions: o.permissions ?? NONE,
    ...(o.installedPermissions ? { installedPermissions: o.installedPermissions } : {}),
    dependencies: o.dependencies ?? [],
    installed: o.installed ?? null,
    ...(o.firstParty ? { firstParty: true } : {}),
  };
}

const NOW = '2026-11-23T10:07:00Z';
const view = (
  v: Partial<MarketplaceView> & Pick<MarketplaceView, 'id' | 'name' | 'url'>,
): MarketplaceView => ({
  description: null,
  owner: null,
  ref_name: null,
  subdir: '',
  trust: 'unverified',
  local: false,
  signed: false,
  keys: [],
  plugin_count: 0,
  index_commit: null,
  refreshed_at: null,
  added_at: '2026-11-01T09:00:00Z',
  ...v,
});

interface MockMarketplace {
  view: MarketplaceView;
  plugins: MockPlugin[];
}

function initial(): MockMarketplace[] {
  const first = (id: string, name: string, desc: string, v: string) =>
    plugin(id, name, {
      kind: 'module',
      tier: 'native',
      license: 'First-party',
      publisher: 'Wrapt',
      description: desc,
      versions: [version(v, { tag: null })],
      installed: v,
      firstParty: true,
    });
  const official: MockPlugin[] = [
    first('tasks', 'Tasks', 'The tracker for all work.', '0.1.0'),
    first('notes', 'Notes', 'The knowledge base.', '0.1.0'),
    first('ledger', 'Ledger', 'Money in and out.', '0.1.0'),
    first('survey-forms', 'Surveys', 'Forms and surveys.', '0.2.0'),
  ];
  const acme = (id: string) => `https://git.plugins.example/acme-plugins/${id}`;
  const acmePlugins: MockPlugin[] = [
    plugin('acme.invoice-export', 'Invoice export', {
      kind: 'module',
      tier: 'native',
      license: 'MIT',
      publisher: 'Acme Plugins Co.',
      description: 'Exports invoices to accounting formats and adds an Invoices screen.',
      versions: [version('1.2.0'), version('1.1.0')],
      dependencies: [{ id: 'ledger', required: '>=0.1.0', installed: '0.1.0' }],
      permissions: lists({
        scopes: ['ledger:read', 'files:write'],
        data_classes: ['financial'],
        toolsets: ['ledger-readonly'],
        events_publish: ['invoice.exported'],
        events_consume: ['ledger.entry.created'],
        mcp_tools: ['invoice_export'],
        jobs: ['nightly-export'],
        settings: ['export-format'],
      }),
      repository: acme('invoice-export'),
    }),
    plugin('acme.sales-digest', 'Sales digest pack', {
      kind: 'skill-pack',
      tier: 'content',
      license: 'Apache-2.0',
      publisher: 'Acme Plugins Co.',
      description: 'Skills and a loop template that write the weekly sales digest.',
      versions: [
        version('1.3.0', { compatible: false }),
        version('1.1.0'),
        version('1.0.1', { yanked: true }),
        version('1.0.0'),
      ],
      dependencies: [{ id: 'crm', required: '>=0.1.0', installed: '0.1.0' }],
      installed: '1.0.0',
      installedPermissions: lists({
        scopes: ['crm:read', 'threads:run'],
        data_classes: ['business'],
        toolsets: ['crm-readonly'],
        egress: ['api.mailer.example'],
      }),
      permissions: lists({
        scopes: ['crm:read', 'threads:run', 'notes:write'],
        data_classes: ['business'],
        toolsets: ['crm-readonly', 'notes-write'],
        secrets: ['SLACK_WEBHOOK'],
      }),
      repository: acme('sales-digest'),
    }),
    plugin('acme.dark-ledger', 'Dark Ledger skin', {
      kind: 'skin',
      tier: 'content',
      license: 'Apache-2.0',
      publisher: 'Acme Plugins Co.',
      description: 'A dark, dense skin for finance screens.',
      versions: [version('2.1.0'), version('2.0.0')],
      permissions: lists({ settings: ['density'] }),
      repository: acme('dark-ledger'),
    }),
    plugin('acme.sync-bridge', 'Sync bridge', {
      kind: 'connector',
      tier: 'service',
      license: 'Proprietary',
      publisher: 'Acme Plugins Co.',
      description: 'Runs as its own service and syncs records both ways.',
      versions: [version('0.4.0')],
      permissions: lists({
        scopes: ['crm:write'],
        data_classes: ['personal'],
        egress: ['sync.acme.example'],
        secrets: ['SYNC_TOKEN'],
        events_consume: ['crm.person.updated'],
        jobs: ['sync-pull'],
      }),
      repository: acme('sync-bridge'),
    }),
  ];
  const community: MockPlugin[] = [
    plugin('community.meeting-notes', 'Meeting notes pack', {
      kind: 'skill-pack',
      tier: 'content',
      license: 'MIT',
      publisher: 'Community maintainers',
      description: 'Skills that turn transcripts into notes.',
      versions: [version('0.3.0', { tag: null })],
      dependencies: [
        { id: 'survey-forms', required: '>=0.3.0', installed: '0.2.0' },
        { id: 'meetings', required: '>=0.1.0', installed: '0.1.0' },
      ],
      permissions: lists({
        scopes: ['meetings:read', 'notes:write'],
        data_classes: ['business'],
        toolsets: ['meetings-readonly'],
      }),
    }),
    plugin('community.kanban-skin', 'Kanban skin', {
      kind: 'skin',
      tier: 'content',
      license: 'MIT',
      publisher: 'Community maintainers',
      description: 'Card colours for the Tasks board.',
      versions: [version('1.0.0', { tag: null })],
    }),
  ];
  const mine: MockPlugin[] = [
    plugin('dev.experiment', 'My experiment', {
      kind: 'skill-pack',
      tier: 'content',
      license: 'MIT',
      publisher: 'You',
      description: 'A local pack under development.',
      versions: [version('0.0.1', { tag: null })],
      permissions: lists({ scopes: ['threads:run'] }),
    }),
  ];
  return [
    {
      view: view({
        id: 'official',
        name: 'Official',
        url: 'Built into this Wrapt build',
        trust: 'first-party',
        signed: true,
        owner: { name: 'Wrapt' },
      }),
      plugins: official,
    },
    {
      view: view({
        id: 'acme-plugins',
        name: 'Acme plugins',
        url: 'https://git.plugins.example/acme-plugins',
        ref_name: 'main',
        trust: 'verified',
        signed: true,
        keys: [keyOf(MOCK_FINGERPRINTS.a)],
        index_commit: '4be91c07d2a3f0b18e6d5c4a9b7e3f2d1c0a8b69',
        refreshed_at: '2026-11-22T09:14:00Z',
        owner: { name: 'Acme Plugins Co.' },
      }),
      plugins: acmePlugins,
    },
    {
      view: view({
        id: 'community-misc',
        name: 'Community misc',
        url: 'https://git.community.example/misc',
        index_commit: '9d03aa6e51f8c2b4a7d6e0f3b1c5a8d9e7f2c4b6',
        refreshed_at: '2026-11-19T16:02:00Z',
        owner: { name: 'Community maintainers' },
      }),
      plugins: community,
    },
    {
      view: view({
        id: 'my-marketplace',
        name: 'My marketplace',
        url: 'file:///srv/dev/my-marketplace',
        local: true,
        index_commit: '0c7e2b94a1d6f3e8b5a2c9d0e7f4b1a3c6d8e5f2',
        refreshed_at: '2026-11-23T08:40:00Z',
        owner: { name: 'You' },
      }),
      plugins: mine,
    },
  ];
}

let markets: MockMarketplace[] = initial();
/** Build requests recorded by a native install, newest first (the server keeps them per marketplace). */
let pendingBuilds: PendingBuildItem[] = [];
/** What the next refresh of a marketplace proposes, when its signing keys changed (tests). */
const keysChanged = new Map<string, string[]>();
type Step =
  'preview' | 'add' | 'refresh' | 'remove' | 'usage' | 'pending' | 'plan' | 'install' | 'upgrade';
const queued = new Map<Step, { code: string; details?: unknown; status: number }>();

/** Calls of a step that wait for a release before they answer (tests). */
const held = new Map<Step, Promise<void>>();

export function resetMockMarketplaces(): void {
  markets = initial();
  pendingBuilds = [];
  keysChanged.clear();
  queued.clear();
  held.clear();
}

/** Moves the installed copy of a plugin to a state (tests): `maintenance` still blocks a removal. */
export function setMockMarketplacePluginState(pluginId: string, state: UsageState): void {
  for (const m of markets) {
    for (const p of m.plugins) {
      if (p.entry.id === pluginId) p.state = state;
    }
  }
}

/** The next call of a step waits until the returned function is called (once). */
export function holdMockMarketplace(step: Step): () => void {
  let release: () => void = () => undefined;
  held.set(
    step,
    new Promise<void>((resolve) => {
      release = resolve;
    }),
  );
  return release;
}

const waitHeld = async (step: Step): Promise<void> => {
  const gate = held.get(step);
  if (!gate) return;
  held.delete(step);
  await gate;
};

/** The plugin asks for one more entry in a permission list, so its plan digest changes (tests). */
export function widenMockPlugin(pluginId: string, list: string, entry: string): void {
  for (const m of markets) {
    for (const p of m.plugins) {
      if (p.entry.id === pluginId) {
        p.permissions = { ...p.permissions, [list]: [...(p.permissions[list] ?? []), entry] };
      }
    }
  }
}

/** The next refresh of `id` answers `marketplace_keys_changed` until it carries these fingerprints. */
export function setMockKeysChanged(id: string, fingerprints: string[] | null): void {
  if (fingerprints === null) keysChanged.delete(id);
  else keysChanged.set(id, fingerprints);
}

/** The next call of a step is refused with `code` (once), with `details` when given. */
export function queueMockMarketplaceRefusal(
  step: Step,
  code: string,
  details?: unknown,
  status = 409,
): void {
  queued.set(step, { code, status, ...(details === undefined ? {} : { details }) });
}

const noStore = { 'Cache-Control': 'no-store' };
const PROBLEM_CODE: Record<number, string> = {
  409: 'conflict',
  413: 'payload_too_large',
  422: 'validation_failed',
  503: 'service_unavailable',
};
const refuse = (code: string, details?: unknown, status = 409) =>
  problem(status, PROBLEM_CODE[status] ?? 'conflict', code, {
    module_code: code,
    ...(details === undefined ? {} : { details }),
  } as never);
const takeQueued = (step: Step): Response | undefined => {
  const next = queued.get(step);
  if (!next) return undefined;
  queued.delete(step);
  return refuse(next.code, next.details, next.status);
};

const latestOf = (p: MockPlugin) => p.versions.find((v) => !v.yanked && v.compatible)?.version;
const catalog = (p: MockPlugin): MarketplacePlugin => ({
  ...p.entry,
  latest_version: latestOf(p) ?? null,
  installed_version: p.installed,
  versions: p.versions,
});
const sameSet = (a: readonly string[], b: readonly string[]) =>
  a.length === b.length && [...a].sort().join('\n') === [...b].sort().join('\n');
const str = (v: unknown): string | undefined => (typeof v === 'string' && v !== '' ? v : undefined);
const strings = (v: unknown): string[] =>
  Array.isArray(v) ? (v as unknown[]).filter((x): x is string => typeof x === 'string') : [];

function hash(input: string): string {
  let h = 7;
  for (const ch of input) h = (h * 31 + ch.charCodeAt(0)) >>> 0;
  return `${h.toString(16).padStart(8, '0')}${((h * 2654435761) >>> 0).toString(16).padStart(8, '0')}`;
}

/** The two plugins every newly added fictional marketplace lists. */
const samplePlugins = (): MockPlugin[] => initial()[2]?.plugins ?? [];

/** `>=a.b.c` against an installed `a.b.c`; the only range form the fixtures use. */
function meetsRange(required: string, installed: string | null): boolean {
  if (installed === null) return false;
  const nums = (v: string) =>
    v
      .replace(/^[^\d]*/, '')
      .split('.')
      .map(Number);
  const r = nums(required);
  const i = nums(installed);
  for (let n = 0; n < 3; n += 1) {
    if ((i[n] ?? 0) !== (r[n] ?? 0)) return (i[n] ?? 0) > (r[n] ?? 0);
  }
  return true;
}

/** The preview a typed URL gives. */
function previewFor(url: string): MarketplacePreview | { refuse: string; status?: number } {
  if (!/^(https:\/\/|ssh:\/\/|git@)/.test(url)) return { refuse: 'source_not_allowed' };
  if (url.includes('missing')) return { refuse: 'index_missing' };
  if (url.includes('bad-signature')) return { refuse: 'index_signature_invalid' };
  if (url.includes('offline')) return { refuse: 'fetch_failed', status: 503 };
  const slug = url.replace(/\/+$/, '').split(/[/:]/).pop() ?? 'marketplace';
  const unsigned = url.includes('unsigned');
  const title = slug
    .split('-')
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
    .join(' ');
  return {
    id: slug,
    name: title,
    description: 'Plugins from a git repository.',
    owner: { name: 'Example Publisher' },
    url,
    local: false,
    index_commit: '7a31c0de9b4444444444444444444444444444ff',
    signed: !unsigned,
    keys: unsigned ? [] : [keyOf(MOCK_FINGERPRINTS.a)],
    plugins: samplePlugins().map(catalog),
  };
}

const STEPS = [
  'Check out the repository at the pinned commit and copy it into the Wrapt source tree.',
  'Verify the content hash: the archive of the pinned commit must have the sha256 shown.',
  "Read the plugin's permissions and the reviewed plan once more; the build grants what the manifest declares.",
  'Run `cargo xtask plugin-lock`, then `cargo xtask plugin-wiring`, then `cargo xtask plugin-check`.',
  'Build the images and deploy them; the plugin appears as a first-party build plugin after the migration runs.',
];

function plan(
  m: MockMarketplace,
  p: MockPlugin,
  requested: string | undefined,
): InstallPlan | Response {
  if (p.firstParty || m.view.trust === 'first-party') return refuse('first_party_managed');
  const chosen = requested ?? latestOf(p);
  const v = p.versions.find((x) => x.version === chosen);
  if (!v) return refuse('version_not_found');
  if (v.yanked) return refuse('version_yanked');
  if (!v.compatible) return refuse('version_incompatible');
  if (m.view.signed && v.tag === null) return refuse('tag_missing');
  const upgrade = p.installed !== null;
  const diff = upgrade && p.installedPermissions ? p.installedPermissions : null;
  const changed: Record<string, { added: string[]; removed: string[] }> = {};
  if (diff) {
    for (const key of Object.keys(p.permissions)) {
      const now = p.permissions[key] ?? [];
      const before = diff[key] ?? [];
      const added = now.filter((x) => !before.includes(x));
      const removed = before.filter((x) => !now.includes(x));
      if (added.length > 0 || removed.length > 0) changed[key] = { added, removed };
    }
  }
  const widened = Object.values(changed).some((d) => d.added.length > 0);
  return {
    marketplace: m.view.id,
    plugin_id: p.entry.id,
    name: p.name,
    version: v.version,
    commit: v.commit,
    sha256: v.sha256,
    tier: p.entry.tier,
    kind: p.entry.kind,
    signature: {
      marketplace_signed: m.view.signed,
      tag: v.tag ?? null,
      tag_signature_verified: m.view.signed && v.tag !== null,
    },
    permissions: p.permissions,
    dependencies: p.dependencies.map((d) => ({
      id: d.id,
      name: DEP_NAMES[d.id] ?? d.id,
      required: d.required,
      installed: d.installed,
      satisfied: meetsRange(d.required, d.installed),
    })),
    installed_version: p.installed,
    permission_diff: diff ? { lists: changed } : null,
    widened,
    requires_approval: !upgrade || widened,
    plan_digest: hash(
      `${p.entry.id}${v.version}${v.commit}${v.sha256}${JSON.stringify(p.permissions)}`,
    ),
    outcome: p.entry.tier === 'native' ? 'needs_admin_build' : 'installable',
    build_steps: p.entry.tier === 'native' ? STEPS : [],
  };
}

function find(marketId: string, pluginId?: string) {
  const m = markets.find((x) => x.view.id === marketId);
  const p = pluginId === undefined ? undefined : m?.plugins.find((x) => x.entry.id === pluginId);
  return { m, p };
}

function install(
  m: MockMarketplace,
  p: MockPlugin,
  body: Record<string, unknown>,
  upgrade: boolean,
): Response {
  const planned = plan(m, p, str(body['version']));
  if (planned instanceof Response) return planned;
  if (!upgrade && p.installed !== null) return refuse('plugin_id_taken');
  if (upgrade && p.installed === null) return refuse('plugin_invalid_state');
  if (planned.tier === 'service') return refuse('service_tier_unsupported');
  const bad = planned.dependencies.filter((d) => !d.satisfied);
  if (bad.length > 0) return refuse('plugin_dependency_missing', { dependencies: bad });
  if (planned.requires_approval && body['approve'] !== planned.plan_digest)
    return refuse('permission_review_required', planned);
  if (planned.tier === 'native') {
    const requestedAt = new Date().toISOString();
    const pending = {
      plugin_id: planned.plugin_id,
      version: planned.version,
      marketplace: m.view.id,
      commit: planned.commit,
      sha256: planned.sha256,
      requested_at: requestedAt,
    };
    // One request per plugin and version: the same one replaces the older (the server's upsert).
    pendingBuilds = [
      { ...pending, name: planned.name, instructions: STEPS },
      ...pendingBuilds.filter(
        (x) =>
          !(
            x.marketplace === m.view.id &&
            x.plugin_id === pending.plugin_id &&
            x.version === pending.version
          ),
      ),
    ];
    const out: InstallOutcome = {
      outcome: 'needs_admin_build',
      instructions: STEPS,
      pending,
    };
    return HttpResponse.json(out, { headers: noStore });
  }
  p.installed = planned.version;
  p.installedPermissions = p.permissions;
  const row = {
    id: planned.plugin_id,
    name: planned.name,
    version: planned.version,
    tier: planned.tier,
    kind: planned.kind,
    state: 'enabled' as const,
    removable: true,
    core: false,
    requires: planned.dependencies.map((d) => d.id),
    marketplace: m.view.id,
    updated_at: new Date().toISOString(),
  };
  addMockPlugin(row);
  const out: InstallOutcome = { outcome: 'installed', plugin: row };
  return HttpResponse.json(out, { headers: noStore });
}

/** What blocks removing a marketplace: every installed plugin of it that was not purged. */
const blockersOf = (m: MockMarketplace): MarketplaceUsage['plugins'] =>
  m.plugins
    .filter((p) => p.installed !== null && !p.firstParty && p.state !== 'purged')
    .map((p) => ({
      plugin_id: p.entry.id,
      name: p.name,
      version: p.installed ?? '',
      state: p.state ?? 'enabled',
    }));
const usageOf = (m: MockMarketplace): MarketplaceUsage => {
  const firstParty = m.view.trust === 'first-party';
  const plugins = firstParty ? [] : blockersOf(m);
  return {
    first_party: firstParty,
    plugins,
    pending_builds: pendingBuilds.filter((x) => x.marketplace === m.view.id).length,
    removable: !firstParty && plugins.length === 0,
  };
};

const countOf = (m: MockMarketplace): MarketplaceView => ({
  ...m.view,
  plugin_count: m.plugins.length,
});
const gate = (request?: Request): Response | undefined => requireAdmin(request);

export const marketplaceHandlers = [
  http.get('/api/v1/marketplaces', () => {
    const denied = gate();
    if (denied) return denied;
    return HttpResponse.json({ items: markets.map(countOf) }, { headers: noStore });
  }),
  http.get('/api/v1/marketplaces/:id', ({ params }) => {
    const denied = gate();
    if (denied) return denied;
    const { m } = find(String(params['id']));
    return m ? HttpResponse.json(countOf(m), { headers: noStore }) : problem(404, 'not_found');
  }),
  http.get('/api/v1/marketplaces/:id/plugins', ({ params }) => {
    const denied = gate();
    if (denied) return denied;
    const { m } = find(String(params['id']));
    return m
      ? HttpResponse.json({ items: m.plugins.map(catalog) }, { headers: noStore })
      : problem(404, 'not_found');
  }),
  http.get('/api/v1/marketplaces/:id/pending-builds', ({ params }) => {
    const denied = gate();
    if (denied) return denied;
    const queuedRefusal = takeQueued('pending');
    if (queuedRefusal) return queuedRefusal;
    const { m } = find(String(params['id']));
    return m
      ? HttpResponse.json(
          { items: pendingBuilds.filter((x) => x.marketplace === m.view.id) },
          { headers: noStore },
        )
      : problem(404, 'not_found');
  }),
  http.get('/api/v1/marketplaces/:id/usage', async ({ params }) => {
    const denied = gate();
    if (denied) return denied;
    await waitHeld('usage');
    const queuedRefusal = takeQueued('usage');
    if (queuedRefusal) return queuedRefusal;
    const { m } = find(String(params['id']));
    return m ? HttpResponse.json(usageOf(m), { headers: noStore }) : problem(404, 'not_found');
  }),
  http.post('/api/v1/marketplaces\\:preview', async ({ request }) => {
    const denied = gate(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    await waitHeld('preview');
    const queuedRefusal = takeQueued('preview');
    if (queuedRefusal) return queuedRefusal;
    const url = str(body['url']);
    if (url === undefined) return problem(422, 'validation_failed');
    const found = previewFor(url.trim());
    return 'refuse' in found
      ? refuse(found.refuse, undefined, found.status)
      : HttpResponse.json(found, { headers: noStore });
  }),
  http.post('/api/v1/marketplaces', async ({ request }) => {
    const denied = gate(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const queuedRefusal = takeQueued('add');
    if (queuedRefusal) return queuedRefusal;
    const url = str(body['url']);
    if (url === undefined) return problem(422, 'validation_failed');
    const found = previewFor(url.trim());
    if ('refuse' in found) return refuse(found.refuse, undefined, found.status);
    const fingerprints = found.keys.map((k) => k.fingerprint);
    const approved = strings(body['approved_fingerprints']);
    if (fingerprints.length === 0) {
      if (body['accept_unsigned'] !== true || approved.length > 0)
        return refuse('marketplace_keys_not_approved');
    } else if (!sameSet(approved, fingerprints)) {
      return refuse('marketplace_keys_not_approved', { fingerprints });
    }
    const existing = markets.find((x) => x.view.id === found.id);
    if (existing && existing.view.url !== found.url) return refuse('marketplace_id_taken');
    if (existing) return HttpResponse.json(countOf(existing), { headers: noStore });
    const created: MockMarketplace = {
      view: view({
        id: found.id,
        name: found.name,
        url: found.url,
        ref_name: str(body['ref_name']) ?? null,
        subdir: str(body['subdir']) ?? '',
        trust: fingerprints.length > 0 ? 'verified' : 'unverified',
        signed: fingerprints.length > 0,
        keys: found.keys,
        index_commit: found.index_commit,
        refreshed_at: new Date().toISOString(),
        owner: found.owner ?? null,
        added_at: new Date().toISOString(),
      }),
      plugins: samplePlugins(),
    };
    markets = [...markets, created];
    return HttpResponse.json(countOf(created), { headers: noStore });
  }),
  http.post('/api/v1/marketplaces/:id\\:refresh', async ({ request, params }) => {
    const denied = gate(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const queuedRefusal = takeQueued('refresh');
    if (queuedRefusal) return queuedRefusal;
    const id = String(params['id']);
    const { m } = find(id);
    if (!m) return problem(404, 'not_found');
    if (m.view.trust === 'first-party') return refuse('first_party_managed');
    const proposed = keysChanged.get(id);
    if (proposed) {
      if (!sameSet(strings(body['approved_fingerprints']), proposed))
        return refuse('marketplace_keys_changed', { fingerprints: proposed });
      m.view = { ...m.view, keys: proposed.map(keyOf) };
      keysChanged.delete(id);
    }
    m.view = { ...m.view, refreshed_at: NOW };
    return HttpResponse.json(countOf(m), { headers: noStore });
  }),
  http.post('/api/v1/marketplaces/:id\\:remove', ({ request, params }) => {
    const denied = gate(request);
    if (denied) return denied;
    const queuedRefusal = takeQueued('remove');
    if (queuedRefusal) return queuedRefusal;
    const { m } = find(String(params['id']));
    if (!m) return problem(404, 'not_found');
    if (m.view.trust === 'first-party') return refuse('first_party_managed');
    if (blockersOf(m).length > 0) return refuse('marketplace_in_use');
    pendingBuilds = pendingBuilds.filter((x) => x.marketplace !== m.view.id);
    markets = markets.filter((x) => x !== m);
    return new HttpResponse(null, { status: 204 });
  }),
  http.post('/api/v1/plugins\\:plan', async ({ request }) => {
    const denied = gate(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    await waitHeld('plan');
    const queuedRefusal = takeQueued('plan');
    if (queuedRefusal) return queuedRefusal;
    const { m, p } = find(String(body['marketplace']), String(body['id']));
    if (!m || !p) return problem(404, 'not_found');
    const planned = plan(m, p, str(body['version']));
    return planned instanceof Response ? planned : HttpResponse.json(planned, { headers: noStore });
  }),
  http.post('/api/v1/plugins\\:install', async ({ request }) => {
    const denied = gate(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const queuedRefusal = takeQueued('install');
    if (queuedRefusal) return queuedRefusal;
    const { m, p } = find(String(body['marketplace']), String(body['id']));
    if (!m || !p) return problem(404, 'not_found');
    return install(m, p, body, false);
  }),
  http.post('/api/v1/plugins/:id\\:upgrade', async ({ request, params }) => {
    const denied = gate(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const queuedRefusal = takeQueued('upgrade');
    if (queuedRefusal) return queuedRefusal;
    const id = String(params['id']);
    const m = markets.find((x) => x.plugins.some((p) => p.entry.id === id && p.installed !== null));
    const p = m?.plugins.find((x) => x.entry.id === id);
    if (!m || !p) return problem(404, 'not_found');
    return install(m, p, body, true);
  }),
];

/** The fixture list of `GET /api/v1/marketplaces` (four marketplaces), for stories. */
export const mockMarketplaceList = (): MarketplaceList => ({
  items: initial().map(countOf),
});

/** The fixture of `GET /api/v1/marketplaces/{id}/plugins`, for stories. */
export const mockMarketplacePlugins = (id: string): { items: MarketplacePlugin[] } => ({
  items: (initial().find((m) => m.view.id === id)?.plugins ?? []).map(catalog),
});

/** The fixture plan of one plugin of a marketplace (the newest installable version), or null. */
export function mockInstallPlan(
  marketplaceId: string,
  pluginId: string,
  requested?: string,
): InstallPlan | null {
  const m = initial().find((x) => x.view.id === marketplaceId);
  const p = m?.plugins.find((x) => x.entry.id === pluginId);
  if (!m || !p) return null;
  const planned = plan(m, p, requested);
  return planned instanceof Response ? null : planned;
}
