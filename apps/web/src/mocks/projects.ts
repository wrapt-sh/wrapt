import type { ProblemDocument } from '@wrapt/api-client/query';
import { http, HttpResponse, type HttpHandler } from 'msw';
import type {
  ProjectList,
  ProjectMember,
  ProjectModuleList,
  ProjectModuleState,
  ProjectResourceBinding,
  ProjectRole,
  WorkspaceProject,
} from '@/shell/projects/api';
import type { BootstrapProject } from '@/shell/projects/store';
import { MOCK_MODULES, MOCK_USERS, findMockUser } from './fixtures';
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
 * The mock of the Projects registry (PJ1a, ADR-0112): list, read (the slug, an old slug or the id),
 * create, patch with `If-Match`, archive and restore, currency, members, module switches,
 * resource bindings and `:activateIsolation`, with the rules the server enforces (reserved and
 * taken slugs, taken names, the first-project rule while isolation is off, the last admin, one
 * Stripe account in one project). A person who is not a member and no workspace admin gets `404`
 * for everything of the project, the members list included: nothing leaks who is in it.
 *
 * By default isolation is off and one "Default" project holds every mock person, so every
 * existing screen and test is unchanged. Tests and the visual spec seed more with
 * `seedProjects` / `seedMockupProjects` and switch isolation with `setIsolation`.
 */

const noStore = { 'Cache-Control': 'no-store' };
const NOW = '2026-11-01T09:00:00Z';

/** The switchable modules of the mock app: the registry's module ids. */
export const MOCK_SWITCHABLE_MODULES: readonly string[] = MOCK_MODULES;

/** The words a slug may not be (ADR-0112; `rules.rs` of the server). */
export const MOCK_RESERVED_SLUGS: readonly string[] = [
  'ab',
  'all',
  'admin',
  'ai',
  'analytics',
  'api',
  'assets',
  'auth',
  'boards',
  'bootstrap',
  'campaigns',
  'comments',
  'console',
  'crm',
  'dashboards',
  'docs',
  'experiments',
  'files',
  'health',
  'home',
  'inbox',
  'integrations',
  'invite',
  'join',
  'loops',
  'login',
  'logout',
  'mail',
  'mcp',
  'meetings',
  'new',
  'notes',
  'notifications',
  'onboarding',
  'outreach',
  'plugins',
  'product',
  'projects',
  'r',
  'realtime',
  'reset',
  'review',
  'revenue',
  'search',
  'settings',
  'signup',
  'static',
  'tasks',
  'threads',
  'ws',
  'web',
  'welcome',
  'www',
];

const SLUG_FORMAT = /^[a-z][a-z0-9-]{1,39}$/;
const KIND_FORMAT = /^[a-z][a-z0-9_]{1,39}$/;
const REPO_FORMAT = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?\/[A-Za-z0-9._-]{1,100}$/;
const EXCLUSIVE_KINDS = ['stripe_account'];

export const MOCK_DEFAULT_PROJECT_ID = '019a0000-0000-7000-8000-000000000001';
const projectId = (n: number): string =>
  `019a0000-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;
const bindingId = (n: number): string =>
  `019a0001-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;

type ModuleSetup = NonNullable<ProjectModuleState['setup']>;

interface MockProject {
  project: WorkspaceProject;
  /** Slugs the project had before a rename; they keep resolving. */
  oldSlugs: string[];
  members: ProjectMember[];
  /** Explicit module switches; a module with no entry is on. */
  modules: Record<string, { enabled: boolean; changed_at: string; changed_by: string | null }>;
  /** How a module's setup ended; a module with no entry was never set up here. */
  setups: Record<string, ModuleSetup>;
  resources: ProjectResourceBinding[];
  /** What blocks a currency change without acknowledgement (a module holding amounts), or ''. */
  amounts: string;
}

interface MockProjects {
  isolation: boolean;
  projects: MockProject[];
  nextBinding: number;
  /** `ok`: guards report; `missing`: `409 projects.currency_guards_missing`. */
  guards: 'ok' | 'missing';
}

/** The fixtures' projects are in use, so nobody is asked to set anything up. */
const everySetupDone = (): Record<string, ModuleSetup> =>
  Object.fromEntries(MOCK_SWITCHABLE_MODULES.map((id) => [id, 'done']));

const setupOf = (rec: MockProject, id: string): { setup?: ModuleSetup } => {
  const setup = rec.setups[id];
  return setup === undefined ? {} : { setup };
};

function defaultMembers(projectIdValue: string): ProjectMember[] {
  const seen = new Set<string>();
  return MOCK_USERS.filter((u) => {
    if (u.status !== 'active' || seen.has(u.user.id)) return false;
    seen.add(u.user.id);
    return true;
  }).map((u) => ({
    project_id: projectIdValue,
    user_id: u.user.id,
    role: u.role === 'admin' ? 'admin' : 'member',
    added_at: NOW,
    added_by: null,
  }));
}

