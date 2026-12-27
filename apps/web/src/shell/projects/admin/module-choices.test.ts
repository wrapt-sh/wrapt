import { describe, expect, it } from 'vitest';
import { modules } from '@/modules';
import type { PluginState } from '@/shell/plugins/queries';
import { moduleChoices } from './module-choices';

const project = (...ids: string[]) => ({ modules: ids.map((id) => ({ id, enabled: true })) });
const states = (entries: [string, PluginState][]) => new Map(entries);

describe('moduleChoices (New project)', () => {
  it('offers every switchable module of the app while every plugin is enabled', () => {
    const all = moduleChoices([], modules, states([]));
    expect(all.map((m) => m.label)).toEqual([
      'Tasks',
      'Meetings',
      'Threads',
      'Loops',
      'Notes',
      'Boards',
      'Web Analytics',
      'Product Analytics',
      'Revenue Analytics',
      'A/B Tests',
      'CRM',
      'Campaigns',
    ]);
  });

  it('leaves out a module whose plugin is disabled, in maintenance or purged, by the plugin id', () => {
    const ids = moduleChoices(
      [],
      modules,
      states([
        ['ab-tests', 'purged'],
        ['web-analytics', 'disabled'],
        ['boards', 'maintenance'],
        ['crm', 'enabled'],
      ]),
    ).map((m) => m.id);
    expect(ids).not.toContain('ab');
    expect(ids).not.toContain('web');
    expect(ids).not.toContain('boards');
    expect(ids).toContain('crm');
  });

  it('follows the server’s switchable list when the bootstrap has one', () => {
    const ids = moduleChoices([project('crm', 'tasks'), project('notes')], modules, states([]));
    expect(ids.map((m) => m.id)).toEqual(['tasks', 'notes', 'crm']);
  });

  it('leaves out a module this Wrapt has no manifest for', () => {
    const ids = moduleChoices(
      [project('tasks', 'gadgets')],
      modules.filter((m) => m.id !== 'tasks'),
      states([]),
    );
    expect(ids).toEqual([]);
  });

  it('names a plugin module the app does not know by its manifest and lists it last', () => {
    const extra = { id: 'surveys', plugin: 'survey-forms', label: 'Survey forms' };
    const ids = moduleChoices([project('crm', 'surveys')], [extra, ...modules], states([]));
    expect(ids).toEqual([
      { id: 'crm', label: 'CRM' },
      { id: 'surveys', label: 'Survey forms' },
    ]);
  });
});
