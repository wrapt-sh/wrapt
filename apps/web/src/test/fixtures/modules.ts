/**
 * Fixture manifests for tests and stories: all ten modules with the mockup's labels, ref specs
 * for every prefix of ADR-0026's URL map, and a few tabs. They live under src/test, never under
 * src/modules (the app ships one placeholder module, `tasks`). Fictional data only.
 */
import { defineModule, type ModuleId, type AnyRefSpec, type ModuleManifest } from '@/shell/sdk';
import { entityKey } from '@wrapt/api-client/query';
import { createTaskCommands } from './commands';
import { TaskPeek } from './TaskPeek';
import { TaskSearchRow } from './TaskSearchRow';

const spec = (
  moduleId: ModuleId,
  prefix: string,
  kind: string,
  collection: string,
  route: AnyRefSpec['route'],
): AnyRefSpec => ({
  prefix,
  kind,
  collection,
  route,
  entityQuery: (ref) => ({
    queryKey: entityKey(moduleId, ref) as readonly [typeof moduleId, 'entity', string],
  }),
  ChipIcon: () => null,
});

const simple = (
  moduleId: ModuleId,
  prefix: string,
  kind: string,
  collection: string,
  to: `/${string}`,
) => spec(moduleId, prefix, kind, collection, (ref) => ({ to, params: { ref } }));

/** The fixture manifests. `crmFeature` puts CRM behind a feature flag that tests leave off. */
export function createFixtureModules({
  crmFeature = false,
}: { crmFeature?: boolean } = {}): readonly ModuleManifest[] {
  return [
    defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      basePath: '/tasks',
      nav: { placement: 'top', order: 20 },
      refs: [{ ...simple('tasks', 'T', 'task', 'tasks', '/tasks/$ref'), Peek: TaskPeek }],
      search: { task: TaskSearchRow },
      commands: createTaskCommands,
    }),
    defineModule({
      id: 'meetings',
      label: 'Meetings',
      icon: 'meetings',
      basePath: '/meetings',
      nav: { placement: 'top', order: 30 },
      tabs: [
        { id: 'all', label: 'Meetings', to: '/meetings', order: 10 },
        { id: 'actions', label: 'Action items', to: '/meetings/actions', order: 20 },
        { id: 'recorder', label: 'Recorder', to: '/meetings/recorder', order: 30 },
      ],
      refs: [simple('meetings', 'M', 'meeting', 'meetings', '/meetings/$ref')],
    }),
    defineModule({
      id: 'threads',
      label: 'Threads',
      icon: 'threads',
      basePath: '/threads',
      nav: { placement: 'top', order: 40 },
      refs: [simple('threads', 'TH', 'thread', 'threads', '/threads/$ref')],
      // The real manifest's pool command (D11): the pool is an Admin section, offered to admins.
      commands: () => [
        {
          id: 'threads.pool',
          title: 'Open account pool',
          keywords: ['accounts', 'seats', 'capacity'],
          when: (ctx) => ctx.user.role === 'admin',
          href: '/admin/threads.pool',
        },
      ],
    }),
    defineModule({
      id: 'loops',
      label: 'Loops',
      icon: 'loops',
      basePath: '/loops',
      nav: { placement: 'top', order: 50 },
      refs: [
        spec('loops', 'L', 'loop', 'loops', (ref, parsed) =>
          parsed.child
            ? {
                to: '/loops/$ref/runs/$run',
                params: {
                  ref: `L-${parsed.number.toString()}`,
                  run: parsed.child.number.toString(),
                },
              }
            : { to: '/loops/$ref', params: { ref } },
        ),
      ],
    }),
    defineModule({
      id: 'notes',
      label: 'Notes',
      icon: 'notes',
      basePath: '/notes',
      nav: { placement: 'top', order: 60 },
      refs: [simple('notes', 'N', 'note', 'notes', '/notes/$ref')],
    }),
    defineModule({
      id: 'web',
      label: 'Web analytics',
      icon: 'web',
      basePath: '/web',
      nav: { placement: 'top', order: 70 },
      tabs: [
        { id: 'overview', label: 'Overview', to: '/web', order: 10 },
        { id: 'companies', label: 'Companies', to: '/web/companies', order: 20 },
        { id: 'events', label: 'Events', to: '/web/events', order: 30 },
      ],
    }),
    defineModule({
      id: 'product',
      label: 'Product analytics',
      icon: 'product',
      basePath: '/product',
      nav: { placement: 'top', order: 80 },
      refs: [simple('product', 'MET', 'metric', 'metrics', '/product/metrics/$ref')],
    }),
    defineModule({
      id: 'revenue',
      label: 'Revenue',
      icon: 'revenue',
      basePath: '/revenue',
      nav: { placement: 'top', order: 90 },
    }),
    defineModule({
      id: 'ab',
      label: 'A/B tests',
      icon: 'ab',
      basePath: '/ab',
      nav: { placement: 'top', order: 100 },
      refs: [
        simple('ab', 'AB', 'experiment', 'experiments', '/ab/$ref'),
        simple('ab', 'FF', 'flag', 'flags', '/ab/flags/$ref'),
      ],
    }),
    defineModule({
      id: 'crm',
      label: 'CRM',
      icon: 'crm',
      basePath: '/crm',
      nav: { placement: 'top', order: 110 },
      gate: crmFeature
        ? { roles: ['admin', 'member'], feature: 'module.crm' }
        : { roles: ['admin', 'member'] },
      tabs: [
        { id: 'pipeline', label: 'Pipeline', to: '/crm', order: 10 },
        { id: 'companies', label: 'Companies', to: '/crm/companies', order: 20 },
        { id: 'people', label: 'People', to: '/crm/people', order: 30 },
      ],
      refs: [
        simple('crm', 'C', 'company', 'companies', '/crm/companies/$ref'),
        simple('crm', 'P', 'person', 'people', '/crm/people/$ref'),
        simple('crm', 'D', 'deal', 'deals', '/crm/deals/$ref'),
      ],
    }),
  ];
}

/** CRM visible to admins and members. */
export const fixtureModules = createFixtureModules();
/** CRM behind a feature flag (`module.crm`) that is off unless a test turns it on. */
export const fixtureModulesCrmFlagged = createFixtureModules({ crmFeature: true });