function initial(): MockProjects {
  return {
    isolation: false,
    nextBinding: 1,
    guards: 'ok',
    projects: [
      {
        project: {
          id: MOCK_DEFAULT_PROJECT_ID,
          slug: 'default',
          name: 'Default',
          description:
            'The first project: all the data that existed before projects. Rename it any time.',
          currency: 'USD',
          status: 'active',
          created_at: NOW,
          updated_at: NOW,
          version: 1,
        },
        oldSlugs: [],
        members: defaultMembers(MOCK_DEFAULT_PROJECT_ID),
        modules: {},
        setups: everySetupDone(),
        resources: [],
        amounts: '',
      },
    ],
  };
}

const mock: MockProjects = initial();

/** Back to isolation off and the one Default project (tests). */
export function resetMockProjects(): void {
  Object.assign(mock, initial());
}

/** Tests and the visual spec: nobody has set `module` up in any project, and the bootstrap lists it. */
export function openMockModuleSetup(module: string): void {
  for (const rec of mock.projects) {
    rec.modules = {
      ...rec.modules,
      [module]: rec.modules[module] ?? { enabled: true, changed_at: NOW, changed_by: null },
    };
    rec.setups = Object.fromEntries(Object.entries(rec.setups).filter(([id]) => id !== module));
  }
}

/** How the setup of `module` ended in the project (tests read it). */
export const mockModuleSetup = (slug: string, module: string): ModuleSetup | undefined =>
  find(slug)?.setups[module];

/** Tests and the visual spec: switch isolation (`bootstrap.isolation`). */
export function setIsolation(on: boolean): void {
  mock.isolation = on;
}

/** Whether project isolation is on (the server reads every module's rows as Default while off). */
export function isMockIsolationOn(): boolean {
  return mock.isolation;
}

/** Tests: whether the module currency guards report (`missing` answers 409 on a currency change). */
export function setMockCurrencyGuards(mode: 'ok' | 'missing'): void {
  mock.guards = mode;
}

/** What a test or the visual spec seeds for one project. */
export interface SeedProject {
  slug: string;
  name: string;
  description?: string;
  currency?: string;
  status?: 'active' | 'archived';
  /** Module switches; a module not listed is on. Listed modules appear in the bootstrap. */
  modules?: Record<string, boolean>;
  /** Mock user ids with their role. */
  members?: readonly { user_id: string; role: ProjectRole }[];
  /** `owner/name` and its base branch. */
  repos?: readonly (readonly [repo: string, base: string])[];
  /** Other bindings: kind, external id, label. */
  resources?: readonly (readonly [kind: string, external_id: string, label: string | null])[];
  oldSlugs?: readonly string[];
  /** Why a currency change needs acknowledgement ("priced deals"); empty: it does not. */
  amounts?: string;
}

/**
 * Replaces every project with `list` (the first one is the Default project, with the id the
 * bootstrap mock uses). Members default to every active mock person as members.
 */
export function seedProjects(list: readonly SeedProject[]): void {
  mock.projects = list.map((seed, index) => {
    const id = projectId(index + 1);
    const stamp = NOW;
    const resources: ProjectResourceBinding[] = [];
    const bind = (kind: string, externalId: string, label: string | null, config: object) => {
      resources.push({
        id: bindingId(mock.nextBinding++),
        project_id: id,
        kind,
        external_id: externalId,
        label,
        config: config as Record<string, never>,
        created_at: stamp,
        created_by: null,
        version: 1,
      });
    };
    for (const [repo, base] of seed.repos ?? [])
      bind('github_repo', repo, null, { base_branch: base });
    for (const [kind, externalId, label] of seed.resources ?? []) bind(kind, externalId, label, {});
    return {
      project: {
        id,
        slug: seed.slug,
        name: seed.name,
        description: seed.description ?? '',
        currency: seed.currency ?? 'USD',
        status: seed.status ?? 'active',
        ...(seed.status === 'archived' ? { archived_at: stamp } : {}),
        created_at: stamp,
        updated_at: stamp,
        version: 1,
      },
      oldSlugs: [...(seed.oldSlugs ?? [])],
      // One entry per person, as the server's (project_id, user_id) key: a later entry wins.
      members: seed.members
        ? [...new Map(seed.members.map((m) => [m.user_id, m] as const)).values()].map((m) => ({
            project_id: id,
            user_id: m.user_id,
            role: m.role,
            added_at: stamp,
            added_by: null,
          }))
        : defaultMembers(id),
      modules: Object.fromEntries(
        Object.entries(seed.modules ?? {}).map(([k, enabled]) => [
          k,
          { enabled, changed_at: stamp, changed_by: null },
        ]),
      ),
      setups: everySetupDone(),
      resources,
      amounts: seed.amounts ?? '',
    };
  });
}

