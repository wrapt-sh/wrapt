import { moduleIsHere } from '@/shell/plugins/missing';
import type { ModuleRegistry } from '@/shell/registry';
import type { ModuleManifest } from '@/shell/sdk/manifest';

/**
 * The twelve switchable modules in the order of `mockup/projects.js` `PRJ_MODULES`: id of the
 * manifest (`ab` is A/B Tests), name and the one-line description of the Modules tab.
 */
export const PROJECT_MODULES: readonly { id: string; label: string; description: string }[] = [
  { id: 'tasks', label: 'Tasks', description: 'Tasks, labels and fields' },
  { id: 'meetings', label: 'Meetings', description: 'Recordings, transcripts, summaries' },
  { id: 'threads', label: 'Threads', description: 'Agent sessions in the project’s repos' },
  { id: 'loops', label: 'Loops', description: 'Repeating agent work' },
  { id: 'notes', label: 'Notes', description: 'Pages and spaces' },
  { id: 'boards', label: 'Boards', description: 'Whiteboards' },
  { id: 'web', label: 'Web Analytics', description: 'Sites, trackers, conversions' },
  { id: 'product', label: 'Product Analytics', description: 'Events, funnels, metrics' },
  { id: 'revenue', label: 'Revenue Analytics', description: 'Stripe, MRR, cohorts' },
  { id: 'ab', label: 'A/B Tests', description: 'Registry, flags, decisions' },
  { id: 'crm', label: 'CRM', description: 'Pipeline, companies, people; Mail follows it' },
  { id: 'campaigns', label: 'Campaigns', description: 'Goals, budget, tracked links' },
];

/** The switchable modules of this Wrapt: without those of plugins that are not installed. */
export const projectModules = (registry: Pick<ModuleRegistry, 'modules'>) =>
  PROJECT_MODULES.filter((module) => moduleIsHere(module.id, registry));

/** The name and the line of a module: from this list, else from the module itself, else its id. */
export function moduleWords(
  id: string,
  modules: readonly Pick<ModuleManifest, 'id' | 'label' | 'description'>[],
): { label: string; description: string } {
  const { label = id, description = '' } =
    PROJECT_MODULES.find((m) => m.id === id) ?? modules.find((m) => m.id === id) ?? {};
  return { label, description };
}

/** The path that explains a project's address: `/halcyon/crm`. */
export const examplePath = (address: string, registry: Pick<ModuleRegistry, 'modules'>): string =>
  `/${address}/${moduleIsHere('crm', registry) ? 'crm' : 'threads'}`;

/** The integration kinds of the Integrations tab, in the mockup's order: the app's name, and the module that uses it. */
export const RESOURCE_KINDS: readonly { kind: string; app: string; module?: string }[] = [
  { kind: 'github_repo', app: 'GitHub App' },
  { kind: 'stripe_account', app: 'Stripe', module: 'revenue' },
  { kind: 'web_property', app: 'Web tracker', module: 'web' },
  { kind: 'event_source', app: 'Product events', module: 'product' },
  { kind: 'ad_account', app: 'Ad accounts', module: 'campaigns' },
];

/** The integration kinds of this Wrapt: without those of plugins that are not installed. */
export const resourceKinds = (registry: Pick<ModuleRegistry, 'modules'>) =>
  RESOURCE_KINDS.filter(({ module }) => module === undefined || moduleIsHere(module, registry));

export function appOf(kind: string): string {
  return RESOURCE_KINDS.find((k) => k.kind === kind)?.app ?? kind;
}
