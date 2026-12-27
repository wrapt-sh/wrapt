import { queryOptions } from '@tanstack/react-query';
import { describe, expect, expectTypeOf, it } from 'vitest';
import {
  defineModule,
  type AdminGroupId,
  type KeyRef,
  type LaunchModeSpec,
  type CoreModuleId,
  type ModuleId,
  type ModuleManifest,
  type ModuleNav,
  type ModuleTab,
  type ChipIconProps,
  type EntityQueryOptions,
  type PersistKey,
  type QueryScope,
  type RefRoute,
  type RefSpec,
  type SectionSpec,
  type ShellAdminSectionId,
  type SlotComponent,
  type StatusItemSpec,
} from './index';

describe('ModuleManifest types', () => {
  it('accepts a minimal valid manifest', () => {
    const m = defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      basePath: '/tasks',
      nav: { placement: 'top', order: 20 },
    });
    expect(m.id).toBe('tasks');
    expectTypeOf(m).toExtend<ModuleManifest>();
  });

  it('defines the OR-2 core module id union exactly', () => {
    expectTypeOf<CoreModuleId>().toEqualTypeOf<
      | 'tasks'
      | 'notes'
      | 'boards'
      | 'meetings'
      | 'threads'
      | 'loops'
      | 'web'
      | 'product'
      | 'ab'
      | 'revenue'
      | 'crm'
      | 'campaigns'
    >();
  });

  it('accepts a plugin id that is not a core module id (open ModuleId, PL2)', () => {
    const m = defineModule({
      id: 'acme-plugin',
      label: 'Acme',
      icon: 'tasks',
      basePath: '/acme',
      nav: { placement: 'top', order: 20 },
    });
    expectTypeOf(m.id).toEqualTypeOf<'acme-plugin'>();
    expectTypeOf<'acme-plugin'>().toExtend<ModuleId>();
    expectTypeOf<CoreModuleId>().toExtend<ModuleId>();
  });

  it('rejects a basePath without a leading slash', () => {
    defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      // @ts-expect-error basePath must start with '/'
      basePath: 'tasks',
      nav: { placement: 'top', order: 20 },
    });
  });

  it('requires nav', () => {
    // @ts-expect-error nav is required
    defineModule({ id: 'tasks', label: 'Tasks', icon: 'tasks', basePath: '/tasks' });
  });

  it('rejects an unknown nav placement', () => {
    defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      basePath: '/tasks',
      // @ts-expect-error placement is top | tab | hidden
      nav: { placement: 'left', order: 1 },
    });
  });

  it('rejects an unknown role in gate', () => {
    defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      basePath: '/tasks',
      nav: { placement: 'top', order: 1 },
      // @ts-expect-error 'owner' is not a Role
      gate: { roles: ['owner'] },
    });
  });

  it('requires an availability hook on a launch mode (plan E1)', () => {
    // @ts-expect-error useAvailability is required
    const mode: LaunchModeSpec = {
      id: 'thread',
      label: 'Start a thread',
      priority: 2,
      inputLabel: 'Describe the work',
      placeholder: 'Describe the work for the agent.',
      Controls: () => null,
    };
    expect(mode.priority).toBe(2);
  });

  it('preserves the literal id and basePath types', () => {
    const m = defineModule({
      id: 'notes',
      label: 'Notes',
      icon: 'notes',
      basePath: '/notes',
      nav: { placement: 'tab', order: 1, parent: 'tasks' },
    });
    expectTypeOf(m.id).toEqualTypeOf<'notes'>();
    expectTypeOf(m.basePath).toEqualTypeOf<'/notes'>();
  });

  it('accepts every optional slot', () => {
    const m = defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      basePath: '/tasks',
      nav: { placement: 'top', order: 20 },
      gate: { feature: 'module.tasks', roles: ['admin', 'member', 'guest'] },
      refs: [
        {
          prefix: 'T',
          kind: 'task',
          route: (ref) => ({ to: '/tasks/$ref', params: { ref } }),
          collection: 'tasks',
          entityQuery: (ref) =>
            queryOptions({
              queryKey: ['tasks', 'entity', ref] as const,
              queryFn: () => ({ version: 1 }),
            }),
          ChipIcon: () => null,
        },
      ],
      search: {},
      inbox: {},
      proposals: {},
      commands: () => [],
      launch: [
        {
          id: 'start',
          label: 'Start',
          priority: 3,
          inputLabel: 'Describe it',
          placeholder: 'Describe it',
          useAvailability: () => ({ available: true }),
          Controls: () => null,
        },
      ],
      homeSuggestions: () => null,
      homeLive: () => null,
      admin: [{ id: 'users', title: 'Users', order: 1, Section: () => null, roles: ['admin'] }],
      settings: [{ id: 'prefs', title: 'Preferences', order: 1, Section: () => null }],
      statusItems: [{ id: 'sync', order: 1, Item: () => null }],
      prefetch: [queryOptions({ queryKey: ['tasks.meta'], queryFn: () => 1 })],
      persist: ['tasks.list', 'tasks.entity', 'tasks.aux.stats'],
    });
    expect(m.refs[0].prefix).toBe('T');
  });

  it('types route as (ref, parsed) => RefRoute with a typed path and optional search', () => {
    type Spec = NonNullable<ModuleManifest['refs']>[number];
    expectTypeOf<Spec['route']>().parameters.toEqualTypeOf<[ref: string, parsed: KeyRef]>();
    expectTypeOf<Spec['route']>().returns.toEqualTypeOf<RefRoute>();
    expectTypeOf<RefRoute>().toEqualTypeOf<{
      to: `/${string}`;
      params?: Record<string, string>;
      search?: Record<string, string>;
    }>();
  });

  it('rejects a route target that is not an in-app path', () => {
    const route: RefRoute = {
      // @ts-expect-error `to` must start with '/'
      to: 'https://evil.example/x',
    };
    expect(route.to).toBe('https://evil.example/x');
  });

  it('accepts view-bar tabs under a module', () => {
    const m = defineModule({
      id: 'threads',
      label: 'Threads',
      icon: 'threads',
      basePath: '/threads',
      nav: { placement: 'top', order: 30 },
      tabs: [{ id: 'pool', label: 'Account pool', to: '/threads/pool', order: 30 }],
    });
    expect(m.tabs[0].to).toBe('/threads/pool');
    expectTypeOf<ModuleTab['to']>().toEqualTypeOf<`/${string}`>();
  });
});