const person = (index: number): string => MOCK_USERS[index]?.user.id ?? '';
const allOn = (): Record<string, boolean> =>
  Object.fromEntries(MOCK_SWITCHABLE_MODULES.map((m) => [m, true]));
const off = (...ids: string[]): Record<string, boolean> => ({
  ...allOn(),
  ...Object.fromEntries(ids.map((m) => [m, false])),
});

/**
 * The four projects of `mockup/projects.js` (fictional people from the mock users: Maya Lind,
 * Tom Becker, Ines Moreau, Omar Haddad, Tomasz Nowak, Priya Rao): Default, Halcyon, Fernhill and
 * the archived Orchard. Turns isolation on.
 */
export function mockupProjects(): SeedProject[] {
  const [maya, tom, ines, omar, tomasz, priya] = [0, 1, 3, 4, 6, 7].map(person) as [
    string,
    string,
    string,
    string,
    string,
    string,
  ];
  return [
    {
      slug: 'default',
      name: 'Default',
      description:
        'The first project: all the data that existed before projects. Rename it any time.',
      currency: 'USD',
      modules: allOn(),
      repos: [
        ['acme/core', 'main'],
        ['acme/acme-website', 'main'],
        ['acme/wrapt', 'main'],
      ],
      members: [
        { user_id: maya, role: 'admin' },
        { user_id: tom, role: 'admin' },
        { user_id: ines, role: 'member' },
        { user_id: omar, role: 'member' },
        { user_id: tomasz, role: 'member' },
        { user_id: priya, role: 'member' },
      ],
      resources: [
        ['stripe_account', 'acct_default_live', 'Default Co. (live)'],
        ['web_property', 'acme.example', null],
        ['web_property', 'app.acme.example', null],
        ['event_source', 'app-sdk', 'App (SDK)'],
        ['ad_account', 'gads-120-555-0101', 'Google Ads 120-555-0101'],
      ],
      amounts: 'priced deals and Campaigns spend',
    },
    {
      slug: 'halcyon',
      name: 'Halcyon',
      description: 'Revenue operations for finance teams. A second product with its own pricing.',
      currency: 'EUR',
      modules: off('meetings', 'boards', 'loops', 'ab', 'campaigns', 'revenue'),
      repos: [['acme/halcyon', 'main']],
      members: [
        { user_id: maya, role: 'member' },
        { user_id: omar, role: 'admin' },
        { user_id: tomasz, role: 'member' },
        { user_id: priya, role: 'member' },
      ],
      resources: [['web_property', 'halcyon.example', null]],
      amounts: 'priced deals',
    },
    {
      slug: 'fernhill',
      name: 'Fernhill',
      description: 'Internal tooling product, in early discovery.',
      currency: 'GBP',
      modules: off('meetings', 'boards', 'loops', 'ab', 'campaigns', 'revenue', 'product', 'web'),
      members: [
        { user_id: tom, role: 'admin' },
        { user_id: ines, role: 'member' },
      ],
    },
    {
      slug: 'orchard',
      name: 'Orchard',
      description: 'A closed experiment. Read-only; its data is kept.',
      currency: 'USD',
      status: 'archived',
      modules: allOn(),
      members: [{ user_id: maya, role: 'admin' }],
    },
  ];
}

/** Tests and the visual spec: the mockup's four projects, isolation on. */
export function seedMockupProjects(): void {
  seedProjects(mockupProjects());
  mock.isolation = true;
}

/**
 * A person's role in a project. While isolation is off every person is a member of the first
 * project (ADR-0112), whoever the list names.
 */
function roleIn(rec: MockProject, userId: string): ProjectRole | undefined {
  const named = rec.members.find((m) => m.user_id === userId)?.role;
  if (named !== undefined) return named;
  return !mock.isolation && rec === mock.projects[0] ? 'member' : undefined;
}

// ------------------------------------------------------------------------------ the bootstrap

/**
 * `bootstrap.isolation` and `bootstrap.projects` of the caller: a workspace admin sees every
 * active project as `admin`, anybody else the active projects they are a member of. A project with
 * explicit module switches lists them; one without lists none (every module on).
 */
