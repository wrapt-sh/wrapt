import { describe, expect, it } from 'vitest';
import { FIRST_PARTY_PLUGINS } from './first-party.gen';
import { missingPluginAt, moduleIsHere } from './missing';
import { pluginIsOn } from './use-plugin-enabled';

const registry = {
  modules: [
    { id: 'threads', basePath: '/threads' },
    { id: 'loops', basePath: '/loops' },
  ],
} as unknown as Parameters<typeof missingPluginAt>[1];

describe('a plugin that is not installed', () => {
  it('is found by the address of any of its pages', () => {
    const withPages = FIRST_PARTY_PLUGINS.filter((plugin) => plugin.path !== null);
    expect(withPages.length).toBeGreaterThan(5);
    for (const plugin of withPages)
      expect(missingPluginAt(`${String(plugin.path)}/some/page`, registry)?.name).toBe(plugin.name);
  });

  it('is not named for a module that is here, nor for an address nobody has', () => {
    for (const path of ['/threads/TH-1', '/loops', '/', '/nothing-here'])
      expect(missingPluginAt(path, registry)).toBeUndefined();
  });

  it('changes no list in the build that has every plugin', () => {
    expect(moduleIsHere('tasks', registry)).toBe(true);
  });
});

describe('the state of a plugin', () => {
  it('counts as enabled in the build with every plugin until the server says otherwise', () => {
    expect(pluginIsOn(undefined, 'tasks', registry.modules)).toBe(true);
    expect(pluginIsOn('enabled', 'tasks', registry.modules)).toBe(true);
    expect(pluginIsOn('disabled', 'tasks', registry.modules)).toBe(false);
  });
});
