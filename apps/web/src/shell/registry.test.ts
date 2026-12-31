import { describe, expect, it } from 'vitest';
import { createModuleRegistry, ModuleRegistryError } from './registry';
import { registry as appRegistry } from './modules';
import { defineModule, type ModuleManifest } from './sdk';

function manifest(overrides: Partial<ModuleManifest> = {}): ModuleManifest {
  return defineModule({
    id: 'tasks',
    label: 'Tasks',
    icon: 'tasks',
    basePath: '/tasks',
    nav: { placement: 'top', order: 20 },
    ...overrides,
  });
}

const tasksWithRef = manifest({
  refs: [
    {
      prefix: 'T',
      kind: 'task',
      route: (ref) => ({ to: '/tasks/$ref', params: { ref } }),
      collection: 'tasks',
      entityQuery: (ref) => ({ queryKey: ['tasks', 'entity', ref] as const }),
      ChipIcon: () => null,
    },
  ],
});
const notes = manifest({
  id: 'notes',
  label: 'Notes',
  basePath: '/notes',
  nav: { placement: 'top', order: 10 },
});
const meetings = manifest({
  id: 'meetings',
  label: 'Alpha',
  basePath: '/meetings',
  nav: { placement: 'top', order: 10 },
});
const hidden = manifest({
  id: 'crm',
  label: 'CRM',
  basePath: '/crm',
  nav: { placement: 'hidden', order: 1 },
});

function expectRejected(manifests: ModuleManifest[], ...fragments: string[]) {
  let error: unknown;
  try {
    createModuleRegistry(manifests);
  } catch (e) {
    error = e;
  }
  expect(error).toBeInstanceOf(ModuleRegistryError);
  for (const fragment of fragments) {
    expect((error as Error).message).toContain(fragment);
  }
}

describe('createModuleRegistry (valid set)', () => {
  const registry = createModuleRegistry([tasksWithRef, notes, meetings, hidden]);

  it('keeps input order and looks modules up by id', () => {
    expect(registry.modules.map((m) => m.id)).toEqual(['tasks', 'notes', 'meetings', 'crm']);
    expect(registry.get('notes')).toBe(notes);
    expect(registry.get('web')).toBeUndefined();
  });

  it('lists top nav entries by order, then label, without tab/hidden ones', () => {
    expect(registry.navEntries().map((m) => m.id)).toEqual(['meetings', 'notes', 'tasks']);
  });

  it('finds ref specs by prefix', () => {
    expect(registry.refSpecFor('T')?.kind).toBe('task');
    expect(registry.refSpecFor('ZZ')).toBeUndefined();
  });

  it('resolves refs case-insensitively', () => {
    const expected = { to: '/tasks/$ref', params: { ref: 'T-205' } };
    expect(registry.routeForRef('T-205')).toEqual(expected);
    expect(registry.routeForRef('t-205')).toEqual(expected);
    expect(registry.routeForRef('ZZ-1')).toBeUndefined();
  });
});

