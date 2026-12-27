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

export const MODULE_COUNT = PROJECT_MODULES.length;

/** The name of a module id; an id this list does not know shows as it is. */
export function moduleLabel(id: string): string {
  return PROJECT_MODULES.find((m) => m.id === id)?.label ?? id;
}

/** The integration kinds of the Integrations tab, in the mockup's order, with the app's name. */
export const RESOURCE_KINDS: readonly { kind: string; app: string }[] = [
  { kind: 'github_repo', app: 'GitHub App' },
  { kind: 'stripe_account', app: 'Stripe' },
  { kind: 'web_property', app: 'Web tracker' },
  { kind: 'event_source', app: 'Product events' },
  { kind: 'ad_account', app: 'Ad accounts' },
];

export function appOf(kind: string): string {
  return RESOURCE_KINDS.find((k) => k.kind === kind)?.app ?? kind;
}
