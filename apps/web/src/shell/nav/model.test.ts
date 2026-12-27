import { describe, expect, it } from 'vitest';
import { fixtureModules, fixtureModulesCrmFlagged } from '@/test/fixtures/modules';
import { NAV, type NavConfig } from '../nav.config';
import navConfigSource from '../nav.config.ts?raw';
import { createModuleRegistry } from '../registry';
import { defineModule, type ModuleManifest, type Role } from '../sdk';
import { buildNav, validateNavConfig } from './model';

const registry = createModuleRegistry(fixtureModules);
const viewer = (role: Role = 'member', features: readonly string[] = []) => ({ role, features });

/** The shipped config with Loops placed as a tab of Threads: the generic tab mechanics (ADR-0026). */
const AS_TAB: NavConfig = {
  ...NAV,
  overrides: { ...NAV.overrides, loops: { placement: 'tab', parent: 'threads', order: 20 } },
};

const ids = (items: readonly { id: string }[]) => items.map((i) => i.id);

describe('nav.config.ts', () => {
  it('holds no Loops override: Loops is a top-level module (SHL-FR-02)', () => {
    expect(navConfigSource.split('\n').filter((l) => /^\s*loops:\s*\{/.test(l))).toHaveLength(0);
    expect(NAV.overrides.loops).toBeUndefined();
  });

  it('lists loops after threads in the order', () => {
    expect(NAV.order.indexOf('loops')).toBe(NAV.order.indexOf('threads') + 1);
  });

  it('lists campaigns right after crm, last in the order', () => {
    expect(NAV.order.indexOf('campaigns')).toBe(NAV.order.indexOf('crm') + 1);
    expect(NAV.order.at(-1)).toBe('campaigns');
  });
});

describe('buildNav: top menu', () => {
  it('lists Home first, then Threads and Loops (the core modules), then the visible top modules in the owner order', () => {
    const nav = buildNav(registry, NAV, viewer('admin'));
    expect(ids(nav.top)).toEqual([
      'home',
      'threads',
      'loops',
      'tasks',
      'meetings',
      'notes',
      'web',
      'product',
      'revenue',
      'ab',
      'crm',
    ]);
    expect(nav.top[0]).toMatchObject({ label: 'Home', to: '/' });
    expect(nav.top.find((i) => i.id === 'loops')).toMatchObject({ label: 'Loops', to: '/loops' });
    expect(nav.top.find((i) => i.id === 'web')).toMatchObject({
      label: 'Web analytics',
      to: '/web',
    });
  });

  it('still lets an override place Loops as a tab of Threads, taking it out of the top menu', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'));
    expect(ids(nav.top)).not.toContain('loops');
    expect(ids(nav.groups['threads'] ?? [])).toContain('loops');
  });

  it('ignores unknown ids in the order and appends unlisted modules by nav.order', () => {
    const config: NavConfig = {
      ...AS_TAB,
      order: ['crm', 'ghost', 'home'],
    };
    const nav = buildNav(registry, config, viewer('admin'));
    expect(ids(nav.top).slice(0, 2)).toEqual(['crm', 'home']);
    expect(ids(nav.top).slice(2)).toEqual([
      'tasks',
      'meetings',
      'threads',
      'notes',
      'web',
      'product',
      'revenue',
      'ab',
    ]);
  });

  it('keeps hidden modules out of the top menu', () => {
    const hiddenRegistry = createModuleRegistry(
      fixtureModules.map((m) =>
        m.id === 'revenue' ? defineModule({ ...m, nav: { placement: 'hidden', order: 90 } }) : m,
      ),
    );
    expect(ids(buildNav(hiddenRegistry, AS_TAB, viewer('admin')).top)).not.toContain('revenue');
  });
});