describe('routeForRef (parseRef based)', () => {
  const calls: { ref: string; parsed: unknown }[] = [];
  const loops = manifest({
    id: 'loops',
    label: 'Loops',
    basePath: '/loops',
    nav: { placement: 'top', order: 50 },
    refs: [
      {
        prefix: 'L',
        kind: 'loop',
        route: (ref, parsed) => {
          calls.push({ ref, parsed });
          return parsed.child
            ? {
                to: '/loops/$ref/runs/$run',
                params: {
                  ref: `L-${parsed.number.toString()}`,
                  run: parsed.child.number.toString(),
                },
              }
            : { to: '/loops/$ref', params: { ref } };
        },
        collection: 'loops',
        entityQuery: (ref) => ({ queryKey: ['loops', 'entity', ref] as const }),
        ChipIcon: () => null,
      },
    ],
  });
  const crm = manifest({
    id: 'crm',
    label: 'CRM',
    basePath: '/crm',
    nav: { placement: 'top', order: 90 },
    gate: { roles: ['admin', 'member'], feature: 'module.crm' },
    refs: [
      {
        prefix: 'C',
        kind: 'company',
        route: (ref) => ({ to: '/crm/companies/$ref', params: { ref } }),
        collection: 'companies',
        entityQuery: (ref) => ({ queryKey: ['crm', 'entity', ref] as const }),
        ChipIcon: () => null,
      },
    ],
  });
  const registry = createModuleRegistry([tasksWithRef, loops, crm]);

  it('hands the module the canonical ref without its anchor and the parsed KeyRef', () => {
    calls.length = 0;
    expect(registry.routeForRef('l-3/RUN-42@00:05')).toEqual({
      to: '/loops/$ref/runs/$run',
      params: { ref: 'L-3', run: '42' },
    });
    expect(calls).toEqual([
      {
        ref: 'L-3/run-42',
        parsed: {
          type: 'key',
          prefix: 'L',
          number: 3,
          child: { kind: 'run', number: 42 },
          anchor: { type: 'time', seconds: 5 },
        },
      },
    ]);
  });

  it.each(['', 'nope', 'T-0', 'stripe:acme:cus_123', 'ZZ-1'])('has no route for %j', (ref) => {
    expect(registry.routeForRef(ref)).toBeUndefined();
  });

  it('routes PC refs to the review inbox as a shell-owned prefix', () => {
    expect(registry.routeForRef('pc-88')).toEqual({
      to: '/inbox/$tab',
      params: { tab: 'review' },
      search: { item: 'PC-88' },
    });
    expect(registry.refSpecFor('PC')?.kind).toBe('proposal');
  });

  it('rejects a module that claims the shell prefix PC', () => {
    const ref = tasksWithRef.refs?.[0];
    if (!ref) throw new Error('fixture');
    expectRejected([manifest({ refs: [{ ...ref, prefix: 'PC' }] })], 'tasks', 'PC', 'shell');
  });

  it('treats the prefix of a gated module as unknown for that viewer', () => {
    expect(registry.routeForRef('C-41', { role: 'member', features: ['module.crm'] })).toEqual({
      to: '/crm/companies/$ref',
      params: { ref: 'C-41' },
    });
    expect(
      registry.routeForRef('C-41', { role: 'guest', features: ['module.crm'] }),
    ).toBeUndefined();
    expect(registry.routeForRef('C-41', { role: 'member', features: [] })).toBeUndefined();
    expect(registry.routeForRef('T-1', { role: 'guest', features: [] })?.to).toBe('/tasks/$ref');
    expect(registry.routeForRef('PC-1', { role: 'guest', features: [] })?.to).toBe('/inbox/$tab');
  });

  it('lists the modules visible to a viewer', () => {
    const ids = (viewer: Parameters<typeof registry.visibleModules>[0]) =>
      registry.visibleModules(viewer).map((m) => m.id);
    expect(ids({ role: 'admin', features: ['module.crm'] })).toEqual(['tasks', 'loops', 'crm']);
    expect(ids({ role: 'guest', features: ['module.crm'] })).toEqual(['tasks', 'loops']);
    expect(ids({ role: 'admin', features: [] })).toEqual(['tasks', 'loops']);
  });
});