describe('ModuleNav (C16, settled by ADR-0026)', () => {
  it('requires a parent when the placement is tab', () => {
    const ok: ModuleNav = { placement: 'tab', order: 20, parent: 'threads' };
    expect(ok.parent).toBe('threads');
    // @ts-expect-error a tab needs a parent
    const missing: ModuleNav = { placement: 'tab', order: 20 };
    expect(missing.placement).toBe('tab');
  });

  it('does not allow a parent on top or hidden placements', () => {
    // @ts-expect-error only a tab has a parent
    const top: ModuleNav = { placement: 'top', order: 20, parent: 'threads' };
    expect(top.placement).toBe('top');
  });

  it('accepts a plugin id as the parent (open ModuleId, PL2)', () => {
    const nav: ModuleNav = { placement: 'tab', order: 20, parent: 'acme-plugin' };
    expect(nav.order).toBe(20);
  });
});

describe('frozen C16 (ADR-0021)', () => {
  const base = {
    id: 'tasks',
    label: 'Tasks',
    icon: 'tasks',
    basePath: '/tasks',
    nav: { placement: 'top', order: 20 },
  } as const;
  const spec = {
    prefix: 'T',
    kind: 'task',
    route: (ref: string) => ({ to: '/tasks/$ref', params: { ref } }) as const,
    ChipIcon: () => null,
  };

  it('adds QueryScope over the open ModuleId', () => {
    expectTypeOf<QueryScope>().toEqualTypeOf<ModuleId | 'shell'>();
  });

  it('requires a collection on a ref spec', () => {
    defineModule({
      ...base,
      // @ts-expect-error `collection` is required
      refs: [{ ...spec, entityQuery: (ref: string) => ({ queryKey: ['tasks', 'entity', ref] }) }],
    });
  });

  it('types the entity key as [scope, "entity", ref]', () => {
    expectTypeOf<EntityQueryOptions<'tasks'>['queryKey']>().toEqualTypeOf<
      readonly ['tasks', 'entity', string] | undefined
    >();
    expectTypeOf<RefSpec['entityQuery']>().parameters.toEqualTypeOf<[ref: string]>();
    defineModule({
      ...base,
      refs: [
        {
          ...spec,
          collection: 'tasks',
          // @ts-expect-error the key must be [scope, 'entity', ref]
          entityQuery: (ref: string) => ({ queryKey: ['tasks.entity', ref] }),
        },
      ],
    });
  });

  it('types the shell PC spec with the shell scope', () => {
    const pc: RefSpec<'shell'> = {
      ...spec,
      prefix: 'PC',
      collection: 'proposals',
      entityQuery: (ref) => ({ queryKey: ['shell', 'entity', ref] as const }),
    };
    expect(pc.entityQuery('PC-1').queryKey).toEqual(['shell', 'entity', 'PC-1']);
    // @ts-expect-error a module spec cannot use the shell scope
    const bad: RefSpec<'tasks'> = { ...pc };
    expect(bad.prefix).toBe('PC');
  });

  it('gives ChipIcon its status prop', () => {
    expectTypeOf<ChipIconProps>().toEqualTypeOf<{ status: string | null }>();
    expectTypeOf<RefSpec['ChipIcon']>().toEqualTypeOf<SlotComponent<ChipIconProps>>();
  });

  it('types SectionSpec and StatusItemSpec', () => {
    expectTypeOf<SectionSpec>().toEqualTypeOf<{
      id: string;
      title: string;
      order: number;
      Section: SlotComponent;
      roles?: readonly ('admin' | 'member' | 'guest')[];
      group?: AdminGroupId;
    }>();
    expectTypeOf<AdminGroupId>().toEqualTypeOf<'workspace' | 'agents' | 'plugins' | 'system'>();
    expectTypeOf<ShellAdminSectionId>().toEqualTypeOf<
      | 'users'
      | 'signin'
      | 'projects'
      | 'grants'
      | 'integrations'
      | 'audit'
      | 'system'
      | 'instance'
      | 'plugins'
      | 'email'
      | 'onboarding'
    >();
    expectTypeOf<StatusItemSpec>().toEqualTypeOf<{
      id: string;
      order: number;
      Item: SlotComponent;
    }>();
    expectTypeOf<ModuleManifest['statusItems']>().toEqualTypeOf<
      readonly StatusItemSpec[] | undefined
    >();
  });

  it('types PersistKey by module', () => {
    expectTypeOf<PersistKey<'tasks'>>().toEqualTypeOf<
      'tasks.entity' | 'tasks.list' | `tasks.aux.${string}`
    >();
    // @ts-expect-error a module cannot persist another module's keys
    const bad: PersistKey<'tasks'> = 'notes.list';
    expect(bad).toBe('notes.list');
  });
});
