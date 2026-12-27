import { describe, expect, it } from 'vitest';
import {
  actionsFor,
  dependentsOf,
  modulesProvided,
  sortPlugins,
  stateLabel,
  type PluginRow,
} from './model';

function plugin(id: string, over: Partial<PluginRow> = {}): PluginRow {
  return {
    id,
    name: id.charAt(0).toUpperCase() + id.slice(1),
    version: '0.1.0',
    tier: 'native',
    kind: 'module',
    state: 'enabled',
    removable: false,
    core: false,
    requires: [],
    marketplace: 'first-party',
    updated_at: '2026-11-20T10:00:00Z',
    ...over,
  };
}

describe('dependentsOf', () => {
  const notes = plugin('notes');
  const tasks = plugin('tasks', { name: 'Tasks', requires: ['notes'] });
  const crm = plugin('crm', { name: 'CRM', requires: ['notes', 'tasks'] });
  const boards = plugin('boards');
  const all = [notes, tasks, crm, boards];

  it('lists every plugin that requires it, in list order', () => {
    expect(dependentsOf(notes, all).map((p) => p.id)).toEqual(['tasks', 'crm']);
    expect(dependentsOf(tasks, all).map((p) => p.id)).toEqual(['crm']);
  });

  it('is empty for a plugin nobody requires', () => {
    expect(dependentsOf(boards, all)).toEqual([]);
    expect(dependentsOf(crm, all)).toEqual([]);
  });
});

describe('modulesProvided', () => {
  const modules = [
    { id: 'tasks', label: 'Tasks' },
    { id: 'ab', plugin: 'ab-tests', label: 'A/B Tests' },
    { id: 'web', plugin: 'web-analytics', label: 'Web Analytics' },
    { id: 'product', plugin: 'product-analytics', label: 'Product Analytics' },
    { id: 'reports', plugin: 'tasks', label: 'Reports' },
  ];

  it('falls back to the module id when the manifest names no plugin', () => {
    expect(modulesProvided(plugin('tasks'), modules)).toEqual([
      { id: 'tasks', label: 'Tasks' },
      { id: 'reports', label: 'Reports' },
    ]);
  });

  it.each([
    ['ab-tests', 'ab', 'A/B Tests'],
    ['web-analytics', 'web', 'Web Analytics'],
    ['product-analytics', 'product', 'Product Analytics'],
  ])('maps the plugin %s to the module %s', (pluginId, moduleId, label) => {
    expect(modulesProvided(plugin(pluginId), modules)).toEqual([{ id: moduleId, label }]);
  });

  it('does not match a module by its own id when the manifest names another plugin', () => {
    expect(modulesProvided(plugin('ab'), modules)).toEqual([]);
  });

  it('is empty for a plugin no module names', () => {
    expect(modulesProvided(plugin('shell'), modules)).toEqual([]);
  });
});