describe('createModuleRegistry (violations)', () => {
  it('rejects a duplicate id', () => {
    expectRejected([manifest(), manifest({ basePath: '/other' })], 'tasks', 'duplicate id');
  });

  it.each([
    '/',
    '/inbox',
    '/search',
    '/r',
    '/settings',
    '/admin',
    '/api',
    '/auth',
    '/setup',
    '/mcp',
  ])('rejects the reserved path %s', (path) => {
    expectRejected([manifest({ basePath: path as `/${string}` })], 'tasks', 'reserved');
  });

  it.each(['/Tasks', '/tasks/x', '/1tasks', '/ta_sks', '/tasks/'])(
    'rejects the malformed basePath %s',
    (path) => {
      expectRejected([manifest({ basePath: path as `/${string}` })], 'tasks', 'basePath');
    },
  );

  it('rejects a duplicate basePath', () => {
    expectRejected([manifest(), manifest({ id: 'notes', label: 'Notes' })], 'notes', 'basePath');
  });

  it('rejects a malformed ref prefix', () => {
    const ref = tasksWithRef.refs?.[0];
    if (!ref) throw new Error('fixture');
    expectRejected([manifest({ refs: [{ ...ref, prefix: 'tt' }] })], 'tasks', 'prefix');
    expectRejected([manifest({ refs: [{ ...ref, prefix: 'TOOLONG' }] })], 'tasks', 'prefix');
  });

  it('finds an external ref spec by namespace and rejects a bad or duplicate one', () => {
    const external = { namespace: 'stripe', kind: 'customer', Peek: () => null };
    const registry = createModuleRegistry([manifest({ externalRefs: [external] })]);
    expect(registry.externalRefSpecFor('stripe')?.spec.kind).toBe('customer');
    expect(registry.externalRefSpecFor('github')).toBeUndefined();
    expectRejected(
      [manifest({ externalRefs: [{ ...external, namespace: 'Stripe' }] })],
      'tasks',
      'namespace',
    );
    expectRejected(
      [manifest({ externalRefs: [external] }), manifest({ ...notes, externalRefs: [external] })],
      'notes',
      'namespace',
    );
  });

  it('rejects a duplicate ref prefix across modules', () => {
    expectRejected(
      [tasksWithRef, manifest({ ...notes, refs: tasksWithRef.refs ?? [] })],
      'notes',
      'prefix',
    );
  });

  describe('Home slots (plan E1, ADR-0020 "Home slots")', () => {
    const mode = (id: string) => ({
      id,
      label: 'Start',
      priority: 2,
      inputLabel: 'Describe it',
      placeholder: 'Describe it',
      useAvailability: () => ({ available: true }),
      Controls: () => null,
    });

    it('refuses a manifest that still has a home key, also from untyped code', () => {
      const stale = {
        ...manifest(),
        home: [{ id: 'mine', priority: 1, Panel: () => null }],
      } as ModuleManifest;
      expectRejected([stale], 'tasks', '"home"');
      // An empty or undefined value is still the removed slot.
      expectRejected([{ ...manifest(), home: undefined } as ModuleManifest], 'tasks', '"home"');
    });

    it("refuses a manifest with the removed homeCount slot: Home's words carry the counts (Home Focus D10)", () => {
      const stale = { ...manifest(), homeCount: () => null } as unknown as ModuleManifest;
      expectRejected([stale], 'tasks', 'homeCount', "Home's words carry the counts");
      expectRejected(
        [{ ...manifest(), homeCount: undefined } as unknown as ModuleManifest],
        'tasks',
        'homeCount',
      );
    });

    it('accepts launch modes and one suggestion and live source per module', () => {
      const registry = createModuleRegistry([
        manifest({ launch: [mode('start')], homeSuggestions: () => null, homeLive: () => null }),
        manifest({ ...notes, launch: [mode('draft')] }),
      ]);
      expect(registry.modules.flatMap((m) => (m.launch ?? []).map((l) => l.id))).toEqual([
        'start',
        'draft',
      ]);
    });

    it('rejects a launch id used twice, within a module or across modules', () => {
      expectRejected([manifest({ launch: [mode('start'), mode('start')] })], 'tasks', 'start');
      expectRejected(
        [manifest({ launch: [mode('start')] }), manifest({ ...notes, launch: [mode('start')] })],
        'notes',
        'launch',
        'start',
      );
    });

    it("rejects a malformed launch id and the shell's own ask", () => {
      expectRejected([manifest({ launch: [mode('Start')] })], 'tasks', 'launch', 'Start');
      expectRejected([manifest({ launch: [mode('ask')] })], 'tasks', 'launch', 'ask');
    });

    it('rejects a launch mode without an availability hook or controls', () => {
      const noHook: Partial<ReturnType<typeof mode>> = mode('start');
      delete noHook.useAvailability;
      expectRejected(
        [manifest({ launch: [noHook as ReturnType<typeof mode>] })],
        'tasks',
        'useAvailability',
      );
      const noControls: Partial<ReturnType<typeof mode>> = mode('start');
      delete noControls.Controls;
      expectRejected(
        [manifest({ launch: [noControls as ReturnType<typeof mode>] })],
        'tasks',
        'Controls',
      );
    });

    it('rejects more than one suggestion or live source in a module', () => {
      const two = [() => null, () => null];
      expectRejected(
        [{ ...manifest(), homeSuggestions: two } as unknown as ModuleManifest],
        'tasks',
        'homeSuggestions',
      );
      expectRejected(
        [{ ...manifest(), homeLive: two } as unknown as ModuleManifest],
        'tasks',
        'homeLive',
      );
    });

    it("registers the app modules with no home key and Threads' Start a thread mode", () => {
      expect(appRegistry.modules.filter((m) => Object.hasOwn(m, 'home'))).toEqual([]);
      expect(appRegistry.modules.filter((m) => Object.hasOwn(m, 'homeCount'))).toEqual([]);
      expect(
        appRegistry.modules.flatMap((m) =>
          (m.launch ?? []).map((l) => [m.id, l.id, l.label, l.priority]),
        ),
      ).toEqual([['threads', 'thread', 'Start a thread', 2]]);
    });
  });

  it.each([Number.NaN, Number.POSITIVE_INFINITY])('rejects a non-finite order (%s)', (order) => {
    expectRejected([manifest({ nav: { placement: 'top', order } })], 'tasks', 'order');
  });

  it('reports a reserved path as reserved, not as malformed', () => {
    expectRejected([manifest({ basePath: '/Admin' })], 'basePath');
    expectRejected([manifest({ basePath: '/admin' })], 'reserved');
  });
});

