import { describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import { NAV } from '@/shell/nav.config';
import { buildNav } from '@/shell/nav/model';
import { matchLocal } from '@/shell/palette/match';
import { createModuleRegistry } from '@/shell/registry';
import type { CommandContext, ModuleManifest } from '@/shell/sdk';
import { pluginDisabledModules } from './use-plugin-states';

const registry = createModuleRegistry(modules);
const features = modules.flatMap((m: ModuleManifest) => (m.gate?.feature ? [m.gate.feature] : []));
const viewer = { role: 'admin' as const, features };

/** With every plugin enabled the shell is the one it was before plugins existed (PL2). */
describe('every plugin enabled', () => {
  it('lists the first-party modules in the presentation order of modules/index.ts', () => {
    expect(modules.map((m) => m.id)).toEqual([
      'tasks',
      'notes',
      'boards',
      'threads',
      'loops',
      'meetings',
      'web',
      'product',
      'revenue',
      'ab',
      'crm',
      'campaigns',
    ]);
  });

  it('maps every module to the plugin the server lists, so a disabled plugin hides it', () => {
    // The ids `GET /api/v1/plugins/availability` returns for the three modules whose id differs.
    const owners = { web: 'web-analytics', product: 'product-analytics', ab: 'ab-tests' };
    for (const [moduleId, plugin] of Object.entries(owners)) {
      const states = new Map([[plugin, 'disabled' as const]]);
      expect(pluginDisabledModules(modules, states)).toEqual([moduleId]);
    }
  });

  it('hides no module', () => {
    expect(pluginDisabledModules(registry.modules, new Map())).toEqual([]);
    const allEnabled = new Map(
      ['tasks', 'notes', 'boards', 'threads', 'loops', 'meetings', 'crm'].map((id) => [
        id,
        'enabled' as const,
      ]),
    );
    expect(pluginDisabledModules(registry.modules, allEnabled)).toEqual([]);
  });

  it('builds the navigation model it built without plugin states', () => {
    const before = buildNav(registry, NAV, viewer);
    const after = buildNav(
      registry,
      NAV,
      viewer,
      pluginDisabledModules(registry.modules, new Map()),
    );
    const shape = (nav: typeof before) => ({
      top: nav.top.map((i) => [i.id, i.label, i.icon, i.to]),
      groups: Object.fromEntries(
        Object.entries(nav.groups).map(([id, tabs]) => [id, tabs.map((t) => [t.id, t.to])]),
      ),
      status: nav.statusItems.map((s) => s.key),
    });
    expect(shape(after)).toEqual(shape(before));
    expect(shape(before).top.map(([id]) => id)[0]).toBe('home');
    expect(shape(before).top.length).toBeGreaterThan(1);
  });

  it('keeps New task the first palette command that matches "new"', () => {
    const ctx: CommandContext = {
      route: '/',
      refsInView: [],
      selection: [],
      user: { id: 'u-admin', role: 'admin' },
    };
    const hidden = pluginDisabledModules(registry.modules, new Map());
    const titles = registry
      .visibleModules(viewer)
      .filter((m) => !hidden.includes(m.id))
      .flatMap((m) => (m.commands ? m.commands(ctx) : []))
      .map((c) => c.title);
    expect(titles.find((title) => matchLocal(title, 'new') !== null)).toBe('New task');
  });
});