describe('actionsFor', () => {
  const notes = plugin('notes', { name: 'Notes' });
  const tasks = plugin('tasks', { name: 'Tasks', requires: ['notes'] });
  const crm = plugin('crm', { name: 'CRM', requires: ['notes'] });

  it('offers nothing for a core plugin and explains purge', () => {
    const core = plugin('loops', { core: true, name: 'Loops' });
    const a = actionsFor(core, [core]);
    expect(a.enable.offered).toBe(false);
    expect(a.disable.offered).toBe(false);
    expect(a.remove.offered).toBe(false);
    expect(a.purge).toEqual({
      offered: false,
      enabled: false,
      reason: 'Core plugin. It cannot be switched off.',
    });
  });

  it('offers Disable for an enabled plugin nobody requires', () => {
    const a = actionsFor(tasks, [notes, tasks]);
    expect(a.disable).toEqual({ offered: true, enabled: true });
    expect(a.enable.offered).toBe(false);
    expect(a.purge.offered).toBe(false);
  });

  it('hides Remove unless the plugin is removable and says why', () => {
    const a = actionsFor(tasks, [notes, tasks]);
    expect(a.remove.offered).toBe(false);
    expect(a.remove.reason).toBe(
      'Not removable yet: other parts of Wrapt still depend on it. Disable is the switch.',
    );
    const r = plugin('tasks', { removable: true });
    expect(actionsFor(r, [r]).remove).toEqual({ offered: true, enabled: true });
  });

  it('disables Disable and Remove while enabled dependents need the plugin', () => {
    const removable = plugin('notes', { name: 'Notes', removable: true });
    const a = actionsFor(removable, [removable, tasks, crm]);
    expect(a.disable).toEqual({ offered: true, enabled: false, reason: 'Required by Tasks, CRM' });
    expect(a.remove).toEqual({ offered: true, enabled: false, reason: 'Required by Tasks, CRM' });
  });

  it('counts only enabled dependents', () => {
    const offTasks = plugin('tasks', { name: 'Tasks', requires: ['notes'], state: 'disabled' });
    const maint = plugin('crm', { name: 'CRM', requires: ['notes'], state: 'maintenance' });
    const a = actionsFor(notes, [notes, offTasks, maint]);
    expect(a.disable).toEqual({ offered: true, enabled: true });
    const mixed = actionsFor(notes, [notes, offTasks, crm]);
    expect(mixed.disable.reason).toBe('Required by CRM');
  });

  it('offers Enable when its disabled requirements are switched on in the same step', () => {
    const offNotes = plugin('notes', { name: 'Notes', state: 'disabled' });
    const off = plugin('tasks', { name: 'Tasks', requires: ['notes'], state: 'disabled' });
    expect(actionsFor(off, [offNotes, off]).enable).toEqual({ offered: true, enabled: true });
  });

  it('offers Enable for a disabled plugin whose requirements are enabled', () => {
    const off = plugin('tasks', { name: 'Tasks', requires: ['notes'], state: 'disabled' });
    const a = actionsFor(off, [notes, off]);
    expect(a.enable).toEqual({ offered: true, enabled: true });
    expect(a.disable.offered).toBe(false);
    expect(a.purge.offered).toBe(false);
  });

  it('disables Enable when a required plugin cannot be switched on with it', () => {
    // Removed, and not a foundation: it comes back through the marketplace flow, not this step.
    const offNotes = plugin('notes', { name: 'Notes', state: 'maintenance' });
    const off = plugin('tasks', { name: 'Tasks', requires: ['notes'], state: 'disabled' });
    expect(actionsFor(off, [offNotes, off]).enable).toEqual({
      offered: true,
      enabled: false,
      reason: 'Needs Notes enabled first',
    });
  });

  it('names several missing requirements, and falls back to the id for an unlisted one', () => {
    const offNotes = plugin('notes', { name: 'Notes', state: 'maintenance' });
    const off = plugin('tasks', { requires: ['notes', 'ghost'], state: 'disabled' });
    expect(actionsFor(off, [offNotes, off]).enable.reason).toBe('Needs Notes, ghost enabled first');
  });

  it('offers Remove for a removable disabled plugin', () => {
    const off = plugin('tasks', { state: 'disabled', removable: true });
    expect(actionsFor(off, [off]).remove).toEqual({ offered: true, enabled: true });
    const fixed = plugin('tasks', { state: 'disabled', removable: false });
    expect(actionsFor(fixed, [fixed]).remove.offered).toBe(false);
  });

  it('offers Enable and Purge, not Disable or Remove, in maintenance', () => {
    const m = plugin('tasks', { name: 'Tasks', requires: ['notes'], state: 'maintenance' });
    const a = actionsFor(m, [notes, m]);
    expect(a.enable).toEqual({ offered: true, enabled: true });
    expect(a.purge).toEqual({ offered: true, enabled: true });
    expect(a.disable.offered).toBe(false);
    expect(a.remove.offered).toBe(false);
  });

  it('applies the requirement rule to Enable in maintenance', () => {
    const offNotes = plugin('notes', { name: 'Notes', state: 'purged' });
    const m = plugin('tasks', { requires: ['notes'], state: 'maintenance' });
    expect(actionsFor(m, [offNotes, m]).enable).toEqual({
      offered: true,
      enabled: false,
      reason: 'Needs Notes enabled first',
    });
  });

  it('offers nothing for a purged plugin and explains Enable', () => {
    const p = plugin('tasks', { state: 'purged' });
    const a = actionsFor(p, [p]);
    expect(a.enable).toEqual({
      offered: false,
      enabled: false,
      reason: 'Purged. Install it again from a marketplace.',
    });
    expect(a.disable.offered).toBe(false);
    expect(a.remove.offered).toBe(false);
    expect(a.purge.offered).toBe(false);
  });
});

describe('stateLabel and sortPlugins', () => {
  it('labels every state', () => {
    expect(stateLabel('enabled')).toBe('Enabled');
    expect(stateLabel('disabled')).toBe('Disabled');
    expect(stateLabel('maintenance')).toBe('Maintenance');
    expect(stateLabel('purged')).toBe('Purged');
  });

  it('sorts by name, then id, without changing the input', () => {
    const input = [
      plugin('b', { name: 'Notes' }),
      plugin('a', { name: 'notes' }),
      plugin('c', { name: 'Boards' }),
    ];
    const sorted = sortPlugins(input);
    expect(sorted.map((p) => p.id)).toEqual(['c', 'a', 'b']);
    expect(input.map((p) => p.id)).toEqual(['b', 'a', 'c']);
  });
});
