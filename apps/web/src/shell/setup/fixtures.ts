/**
 * Fictional answers of the setup API, for the tests and stories of setup. Not part of the app.
 */
import type { PluginView } from '@/shell/admin/plugins/api';
import type { WorkspaceProject } from '@/shell/projects/api';
import type { ChecklistView, InstanceView, SetupStep } from './api';
import type { DemoStatus, ProviderView, SignupPolicy } from './panel-api';

export const stepRow = (id: string, order: number, over: Partial<SetupStep> = {}): SetupStep => ({
  id,
  order,
  title: id,
  description: `${id} description from the server`,
  required: false,
  state: 'todo',
  ...over,
});

/** The registry in its final order: admin (done), instance, sign_in, plugins, runner. */
export const serverSteps = (): SetupStep[] => [
  stepRow('admin', 1, { title: 'Administrator', required: true, state: 'done' }),
  stepRow('instance', 2, { title: 'Instance', required: true }),
  stepRow('sign_in', 3, { title: 'Sign-in methods', required: true }),
  stepRow('plugins', 4, { title: 'Plugins' }),
  stepRow('runner', 5, { title: 'Thread runner', detail: 'No runner profile is enabled.' }),
];

export const instanceView = (over: Partial<InstanceView> = {}): InstanceView => ({
  name: 'Acme',
  public_origin: window.location.origin,
  setup_state: 'pending',
  preset_applied: false,
  local_mode: false,
  single_user: false,
  first_thread: { ready: false, missing: ['runner', 'provider'] },
  ...over,
});

export const checklistView = (items: SetupStep[] = []): ChecklistView => ({
  items,
  todo: items.length,
  done: 0,
  dismissed: 0,
});

const WHEN = '2026-11-20T09:00:00Z';

/** A sign-in provider; `password` is the built-in one, any other slug an external provider. */
export const providerView = (slug: string, over: Partial<ProviderView> = {}): ProviderView => ({
  id: `0195f000-0000-7000-8000-${slug.padEnd(12, '0').slice(0, 12)}`,
  slug,
  kind: slug === 'password' ? 'password' : 'oidc',
  display_name: slug === 'password' ? 'Password' : slug === 'google' ? 'Google' : slug,
  display_order: 1,
  enabled: slug === 'password',
  has_secret: slug !== 'password',
  credential_source: slug === 'password' ? 'database' : 'config',
  client_id: slug === 'password' ? null : 'client-id.example',
  issuer_url: null,
  preset: slug === 'google' ? 'google' : null,
  revision: 3,
  scopes: [],
  trusted_for_email: false,
  created_at: WHEN,
  updated_at: WHEN,
  ...over,
});

export const signupPolicy = (over: Partial<SignupPolicy> = {}): SignupPolicy => ({
  mode: 'invite',
  domains: [],
  domain_role: 'member',
  revision: 7,
  updated_at: null,
  verification_available: true,
  ...over,
});

export const pluginView = (
  id: string,
  name: string,
  over: Partial<PluginView> = {},
): PluginView => ({
  id,
  name,
  kind: 'module',
  tier: 'native',
  core: false,
  removable: false,
  marketplace: 'first-party',
  requires: [],
  state: 'disabled',
  version: '1.0.0',
  updated_at: WHEN,
  ...over,
});

/** The first project as `GET /projects` lists it. */
export const projectView = (over: Partial<WorkspaceProject> = {}): WorkspaceProject => ({
  id: '0195f000-0000-7000-8000-0000000000a1',
  slug: 'main',
  name: 'Main',
  description: '',
  currency: 'USD',
  status: 'active',
  version: 2,
  created_at: WHEN,
  updated_at: WHEN,
  ...over,
});

export const demoStatus = (tagged: Record<string, number> = {}): DemoStatus => ({
  modules: ['tasks', 'notes'].map((module) => ({
    module,
    enabled: true,
    error: null,
    tagged: tagged[module] ?? 0,
  })),
});

/** The projects answer with `project` as its one project. */
export const projectList = (project: WorkspaceProject = projectView()) => ({
  items: [{ project, modules_off: [], role: 'admin' }],
  next_cursor: null,
});