describe('navigation validation (tab parents and tabs)', () => {
  const threads = manifest({
    id: 'threads',
    label: 'Threads',
    basePath: '/threads',
    nav: { placement: 'top', order: 40 },
    tabs: [{ id: 'sessions', label: 'Sessions', to: '/threads', order: 10 }],
  });
  const loopsTab = manifest({
    id: 'loops',
    label: 'Loops',
    basePath: '/loops',
    nav: { placement: 'tab', order: 20, parent: 'threads' },
  });

  it('accepts a tab whose parent is a top module', () => {
    expect(() => createModuleRegistry([threads, loopsTab])).not.toThrow();
  });

  it('rejects a tab without a parent (a runtime check for untyped manifests)', () => {
    const noParent = manifest({
      id: 'loops',
      label: 'Loops',
      basePath: '/loops',
      nav: { placement: 'tab', order: 20 } as ModuleManifest['nav'],
    });
    expectRejected([threads, noParent], 'loops', 'parent');
  });

  it('rejects a tab whose parent does not exist', () => {
    expectRejected([loopsTab], 'loops', 'parent', 'threads');
  });

  it('rejects a tab whose parent is hidden', () => {
    const hiddenThreads = { ...threads, nav: { placement: 'hidden', order: 1 } } as const;
    expectRejected([hiddenThreads, loopsTab], 'loops', 'parent', 'hidden');
  });

  it('rejects a tab whose parent is itself a tab', () => {
    const notesTab = manifest({
      id: 'notes',
      label: 'Notes',
      basePath: '/notes',
      nav: { placement: 'tab', order: 30, parent: 'loops' },
    });
    expectRejected([threads, loopsTab, notesTab], 'notes', 'parent', 'tab');
  });

  it('rejects duplicate tab ids within a module', () => {
    const dup = manifest({
      tabs: [
        { id: 'a', label: 'A', to: '/tasks', order: 1 },
        { id: 'a', label: 'B', to: '/tasks/b', order: 2 },
      ],
    });
    expectRejected([dup], 'tasks', 'tab id', 'a');
  });

  it('allows the same tab id in two modules', () => {
    const a = manifest({ tabs: [{ id: 'all', label: 'All', to: '/tasks', order: 1 }] });
    const b = manifest({
      id: 'notes',
      basePath: '/notes',
      tabs: [{ id: 'all', label: 'All', to: '/notes', order: 1 }],
    });
    expect(() => createModuleRegistry([a, b])).not.toThrow();
  });

  it.each(['/other', '/tasksx', '/tasks-b/x', '/'] as const)(
    'rejects a tab path outside the base path (%s)',
    (to) => {
      expectRejected([manifest({ tabs: [{ id: 'x', label: 'X', to, order: 1 }] })], 'tasks', to);
    },
  );

  it('accepts the base path itself and a path under it', () => {
    expect(() =>
      createModuleRegistry([
        manifest({
          tabs: [
            { id: 'a', label: 'A', to: '/tasks', order: 1 },
            { id: 'b', label: 'B', to: '/tasks/b/c', order: 2 },
          ],
        }),
      ]),
    ).not.toThrow();
  });
});