describe('buildNav: gating', () => {
  it('drops a role-gated module from the top, the groups and path matching', () => {
    const nav = buildNav(registry, AS_TAB, viewer('guest'));
    expect(ids(nav.top)).not.toContain('crm');
    expect(nav.groups['crm']).toBeUndefined();
    expect(nav.activeTop('/crm/companies')).toBeUndefined();
    expect(nav.view('/crm')).toBeUndefined();
  });

  it('drops a feature-gated module while the flag is off and shows it when on', () => {
    const flagged = createModuleRegistry(fixtureModulesCrmFlagged);
    expect(ids(buildNav(flagged, AS_TAB, viewer('member')).top)).not.toContain('crm');
    expect(ids(buildNav(flagged, AS_TAB, viewer('member', ['module.crm'])).top)).toContain('crm');
  });

  it('drops a tab whose child module is gated away', () => {
    const gatedLoops = createModuleRegistry(
      fixtureModules.map((m) =>
        m.id === 'loops' ? defineModule({ ...m, gate: { roles: ['admin'] } }) : m,
      ),
    );
    const nav = buildNav(gatedLoops, AS_TAB, viewer('member'));
    expect(ids(nav.groups['threads'] ?? [])).toEqual([]);
    expect(nav.activeTop('/loops/L-3')).toBeUndefined();
    expect(ids(buildNav(gatedLoops, AS_TAB, viewer('admin')).groups['threads'] ?? [])).toEqual([
      'loops',
    ]);
  });
});

describe('buildNav: groups (view-bar tabs)', () => {
  it('gives Threads just the Loops tab while Loops is a tab (Threads has no tabs of its own)', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'));
    expect(nav.groups['threads']).toEqual([{ id: 'loops', label: 'Loops', to: '/loops' }]);
  });

  it('gives Threads no tabs with the shipped NAV', () => {
    const nav = buildNav(registry, NAV, viewer('admin'));
    expect(ids(nav.groups['threads'] ?? [])).toEqual([]);
    expect(nav.groups['loops'] ?? []).toEqual([]);
  });

  it('sorts a module own tabs by order', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'));
    expect(ids(nav.groups['meetings'] ?? [])).toEqual(['all', 'actions', 'recorder']);
  });

  it('only has groups for top modules', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'));
    expect(nav.groups['loops']).toBeUndefined();
  });

  it('treats a tab with a missing or tab-placed parent as unreachable (defence for overrides)', () => {
    const bad: NavConfig = {
      ...AS_TAB,
      overrides: {
        loops: { placement: 'tab', parent: 'notes', order: 1 },
        notes: { placement: 'tab', parent: 'threads', order: 2 },
      },
    };
    const nav = buildNav(registry, bad, viewer('admin'));
    expect(ids(nav.top)).not.toContain('notes');
    expect(ids(nav.top)).not.toContain('loops');
    expect(ids(nav.groups['threads'] ?? [])).toContain('notes');
    expect(ids(nav.groups['threads'] ?? [])).not.toContain('loops');
  });
});

describe('buildNav: activeTop (segment-aware)', () => {
  const nav = buildNav(registry, AS_TAB, viewer('admin'));

  it.each([
    ['/', 'home'],
    ['/tasks', 'tasks'],
    ['/tasks/T-205', 'tasks'],
    ['/meetings/M-41', 'meetings'],
    ['/web', 'web'],
    ['/web/events', 'web'],
    ['/crm/companies/C-41', 'crm'],
  ])('%s is %s', (path, id) => {
    expect(nav.activeTop(path)?.id).toBe(id);
  });

  it.each(['/webinars', '/webinars/1', '/tasksx', '/inbox', '/search', '/settings', '/r/T-1'])(
    '%s is no top item',
    (path) => {
      expect(nav.activeTop(path)).toBeUndefined();
    },
  );

  it('makes Threads active on /loops/* while Loops is a tab', () => {
    expect(nav.activeTop('/loops')?.id).toBe('threads');
    expect(nav.activeTop('/loops/L-3')?.id).toBe('threads');
    expect(nav.activeTop('/loops/L-3/runs/42')?.id).toBe('threads');
    expect(nav.activeTop('/threads/pool')?.id).toBe('threads');
  });

  it('makes Loops active on its own once promoted', () => {
    const promoted = buildNav(registry, NAV, viewer('admin'));
    expect(promoted.activeTop('/loops/L-3')?.id).toBe('loops');
    expect(promoted.activeTop('/threads')?.id).toBe('threads');
  });

  it('does not treat a longer sibling prefix as a match', () => {
    const modules: ModuleManifest[] = [
      defineModule({
        id: 'web',
        label: 'Web',
        icon: 'web',
        basePath: '/web',
        nav: { placement: 'top', order: 1 },
      }),
      defineModule({
        id: 'product',
        label: 'Product',
        icon: 'product',
        basePath: '/web-product',
        nav: { placement: 'top', order: 2 },
      }),
    ];
    const n = buildNav(createModuleRegistry(modules), AS_TAB, viewer('admin'));
    expect(n.activeTop('/web-product/x')?.id).toBe('product');
    expect(n.activeTop('/web/x')?.id).toBe('web');
  });
});