export function mockProjectsBootstrap(
  userId: string,
  workspaceRole: string,
): { isolation: boolean; projects: BootstrapProject[] } {
  const admin = workspaceRole === 'admin';
  const projects: BootstrapProject[] = [];
  for (const rec of mock.projects) {
    if (rec.project.status !== 'active') continue;
    const mine = roleIn(rec, userId);
    if (!admin && !mine) continue;
    projects.push({
      id: rec.project.id,
      slug: rec.project.slug,
      name: rec.project.name,
      currency: rec.project.currency,
      role: admin ? 'admin' : (mine ?? 'member'),
      modules: Object.entries(rec.modules).map(([id, s]) => ({
        id,
        enabled: s.enabled,
        ...setupOf(rec, id),
      })),
    });
  }
  return { isolation: mock.isolation, projects };
}

// ------------------------------------------------------------------------------------ helpers

type Params = Record<string, string | readonly string[] | undefined>;
const text = (params: Params, key: string): string => {
  const value = params[key];
  const first = typeof value === 'string' ? value : (value?.[0] ?? '');
  return decodeURIComponent(first);
};

const notFound = () => problem(404, 'not_found', 'Not found');
const forbidden = () => problem(403, 'forbidden', 'This request was refused');
const extra = (value: Record<string, unknown>) => value as unknown as Partial<ProblemDocument>;
const moduleProblem = (
  status: number,
  code: string,
  moduleCode: string,
  title: string,
  more: Record<string, unknown> = {},
) => problem(status, code, title, extra({ module_code: moduleCode, ...more }));
const invalid = (pointer: string, code: string, message: string) =>
  problem(422, 'validation_failed', message, { errors: [{ pointer, code, message }] });

function find(key: string): MockProject | undefined {
  return mock.projects.find(
    (p) => p.project.slug === key || p.project.id === key || p.oldSlugs.includes(key),
  );
}

/** The current slug of a project given by slug, old slug or id (the runner choices mock); `undefined` when unknown. */
export function mockProjectSlug(key: string): string | undefined {
  return find(key)?.project.slug;
}

/**
 * The `github_repo` bindings of a project by slug, old slug or id, for the Threads mock's repo
 * picker (`GET /threads/repos?project=`); `undefined` for an unknown project.
 */
export function mockProjectRepos(key: string): { repo: string; base_branch: string }[] | undefined {
  const rec = find(key);
  if (!rec) return undefined;
  return rec.resources
    .filter((r) => r.kind === 'github_repo')
    .map((r) => {
      const base = (r.config as Record<string, unknown>)['base_branch'];
      return { repo: r.external_id, base_branch: typeof base === 'string' ? base : 'main' };
    });
}

/**
 * A project by slug, old slug or id for the Meetings mock's share (PJ4S): its chip, whether Meetings
 * is on in it, whether it is active and whether `userId` has a role in it; `undefined` when unknown.
 */
export function mockProjectForShare(
  key: string,
  userId: string,
):
  | {
      id: string;
      slug: string;
      name: string;
      meetingsOn: boolean;
      active: boolean;
      member: boolean;
    }
  | undefined {
  const rec = find(key);
  if (!rec) return undefined;
  return {
    id: rec.project.id,
    slug: rec.project.slug,
    name: rec.project.name,
    meetingsOn: rec.modules['meetings']?.enabled !== false,
    active: rec.project.status === 'active',
    member: roleIn(rec, userId) !== undefined,
  };
}

/** The user ids that administer a project (slug, old slug or id), for the Threads mock's writes. */
export function mockProjectAdmins(key: string): string[] {
  return (find(key)?.members ?? []).filter((m) => m.role === 'admin').map((m) => m.user_id);
}

/** The caller's standing in a project: `null` when they may not see it. */
function standing(auth: Authed, rec: MockProject): 'workspace_admin' | ProjectRole | null {
  if (roleOf(auth) === 'admin') return 'workspace_admin';
  return roleIn(rec, auth.user.user.id) ?? null;
}

type Resolved = { rec: MockProject; auth: Authed; stand: 'workspace_admin' | ProjectRole };

/** A visible project, or `404`. */
function visible(auth: Authed, key: string): Resolved | Response {
  const rec = find(key);
  const stand = rec ? standing(auth, rec) : null;
  return rec && stand ? { rec, auth, stand } : notFound();
}

/** A visible project the caller manages (project admin or workspace admin), or `404`/`403`. */
function manageable(auth: Authed, key: string): Resolved | Response {
  const found = visible(auth, key);
  if (found instanceof Response) return found;
  return found.stand === 'member' ? forbidden() : found;
}

function writable(rec: MockProject): Response | undefined {
  return rec.project.status === 'archived'
    ? moduleProblem(409, 'project.archived', 'project.archived', 'The project is archived')
    : undefined;
}

const isolationOff = () =>
  problem(409, 'projects.isolation_off', 'Project isolation is off', {
    detail: 'Projects are still being prepared for this workspace.',
  });