describe('the app registry', () => {
  it('builds without throwing', () => {
    expect(appRegistry.modules).toBeDefined();
  });

  it('contains the placeholder tasks module in the top navigation', () => {
    const tasks = appRegistry.get('tasks');
    expect(tasks?.basePath).toBe('/tasks');
    expect(tasks?.label).toBe('Tasks');
    expect(appRegistry.navEntries().map((m) => m.id)).toContain('tasks');
  });

  it('routes every ref prefix under its module basePath', () => {
    for (const m of appRegistry.modules) {
      for (const ref of m.refs ?? []) {
        const route = appRegistry.routeForRef(`${ref.prefix}-1`);
        expect(route?.to.startsWith(m.basePath)).toBe(true);
      }
    }
  });
});

describe('frozen C16 rules (ADR-0021)', () => {
  const sec = (id: string, extra: object = {}) => ({
    id,
    title: id.toUpperCase(),
    order: 10,
    Section: () => null,
    ...extra,
  });
  const ref = {
    prefix: 'T',
    kind: 'task',
    collection: 'tasks',
    route: (r: string) => ({ to: '/tasks/$ref', params: { ref: r } }) as const,
    entityQuery: (r: string) => ({ queryKey: ['tasks', 'entity', r] as const }),
    ChipIcon: () => null,
  };

  it.each(['Bad', '1x', 'a_b', 'a b', ''])('rejects the section id "%s"', (id) => {
    expectRejected([manifest({ settings: [sec(id)] })], 'tasks', 'section id', 'settings');
    expectRejected([manifest({ admin: [sec(id)] })], 'tasks', 'section id', 'admin');
  });

  it('rejects a duplicate section id per surface, allows the same id on two surfaces', () => {
    expectRejected([manifest({ admin: [sec('a'), sec('a')] })], 'tasks', 'duplicate', 'admin', 'a');
    expect(() =>
      createModuleRegistry([manifest({ admin: [sec('a')], settings: [sec('a')] })]),
    ).not.toThrow();
  });

  it('accepts an admin section in a known group and rejects an unknown group (plan D2)', () => {
    for (const group of ['workspace', 'agents', 'plugins', 'system'] as const) {
      expect(() =>
        createModuleRegistry([manifest({ admin: [sec('a', { group })] })]),
      ).not.toThrow();
    }
    expectRejected(
      [manifest({ admin: [sec('a', { group: 'nope' as 'agents' })] })],
      'tasks',
      'group',
      'nope',
      'admin',
    );
  });

  it('rejects `group` on a settings section (admin only)', () => {
    expectRejected(
      [manifest({ settings: [sec('a', { group: 'agents' })] })],
      'tasks',
      'group',
      'settings',
    );
  });

  it('refuses a manifest that still places a section with the removed `after` (plan D2)', () => {
    const stale = { ...sec('a'), after: 'agents' };
    expectRejected(
      [manifest({ admin: [stale] })],
      'tasks',
      'admin section "a" sets after, which was removed: use group',
    );
    expectRejected([manifest({ settings: [stale] })], 'tasks', 'after', 'removed');
  });

  it('rejects a bad or duplicate status item id', () => {
    const item = (id: string) => ({ id, order: 1, Item: () => null });
    expectRejected([manifest({ statusItems: [item('Bad')] })], 'tasks', 'status item id');
    expectRejected([manifest({ statusItems: [item('a'), item('a')] })], 'tasks', 'duplicate', 'a');
  });

  it.each(['Tasks', '1t', 'a-b', '', 'a b'])('rejects the collection "%s"', (collection) => {
    expectRejected([manifest({ refs: [{ ...ref, collection }] })], 'tasks', 'collection');
  });

  it('accepts a collection with an underscore', () => {
    expect(() =>
      createModuleRegistry([manifest({ refs: [{ ...ref, collection: 'run_items' }] })]),
    ).not.toThrow();
  });

  it('rejects persist entries that name another module', () => {
    expectRejected([manifest({ persist: ['notes.list'] })], 'tasks', 'persist', 'notes.list');
    expectRejected([manifest({ persist: ['tasks.nope' as 'tasks.list'] })], 'tasks', 'persist');
    expectRejected([manifest({ persist: ['tasks.aux.'] })], 'tasks', 'persist');
    expect(() =>
      createModuleRegistry([
        manifest({ persist: ['tasks.entity', 'tasks.list', 'tasks.aux.stats'] }),
      ]),
    ).not.toThrow();
  });

  it('rejects an entity key outside the module scope', () => {
    const wrongScope = {
      ...ref,
      entityQuery: () => ({ queryKey: ['notes', 'entity', 'T-1'] as const }),
    };
    expectRejected([manifest({ refs: [wrongScope] })], 'tasks', 'entityQuery', 'notes');
    const wrongShape = {
      ...ref,
      entityQuery: () =>
        ({ queryKey: ['tasks.entity', 'T-1'] }) as unknown as ReturnType<typeof ref.entityQuery>,
    };
    expectRejected([manifest({ refs: [wrongShape] })], 'tasks', 'entityQuery');
  });

  describe('sectionsFor', () => {
    const notesWithSettings = manifest({
      id: 'notes',
      label: 'Notes',
      basePath: '/notes',
      settings: [sec('b', { order: 2, title: 'Zed' }), sec('a', { order: 2, title: 'Alpha' })],
      admin: [sec('only-admin', { roles: ['admin'] })],
    });
    const tasksWithSettings = manifest({
      settings: [sec('prefs', { order: 1 })],
      admin: [sec('queues', { roles: ['admin', 'member'] })],
    });
    const crm = manifest({
      id: 'crm',
      label: 'CRM',
      basePath: '/crm',
      gate: { roles: ['admin'] },
      settings: [sec('fields')],
    });
    const registry = createModuleRegistry([notesWithSettings, tasksWithSettings, crm]);

    it('sorts by order, then title, and builds the path', () => {
      const items = registry.sectionsFor('settings', { role: 'admin' });
      expect(items.map((i) => i.path)).toEqual([
        '/settings/tasks.prefs',
        '/settings/notes.a',
        '/settings/notes.b',
        '/settings/crm.fields',
      ]);
      expect(items[0]?.module.id).toBe('tasks');
      expect(items[0]?.section.id).toBe('prefs');
    });

    it('drops hidden modules and filters by roles', () => {
      expect(registry.sectionsFor('settings', { role: 'member' }).map((i) => i.path)).toEqual([
        '/settings/tasks.prefs',
        '/settings/notes.a',
        '/settings/notes.b',
      ]);
      expect(registry.sectionsFor('admin', { role: 'member' }).map((i) => i.path)).toEqual([
        '/admin/tasks.queues',
      ]);
      expect(registry.sectionsFor('admin', { role: 'admin' }).map((i) => i.path)).toEqual([
        '/admin/notes.only-admin',
        '/admin/tasks.queues',
      ]);
      expect(registry.sectionsFor('admin', { role: 'guest' })).toEqual([]);
    });
  });

  it('types the shell PC spec: collection proposals, scope shell', () => {
    const pc = createModuleRegistry([]).refSpecFor('PC');
    expect(pc?.collection).toBe('proposals');
    expect(pc?.entityQuery('PC-1').queryKey).toEqual(['shell', 'entity', 'PC-1']);
  });
});