describe('buildNav: view', () => {
  it('gives Threads title, tabs and the Loops tab on /loops/L-3 while Loops is a tab', () => {
    const view = buildNav(registry, AS_TAB, viewer('admin')).view('/loops/L-3');
    expect(view).toMatchObject({ title: 'Threads', icon: 'threads' });
    expect(ids(view?.tabs ?? [])).toEqual(['loops']);
    expect(view?.activeTab?.id).toBe('loops');
  });

  it('gives a tab module its own title when the parent module is not registered (Loops before Threads)', () => {
    const withoutThreads = createModuleRegistry(fixtureModules.filter((m) => m.id !== 'threads'));
    const nav = buildNav(withoutThreads, AS_TAB, viewer('admin'));
    for (const path of ['/loops', '/loops/L-3', '/loops/L-3/runs/4']) {
      expect(nav.view(path)).toMatchObject({
        id: 'loops',
        title: 'Loops',
        icon: 'loops',
        tabs: [],
      });
    }
    expect(nav.view('/loopsy')).toBeUndefined();
    expect(ids(nav.top)).not.toContain('loops');
    // With the parent registered the parent's title wins.
    expect(buildNav(registry, AS_TAB, viewer('admin')).view('/loops/L-3')?.title).toBe('Threads');
  });

  it('picks the longest matching tab', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'));
    expect(nav.view('/meetings')?.activeTab?.id).toBe('all');
    expect(nav.view('/meetings/M-41')?.activeTab?.id).toBe('all');
    expect(nav.view('/meetings/actions')?.activeTab?.id).toBe('actions');
  });

  it('gives Loops its own title and no tabs once promoted', () => {
    const view = buildNav(registry, NAV, viewer('admin')).view('/loops');
    expect(view).toMatchObject({ title: 'Loops', icon: 'loops' });
    expect(view?.tabs).toEqual([]);
    expect(view?.activeTab).toBeUndefined();
  });

  it('gives Home its view and none to shell routes or unknown paths', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'));
    expect(nav.view('/')).toMatchObject({ title: 'Home', tabs: [] });
    expect(nav.view('/inbox')).toBeUndefined();
    expect(nav.view('/webinars')).toBeUndefined();
  });

  it('takes the module tab at the base path for a sub-path no tab claims', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'));
    expect(nav.view('/web/other')?.activeTab?.id).toBe('overview');
    expect(nav.view('/web/events')?.activeTab?.id).toBe('events');
  });
});

describe('nav.config validation', () => {
  it('types an override: a tab needs its parent', () => {
    const ok: NavConfig = {
      order: ['home'],
      overrides: { loops: { placement: 'tab', parent: 'threads' } },
    };
    expect(ok.overrides.loops?.placement).toBe('tab');
    const bad: NavConfig = {
      order: ['home'],
      // @ts-expect-error a tab without a parent does not typecheck
      overrides: { loops: { placement: 'tab' } },
    };
    expect(bad.overrides.loops).toBeDefined();
  });

  it('accepts the shipped config', () => {
    expect(() => {
      validateNavConfig(registry, NAV);
    }).not.toThrow();
  });

  const withOverride = (overrides: NavConfig['overrides']): NavConfig => ({ ...AS_TAB, overrides });

  it('throws on a tab without a parent (untyped config)', () => {
    const config = withOverride({ loops: { placement: 'tab' } as never });
    expect(() => {
      validateNavConfig(registry, config);
    }).toThrow(/loops.*parent/);
  });

  it('lets a tab whose parent module the registry does not hold pass (buildNav drops it)', () => {
    const without = createModuleRegistry(fixtureModules.filter((m) => m.id !== 'threads'));
    expect(() => {
      validateNavConfig(without, AS_TAB);
    }).not.toThrow();
  });

  it('throws on a parent that is itself, is hidden, or is itself a tab', () => {
    expect(() => {
      validateNavConfig(registry, withOverride({ loops: { placement: 'tab', parent: 'loops' } }));
    }).toThrow(/not another module/);
    expect(() => {
      validateNavConfig(
        registry,
        withOverride({
          loops: { placement: 'tab', parent: 'threads' },
          threads: { placement: 'hidden' },
        }),
      );
    }).toThrow(/hidden/);
    expect(() => {
      validateNavConfig(
        registry,
        withOverride({
          loops: { placement: 'tab', parent: 'threads' },
          threads: { placement: 'tab', parent: 'tasks' },
        }),
      );
    }).toThrow(/itself a tab/);
  });
});