/** Writes need the CSRF token; reads only a session. */
function read(
  fn: (auth: Authed) => Response | Promise<Response>,
): () => Response | Promise<Response> {
  return () => {
    const auth = authenticate();
    return auth instanceof Response ? auth : fn(auth);
  };
}
function write(
  request: Request,
  fn: (auth: Authed) => Response | Promise<Response>,
): Response | Promise<Response> {
  const auth = authenticateUnsafe(request);
  return auth instanceof Response ? auth : fn(auth);
}

const touch = (rec: MockProject): void => {
  rec.project = {
    ...rec.project,
    version: rec.project.version + 1,
    updated_at: new Date().toISOString(),
  };
};
const withEtag = (rec: MockProject, status = 200) =>
  HttpResponse.json(rec.project, { status, headers: { ...etag(rec.project.version), ...noStore } });

function checkSlug(slug: unknown, self?: MockProject): Response | undefined {
  if (typeof slug !== 'string' || !SLUG_FORMAT.test(slug))
    return invalid(
      '/slug',
      'invalid_slug',
      'A slug is 2 to 40 characters: a lowercase letter, then lowercase letters, digits or hyphens',
    );
  if (MOCK_RESERVED_SLUGS.includes(slug))
    return invalid(
      '/slug',
      'reserved_slug',
      'This word is reserved for a route of the application',
    );
  const other = find(slug);
  if (other && other !== self)
    return moduleProblem(409, 'conflict', 'projects.taken', 'The slug is taken');
  return undefined;
}
function checkName(name: unknown, self?: MockProject): Response | undefined {
  if (typeof name !== 'string' || name.trim().length < 1 || name.trim().length > 120)
    return invalid('/name', 'invalid_name', 'A name is 1 to 120 characters');
  const lower = name.trim().toLowerCase();
  if (mock.projects.some((p) => p !== self && p.project.name.toLowerCase() === lower))
    return moduleProblem(409, 'conflict', 'projects.taken', 'The name is taken');
  return undefined;
}
const currencyOk = (c: unknown): c is string => typeof c === 'string' && /^[A-Z]{3}$/.test(c);

function moduleState(rec: MockProject, id: string): ProjectModuleState {
  const s = rec.modules[id];
  return {
    project_id: rec.project.id,
    module: id,
    enabled: s?.enabled ?? true,
    changed_at: s?.changed_at ?? rec.project.created_at,
    changed_by: s?.changed_by ?? null,
    ...setupOf(rec, id),
  };
}

function admins(rec: MockProject): number {
  return rec.members.filter((m) => m.role === 'admin').length;
}

function memberWriteGate(rec: MockProject): Response | undefined {
  if (!mock.isolation && rec.project.id !== MOCK_DEFAULT_PROJECT_ID) return isolationOff();
  return writable(rec);
}

// ---------------------------------------------------------------------------------- handlers