describe('buildNav: tab counts (AG7b D10)', () => {
  const Count = () => null;
  const counted = createModuleRegistry(
    fixtureModules.map((m) => (m.id === 'loops' ? defineModule({ ...m, navCount: Count }) : m)),
  );

  it('hands the count of a module placed as a tab to its tab', () => {
    const tabs = buildNav(counted, AS_TAB, viewer('admin')).groups['threads'] ?? [];
    expect(tabs.find((t) => t.id === 'loops')?.Count).toBe(Count);
    // Tabs of a module without a count carry none.
    expect(buildNav(registry, AS_TAB, viewer('admin')).groups['threads']?.[0]).not.toHaveProperty(
      'Count',
    );
  });

  it('ignores the count once the module is promoted to the top menu', () => {
    const nav = buildNav(counted, NAV, viewer('admin'));
    expect(ids(nav.groups['threads'] ?? [])).toEqual([]);
    const item = nav.top.find((i) => i.id === 'loops');
    expect(item).toBeDefined();
    expect(item).not.toHaveProperty('Count');
    expect(nav.view('/loops')?.tabs).toEqual([]);
  });
});

describe('buildNav: modules switched off in the current project (PJ2 D5)', () => {
  const MEETINGS_OFF = ['meetings'];

  it('drops a disabled module from the top menu, the groups and path matching', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'), MEETINGS_OFF);
    expect(ids(nav.top)).not.toContain('meetings');
    expect(nav.groups['meetings']).toBeUndefined();
    expect(nav.activeTop('/meetings/actions')).toBeUndefined();
    expect(ids(nav.top)).toContain('tasks');
  });

  it('keeps Home even when every module is off', () => {
    const nav = buildNav(
      registry,
      NAV,
      viewer('admin'),
      registry.modules.map((m) => m.id),
    );
    expect(ids(nav.top)).toEqual(['home']);
    expect(nav.activeTop('/')?.id).toBe('home');
  });

  it('drops a module placed as a tab from its parent', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'), ['loops']);
    expect(ids(nav.groups['threads'] ?? [])).not.toContain('loops');
  });

  it('drops the tabs of a disabled parent along with it', () => {
    const nav = buildNav(registry, AS_TAB, viewer('admin'), ['threads']);
    expect(ids(nav.top)).not.toContain('threads');
    expect(nav.groups['threads']).toBeUndefined();
  });

  it('drops the status items of a disabled module', () => {
    const Item = () => null;
    const withStatus = createModuleRegistry(
      fixtureModules.map((m) =>
        m.id === 'meetings' || m.id === 'tasks'
          ? defineModule({
              ...m,
              statusItems: [{ id: `${m.id}-status`, order: 10, Item }],
            })
          : m,
      ),
    );
    expect(buildNav(withStatus, NAV, viewer('admin')).statusItems.map((s) => s.key)).toEqual([
      'tasks/tasks-status',
      'meetings/meetings-status',
    ]);
    expect(
      buildNav(withStatus, NAV, viewer('admin'), MEETINGS_OFF).statusItems.map((s) => s.key),
    ).toEqual(['tasks/tasks-status']);
  });

  it('is unchanged with nothing disabled', () => {
    expect(ids(buildNav(registry, NAV, viewer('admin'), []).top)).toEqual(
      ids(buildNav(registry, NAV, viewer('admin')).top),
    );
  });
});