export const projectHandlers: HttpHandler[] = [
  // Commands first: `:slug` would also match `halcyon:archive`.
  http.post('/api/v1/projects\\:activateIsolation', ({ request }) =>
    write(request, (auth) => {
      if (roleOf(auth) !== 'admin') return forbidden();
      const activatedNow = !mock.isolation;
      mock.isolation = true;
      return HttpResponse.json({ activated_now: activatedNow, isolation_on: true });
    }),
  ),

  http.post('/api/v1/projects/:slug\\:archive', ({ request, params }) =>
    write(request, (auth) => {
      if (roleOf(auth) !== 'admin') return forbidden();
      const found = visible(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      if (!mock.isolation) return isolationOff();
      const { rec } = found;
      if (rec.project.status !== 'archived') {
        touch(rec);
        rec.project = {
          ...rec.project,
          status: 'archived',
          archived_at: new Date().toISOString(),
        };
      }
      return withEtag(rec);
    }),
  ),

  http.post('/api/v1/projects/:slug\\:restore', ({ request, params }) =>
    write(request, (auth) => {
      if (roleOf(auth) !== 'admin') return forbidden();
      const found = visible(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      if (!mock.isolation) return isolationOff();
      const { rec } = found;
      if (rec.project.status === 'archived') {
        touch(rec);
        rec.project = { ...rec.project, status: 'active', archived_at: null };
      }
      return withEtag(rec);
    }),
  ),

  http.post('/api/v1/projects/:slug\\:changeCurrency', ({ request, params }) =>
    write(request, async (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const archived = writable(rec);
      if (archived) return archived;
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      if (!currencyOk(body['currency']))
        return invalid('/currency', 'invalid_currency', 'Use three capital letters');
      if (body['currency'] === rec.project.currency) return withEtag(rec);
      if (mock.guards === 'missing')
        return problem(
          409,
          'projects.currency_guards_missing',
          'Currency guards are missing',
          extra({ modules: ['campaigns', 'crm'] }),
        );
      if (rec.amounts !== '' && body['acknowledge_relabel'] !== true)
        return problem(
          409,
          'project.currency_has_amounts',
          'A module holds amounts in the current currency',
          extra({ detail: `The crm module holds amounts: ${rec.amounts}.`, module: 'crm' }),
        );
      touch(rec);
      rec.project = { ...rec.project, currency: body['currency'] };
      return withEtag(rec);
    }),
  ),

  http.post('/api/v1/projects/:slug/modules/:module\\:enable', ({ request, params }) =>
    write(request, (auth) => setModule(auth, params, true)),
  ),
  http.post('/api/v1/projects/:slug/modules/:module\\:disable', ({ request, params }) =>
    write(request, (auth) => setModule(auth, params, false)),
  ),
  http.post('/api/v1/projects/:slug/modules/:module\\:finishSetup', ({ request, params }) =>
    write(request, async (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const id = text(params, 'module');
      if (!MOCK_SWITCHABLE_MODULES.includes(id)) return notFound();
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const outcome = body['outcome'];
      if (outcome !== 'done' && outcome !== 'skipped')
        return problem(400, 'bad_request', 'Unknown outcome');
      // A finished setup stays finished, as on the server.
      if (rec.setups[id] !== 'done') rec.setups = { ...rec.setups, [id]: outcome };
      return HttpResponse.json(moduleState(rec, id));
    }),
  ),

  http.get('/api/v1/projects', ({ request }) =>
    read((auth) => {
      const scope = new URL(request.url).searchParams.get('scope');
      if (scope !== null && scope !== 'all')
        return invalid('/scope', 'invalid', '`scope` is `all` or absent.');
      const admin = roleOf(auth) === 'admin';
      if (scope === 'all' && !admin) return forbidden();
      const items: ProjectList['items'] = [];
      for (const rec of mock.projects) {
        const mine = roleIn(rec, auth.user.user.id);
        const live = rec.project.status === 'active';
        if (scope === 'all' ? false : !live) continue;
        if (!admin && !mine) continue;
        items.push({
          project: rec.project,
          // The caller's membership only: null for a workspace admin who is not in the project.
          role: mine ?? null,
          modules_off: Object.entries(rec.modules)
            .filter(([, s]) => !s.enabled)
            .map(([id]) => id),
        });
      }
      return HttpResponse.json({ items }, { headers: noStore });
    })(),
  ),

  http.post('/api/v1/projects', ({ request }) =>
    write(request, async (auth) => {
      if (roleOf(auth) !== 'admin') return forbidden();
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const name = checkName(body['name']);
      if (name) return name;
      const slug = checkSlug(body['slug']);
      if (slug) return slug;
      const currency = body['currency'] ?? 'USD';
      if (!currencyOk(currency))
        return invalid('/currency', 'invalid_currency', 'Use three capital letters');
      const description = body['description'] ?? '';
      if (typeof description !== 'string' || description.length > 2000)
        return invalid('/description', 'too_long', 'At most 2000 characters');
      if (!mock.isolation && mock.projects.length >= 1) return isolationOff();
      const id = projectId(mock.projects.length + 1);
      const stamp = new Date().toISOString();
      const rec: MockProject = {
        project: {
          id,
          slug: String(body['slug']),
          name: String(body['name']).trim(),
          description,
          currency,
          status: 'active',
          created_at: stamp,
          updated_at: stamp,
          version: 1,
        },
        oldSlugs: [],
        members: [
          {
            project_id: id,
            user_id: auth.user.user.id,
            role: 'admin',
            added_at: stamp,
            added_by: null,
          },
        ],
        modules: {},
        setups: {},
        resources: [],
        amounts: '',
      };
      mock.projects.push(rec);
      return HttpResponse.json(rec.project, {
        status: 201,
        headers: { ...etag(1), Location: `/api/v1/projects/${rec.project.slug}` },
      });
    }),
  ),

  http.get('/api/v1/projects/:slug', ({ params }) =>
    read((auth) => {
      const found = visible(auth, text(params, 'slug'));
      return found instanceof Response ? found : withEtag(found.rec);
    })(),
  ),

  http.patch('/api/v1/projects/:slug', ({ request, params }) =>
    write(request, async (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined)
        return problem(428, 'precondition_required', 'Send the version you read in If-Match');
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      if (expected !== rec.project.version) return versionConflict(rec.project);
      const archived = writable(rec);
      if (archived) return archived;
      const next = { ...rec.project };
      if (body['name'] != null) {
        const bad = checkName(body['name'], rec);
        if (bad) return bad;
        next.name = typeof body['name'] === 'string' ? body['name'].trim() : next.name;
      }
      if (body['description'] != null) {
        if (typeof body['description'] !== 'string' || body['description'].length > 2000)
          return invalid('/description', 'too_long', 'At most 2000 characters');
        next.description = body['description'];
      }
      let renamed: string | undefined;
      if (body['slug'] != null && body['slug'] !== rec.project.slug) {
        const bad = checkSlug(body['slug'], rec);
        if (bad) return bad;
        renamed = rec.project.slug;
        next.slug = typeof body['slug'] === 'string' ? body['slug'] : next.slug;
      }
      if (renamed !== undefined)
        rec.oldSlugs = [...rec.oldSlugs.filter((s) => s !== next.slug), renamed];
      rec.project = {
        ...next,
        version: rec.project.version + 1,
        updated_at: new Date().toISOString(),
      };
      return withEtag(rec);
    }),
  ),

  http.get('/api/v1/projects/:slug/members', ({ params }) =>
    read((auth) => {
      const found = visible(auth, text(params, 'slug'));
      return found instanceof Response
        ? found
        : HttpResponse.json({ items: found.rec.members }, { headers: noStore });
    })(),
  ),

  http.post('/api/v1/projects/:slug/members', ({ request, params }) =>
    write(request, async (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const gate = memberWriteGate(rec);
      if (gate) return gate;
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const userId = body['user_id'];
      if (typeof userId !== 'string' || !findMockUser(userId))
        return invalid('/user_id', 'unknown_user', 'Choose a person of the workspace');
      const role = body['role'] ?? 'member';
      if (role !== 'admin' && role !== 'member')
        return invalid('/role', 'invalid', 'The role is admin or member');
      if (rec.members.some((m) => m.user_id === userId))
        return moduleProblem(409, 'conflict', 'projects.already_member', 'Already a member');
      const member: ProjectMember = {
        project_id: rec.project.id,
        user_id: userId,
        role,
        added_at: new Date().toISOString(),
        added_by: auth.user.user.id,
      };
      rec.members = [...rec.members, member];
      return HttpResponse.json(member, { status: 201 });
    }),
  ),

  http.patch('/api/v1/projects/:slug/members/:user', ({ request, params }) =>
    write(request, async (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const gate = memberWriteGate(rec);
      if (gate) return gate;
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const role = body['role'];
      if (role !== 'admin' && role !== 'member')
        return invalid('/role', 'invalid', 'The role is admin or member');
      const member = rec.members.find((m) => m.user_id === text(params, 'user'));
      if (!member) return notFound();
      if (member.role === 'admin' && role === 'member' && admins(rec) <= 1)
        return moduleProblem(
          409,
          'conflict',
          'projects.last_admin',
          'A project needs at least one admin',
        );
      const next: ProjectMember = { ...member, role };
      rec.members = rec.members.map((m) => (m === member ? next : m));
      return HttpResponse.json(next);
    }),
  ),

  http.delete('/api/v1/projects/:slug/members/:user', ({ request, params }) =>
    write(request, (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const gate = memberWriteGate(rec);
      if (gate) return gate;
      const member = rec.members.find((m) => m.user_id === text(params, 'user'));
      if (!member) return notFound();
      if (member.role === 'admin' && admins(rec) <= 1)
        return moduleProblem(
          409,
          'conflict',
          'projects.last_admin',
          'A project needs at least one admin',
        );
      rec.members = rec.members.filter((m) => m !== member);
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.get('/api/v1/projects/:slug/modules', ({ params }) =>
    read((auth) => {
      const found = visible(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const items: ProjectModuleList['items'] = MOCK_SWITCHABLE_MODULES.map((id) =>
        moduleState(found.rec, id),
      );
      return HttpResponse.json({ items }, { headers: noStore });
    })(),
  ),

  http.get('/api/v1/projects/:slug/resources', ({ request, params }) =>
    read((auth) => {
      const found = visible(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const kind = new URL(request.url).searchParams.get('kind');
      const items = found.rec.resources.filter((r) => kind === null || r.kind === kind);
      return HttpResponse.json({ items }, { headers: noStore });
    })(),
  ),

  http.post('/api/v1/projects/:slug/resources', ({ request, params }) =>
    write(request, async (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const archived = writable(rec);
      if (archived) return archived;
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const kind = body['kind'];
      if (typeof kind !== 'string' || !KIND_FORMAT.test(kind))
        return invalid(
          '/kind',
          'invalid_kind',
          'A kind is lowercase letters, digits and underscores',
        );
      const externalId = body['external_id'];
      if (typeof externalId !== 'string' || externalId.trim() === '')
        return invalid('/external_id', 'required', 'The provider id is required');
      if (kind === 'github_repo' && !REPO_FORMAT.test(externalId))
        return invalid('/external_id', 'invalid_repo', 'Use owner/name');
      if (rec.resources.some((r) => r.kind === kind && r.external_id === externalId))
        return moduleProblem(409, 'conflict', 'projects.resource_exists', 'Already bound');
      if (
        EXCLUSIVE_KINDS.includes(kind) &&
        mock.projects.some(
          (p) =>
            p !== rec && p.resources.some((r) => r.kind === kind && r.external_id === externalId),
        )
      )
        return moduleProblem(
          409,
          'conflict',
          'project.resource_in_use',
          'This resource is already bound by another project',
        );
      const config = object(body['config']) ? body['config'] : {};
      const binding: ProjectResourceBinding = {
        id: bindingId(mock.nextBinding++),
        project_id: rec.project.id,
        kind,
        external_id: externalId,
        label: typeof body['label'] === 'string' ? body['label'] : null,
        config: (kind === 'github_repo' ? { base_branch: 'main', ...config } : config) as Record<
          string,
          never
        >,
        created_at: new Date().toISOString(),
        created_by: auth.user.user.id,
        version: 1,
      };
      rec.resources = [...rec.resources, binding];
      return HttpResponse.json(binding, { status: 201 });
    }),
  ),

  http.patch('/api/v1/projects/:slug/resources/:id', ({ request, params }) =>
    write(request, async (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const archived = writable(rec);
      if (archived) return archived;
      const binding = rec.resources.find((r) => r.id === text(params, 'id'));
      if (!binding) return notFound();
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined)
        return problem(428, 'precondition_required', 'Send the version you read in If-Match');
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      if (expected !== binding.version) return versionConflict(binding);
      const config = body['config'];
      const others = Object.keys(body).filter((k) => k !== 'config');
      if (others.length > 0)
        return invalid(`/${others[0] ?? ''}`, 'not_editable', 'Only config.base_branch can change');
      if (!object(config)) return invalid('/config', 'required', 'Send config.base_branch');
      const other = Object.keys(config).filter((k) => k !== 'base_branch');
      if (other.length > 0)
        return invalid(`/config/${other[0] ?? ''}`, 'not_editable', 'Only base_branch can change');
      const branch = config['base_branch'];
      if (
        typeof branch !== 'string' ||
        branch === '' ||
        /\s|\.\.|^[-/]|[/.]$|[~^:?*[\\]/.test(branch)
      )
        return invalid('/config/base_branch', 'invalid_branch', 'Use a valid branch name');
      const next: ProjectResourceBinding = {
        ...binding,
        config: { ...binding.config, base_branch: branch } as unknown as Record<string, never>,
        version: binding.version + 1,
      };
      rec.resources = rec.resources.map((r) => (r === binding ? next : r));
      return HttpResponse.json(next, { headers: etag(next.version) });
    }),
  ),

  http.delete('/api/v1/projects/:slug/resources/:id', ({ request, params }) =>
    write(request, (auth) => {
      const found = manageable(auth, text(params, 'slug'));
      if (found instanceof Response) return found;
      const { rec } = found;
      const archived = writable(rec);
      if (archived) return archived;
      const binding = rec.resources.find((r) => r.id === text(params, 'id'));
      if (!binding) return notFound();
      rec.resources = rec.resources.filter((r) => r !== binding);
      return new HttpResponse(null, { status: 204 });
    }),
  ),
];

function setModule(auth: Authed, params: Params, enabled: boolean): Response {
  const found = manageable(auth, text(params, 'slug'));
  if (found instanceof Response) return found;
  const { rec } = found;
  const archived = writable(rec);
  if (archived) return archived;
  if (!mock.isolation) return isolationOff();
  const id = text(params, 'module');
  if (!MOCK_SWITCHABLE_MODULES.includes(id))
    return problem(422, 'project.module_not_switchable', 'This module cannot be switched');
  rec.modules = {
    ...rec.modules,
    [id]: { enabled, changed_at: new Date().toISOString(), changed_by: auth.user.user.id },
  };
  return HttpResponse.json(moduleState(rec, id));
}

/**
 * The visual spec (and a developer on the mock build) opts into the mockup's four projects with
 * `localStorage['wrapt.mock.projects'] = 'mockup'`; nothing else sets it, so tests and the plain
 * mock build keep one Default project with isolation off.
 */
try {
  if (
    typeof localStorage !== 'undefined' &&
    localStorage.getItem('wrapt.mock.projects') === 'mockup'
  ) {
    seedMockupProjects();
  }
} catch {
  // Storage can be blocked; the default mock state stays.
}
