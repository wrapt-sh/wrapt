import { describe, expect, it } from 'vitest';
import {
  companyWrites,
  createBody,
  cronOf,
  editedDefinition,
  emptyState,
  fieldOf,
  eventTypesOf,
  isPluginWrite,
  keepsUnavailable,
  pluginFieldVisible,
  pluginPicker,
  stateFromDefinition,
  templateDefinition,
  triggersOf,
  toolProblem,
  withPluginTool,
  withoutPluginRef,
  withPrompt,
  withTemplate,
  withTrigger,
  writeTools,
} from './dialog-model';
import type { LoopDefinition, PluginToolListing, TemplateInfo, TriggerDef } from './types';

const digest = {
  id: 'weekly_digest',
  name: 'Weekly work digest',
  description: 'Every Monday morning, writes a note.',
  instructions: 'Write the weekly digest note: what shipped, what slipped, what is next.',
  trigger: { kind: 'cron', cron: '0 8 * * 1', timezone: 'UTC', catch_up: 'none' },
  inputs: [
    { name: 'space', type: 'string', required: true, description: '' },
    { name: 'period_days', type: 'integer', required: false, default: 7, description: '' },
  ],
} as unknown as TemplateInfo;

describe('the dialog model (D11)', () => {
  it('maps a preset to its cron and a template trigger to its preset', () => {
    const s = withTrigger(emptyState('Europe/Berlin'), { kind: 'cron', cron: '0 8 * * 1-5' });
    expect(s.schedule).toBe('weekdays');
    expect(cronOf(s)).toBe('0 8 * * 1-5');
    expect(withTrigger(s, { kind: 'cron', cron: '5 4 * * *' }).schedule).toBe('custom');
  });

  it('sends an explicit manual trigger when started by hand, also for a template', () => {
    const s = { ...withTemplate(emptyState('UTC'), digest), schedule: 'manual' as const };
    expect(triggersOf(s)).toEqual([{ kind: 'manual' }]);
    expect(createBody({ ...s, inputs: { space: 'x' } }, digest).definition.triggers).toEqual([
      { kind: 'manual' },
    ]);
  });

  it('starts a template loop with the template instructions and sends them back untouched', () => {
    const s = { ...withTemplate(emptyState('UTC'), digest), inputs: { space: 'x' } };
    expect(s.instructions).toBe(digest.instructions);
    expect(createBody(s, digest).definition.instructions).toBe(digest.instructions);
  });

  it('keeps the template catch-up only while its cron is unchanged', () => {
    const s = withTemplate(emptyState('UTC'), digest);
    expect(triggersOf(s)).toEqual([
      { kind: 'cron', cron: '0 8 * * 1', timezone: 'UTC', catch_up: 'none' },
    ]);
    expect(triggersOf({ ...s, schedule: 'daily' })).toEqual([
      { kind: 'cron', cron: '0 9 * * *', timezone: 'UTC' },
    ]);
  });

  it('numbers template inputs and leaves empty ones out', () => {
    const s = {
      ...withTemplate(emptyState('UTC'), digest),
      inputs: { space: ' s1 ', period_days: '14' },
    };
    expect(createBody(s, digest).definition.inputs).toEqual({ space: 's1', period_days: 14 });
    expect(
      createBody({ ...s, inputs: { space: 's1', period_days: '' } }, digest).definition.inputs,
    ).toEqual({
      space: 's1',
    });
  });

  it('round-trips a custom definition and keeps what the dialog has no control for', () => {
    const base = {
      class: 'sandbox',
      agent: 'codex',
      instructions: 'Do it.',
      reads: { integrations: ['github'], internet: { search: true, fetch: false } },
      writes: ['crm.update_company'],
      output: { policy: 'direct_above', min_confidence: 0.85 },
      task_mode: 'create',
      limits: { tool_calls: 5 },
      triggers: [{ kind: 'cron', cron: '0 * * * *', timezone: 'UTC', catch_up: 'last_only' }],
    } as const;
    const s = stateFromDefinition(base as never, 'Loop', 'T-3', 'UTC');
    expect(s).toMatchObject({ kind: 'sandbox', agent: 'codex', threshold: '85', taskRef: 'T-3' });
    const out = editedDefinition(base as never, s, undefined);
    expect(out).toMatchObject({
      class: 'sandbox',
      agent: 'codex',
      limits: { tool_calls: 5 },
      output: { policy: 'direct_above', min_confidence: 0.85 },
      writes: ['crm.update_company'],
      triggers: [{ kind: 'cron', cron: '0 * * * *', timezone: 'UTC', catch_up: 'last_only' }],
    });
    expect(out.reads).toEqual({
      integrations: ['github'],
      internet: { search: true, fetch: false },
    });
  });

  it('sends no modules or data classes, also when the stored version still has them', () => {
    const body = createBody({ ...emptyState('UTC'), name: 'Loop' }, undefined);
    expect(body.definition.reads).toEqual({
      integrations: [],
      internet: { search: false, fetch: false },
    });
    const legacy = {
      class: 'agent',
      instructions: 'Do it.',
      reads: { modules: ['crm'], integrations: ['github'], data_classes: ['finance'] },
      triggers: [{ kind: 'manual' }],
    } as const;
    const s = stateFromDefinition(legacy as never, 'Loop', null, 'UTC');
    const out = editedDefinition(legacy as never, s, undefined);
    expect(out.reads).toEqual({
      integrations: ['github'],
      internet: { search: false, fetch: false },
    });
  });

  it('an Edit that changes only instructions keeps guards and integration scopes', () => {
    const base = {
      class: 'agent',
      instructions: 'Do it.',
      reads: {
        integrations: ['github'],
        internet: { search: true, fetch: false },
      },
      writes: ['notes.create'],
      output: {
        policy: 'direct_above',
        min_confidence: 0.9,
        guards: [{ name: 'no_pii', kind: 'regex' }],
      },
      task_mode: 'suggest',
      triggers: [{ kind: 'manual' }],
    } as const;
    const s = stateFromDefinition(base as never, 'Loop', null, 'UTC');
    const out = editedDefinition(base as never, { ...s, instructions: 'New text.' }, undefined);
    expect(out).toEqual({ ...base, instructions: 'New text.' });
  });

  it('a VM loop sends machine.project and an optional branch, never machine.repos (G2)', () => {
    const vm = { ...emptyState('UTC'), name: 'Triage', kind: 'sandbox' as const };
    expect(createBody(vm, undefined).definition.machine).toBeUndefined();
    expect(createBody({ ...vm, project: 'p1' }, undefined).definition.machine).toEqual({
      project: 'p1',
    });
    expect(
      createBody({ ...vm, project: 'p1', branch: ' dev ' }, undefined).definition.machine,
    ).toEqual({ project: 'p1', branch: 'dev' });
    // A branch without a project is not sent; an agent loop has no machine.
    expect(createBody({ ...vm, branch: 'dev' }, undefined).definition.machine).toBeUndefined();
    expect(
      createBody({ ...vm, kind: 'agent', project: 'p1' }, undefined).definition.machine,
    ).toBeUndefined();
  });

  it('reads machine.project back, and a legacy machine.repos opens with no project (G2)', () => {
    const named = {
      class: 'sandbox',
      machine: { project: 'p1', branch: 'dev', size: 'large' },
      triggers: [{ kind: 'manual' }],
    };
    const s = stateFromDefinition(named as never, 'VM', null, 'UTC');
    expect(s).toMatchObject({ project: 'p1', branch: 'dev', legacyRepos: false });
    // The other machine members stay as the loop has them.
    expect(editedDefinition(named as never, s, undefined).machine).toEqual(named.machine);
    const legacy = {
      class: 'sandbox',
      machine: { repos: [{ repo: 'acme/web', base_branch: 'trunk' }], size: 'large' },
      triggers: [{ kind: 'manual' }],
    };
    const l = stateFromDefinition(legacy as never, 'VM', null, 'UTC');
    expect(l).toMatchObject({ project: '', legacyRepos: true });
    // Without a project the repos stay untouched: the server then names the field (422).
    expect(editedDefinition(legacy as never, l, undefined).machine).toEqual(legacy.machine);
    // With a project the repos are replaced by it.
    expect(editedDefinition(legacy as never, { ...l, project: 'p2' }, undefined).machine).toEqual({
      size: 'large',
      project: 'p2',
    });
  });

  it('maps problem pointers to fields', () => {
    expect(fieldOf('/definition/machine/repos')).toBe('project');
    expect(fieldOf('/definition/machine/project')).toBe('project');
    expect(fieldOf('/name')).toBe('name');
    expect(fieldOf('/definition/inputs/period_days')).toBe('input:period_days');
    expect(fieldOf('/definition/triggers/0/cron')).toBe('schedule');
    expect(fieldOf('/somewhere')).toBe('form');
  });

  describe('event triggers (CM5 A8)', () => {
    const eventTrigger = {
      kind: 'event',
      event_types: ['campaigns.window.opened', 'campaigns.window.closed'],
      event_filter: { kind: 'launch' },
    } as unknown as TriggerDef;
    const eventTemplate = { ...digest, trigger: eventTrigger } as unknown as TemplateInfo;

    it('shows an event trigger as its own schedule and names the event types', () => {
      const s = withTrigger(emptyState('UTC'), eventTrigger);
      expect(s.schedule).toBe('event');
      expect(cronOf(s)).toBeNull();
      expect(eventTypesOf(s)).toEqual(['campaigns.window.opened', 'campaigns.window.closed']);
      expect(eventTypesOf(emptyState('UTC'))).toEqual([]);
    });

    it('sends a template event trigger unchanged on create', () => {
      const s = {
        ...withTemplate(emptyState('UTC'), eventTemplate),
        inputs: { space: 'x' },
      };
      expect(s.schedule).toBe('event');
      expect(createBody(s, eventTemplate).definition.triggers).toEqual([eventTrigger]);
    });

    it('round-trips an edited loop with an event trigger unchanged', () => {
      const def = {
        class: 'agent',
        instructions: 'React to windows.',
        writes: [],
        output: { policy: 'review' },
        triggers: [eventTrigger],
      } as unknown as LoopDefinition;
      const s = stateFromDefinition(def, 'Window watcher', null, 'UTC');
      expect(s.schedule).toBe('event');
      expect(editedDefinition(def, s, undefined).triggers).toEqual([eventTrigger]);
      const tpl = stateFromDefinition(
        { ...def, template: 'weekly_digest@1' },
        'Digest',
        null,
        'UTC',
      );
      expect(templateDefinition(tpl, eventTemplate).triggers).toEqual([eventTrigger]);
    });

    it('replaces the event trigger once a schedule is chosen', () => {
      const s = withTrigger(emptyState('UTC'), eventTrigger);
      expect(triggersOf({ ...s, schedule: 'daily' })).toEqual([
        { kind: 'cron', cron: '0 9 * * *', timezone: 'UTC' },
      ]);
      expect(triggersOf({ ...s, schedule: 'manual' })).toEqual([{ kind: 'manual' }]);
    });
  });
});

describe('writeTools with Tasks off (PL7)', () => {
  it('offers Notes and Tasks while Tasks is enabled', () => {
    expect(writeTools({ notes: true, tasks: true }).map((t) => t.id)).toEqual([
      'notes.create',
      'tasks.create',
    ]);
  });

  it('does not offer the tasks.create write while Tasks is not enabled', () => {
    expect(writeTools({ notes: true, tasks: false }).map((t) => t.id)).toEqual(['notes.create']);
    expect(writeTools({ notes: false, tasks: false })).toEqual([]);
  });
});

describe('the plugin tools picker (PL8-4 D7, D8)', () => {
  const catalog: PluginToolListing = {
    held_classes: ['revenue'],
    groups: [
      {
        plugin: 'acme-sync',
        name: 'Acme Sync',
        tools: [
          {
            name: 'acme-sync.status',
            title: 'Sync status',
            description: 'Reads the last sync.',
            access: 'read',
            scopes: ['plugins:read'],
            data_classes: [],
          },
          {
            name: 'acme-sync.run',
            title: 'Run a sync',
            description: 'Starts a sync.',
            access: 'write',
            scopes: ['plugins:write'],
            data_classes: [],
          },
          {
            name: 'acme-sync.export_contacts',
            title: 'Export contacts',
            description: 'Exports contacts.',
            access: 'read',
            scopes: ['plugins:read'],
            data_classes: ['crm.pii'],
          },
        ],
      },
    ],
  };
  const fresh = { ...emptyState('UTC'), name: 'Sync check' };
  const toolOf = (name: string) => {
    const found = catalog.groups.flatMap((g) => g.tools).find((t) => t.name === name);
    if (!found) throw new Error(`no tool ${name}`);
    return found;
  };

  it('adds a read tool to reads.plugin_tools and a write tool to writes', () => {
    let s = withPluginTool(fresh, toolOf('acme-sync.status'), true);
    s = withPluginTool(s, toolOf('acme-sync.run'), true);
    s = withPluginTool(s, toolOf('acme-sync.run'), true);
    expect(s.pluginReads).toEqual(['acme-sync.status']);
    expect(s.writes).toEqual(['acme-sync.run']);
    const def = createBody(s, undefined).definition;
    expect(def.writes).toEqual(['acme-sync.run']);
    expect(def.reads).toMatchObject({ plugin_tools: ['acme-sync.status'] });
  });

  it('sends no plugin_tools member when none is chosen', () => {
    expect(createBody(fresh, undefined).definition.reads).not.toHaveProperty('plugin_tools');
    const vm = { ...fresh, kind: 'sandbox' as const };
    expect(createBody(vm, undefined).definition.reads).not.toHaveProperty('plugin_tools');
  });

  it('a VM loop keeps, adds and removes plugin references and sends them (D7)', () => {
    const vm = {
      ...fresh,
      kind: 'sandbox' as const,
      pluginReads: ['acme-sync.status'],
      writes: ['acme-sync.run', 'notes.create'],
    };
    const def = createBody(vm, undefined).definition;
    expect(def.reads).toMatchObject({ plugin_tools: ['acme-sync.status'] });
    expect(def.writes).toEqual(['acme-sync.run', 'notes.create']);

    const added = withPluginTool(
      withPluginTool(
        { ...fresh, kind: 'sandbox' as const },
        toolOf('acme-sync.export_contacts'),
        true,
      ),
      toolOf('acme-sync.run'),
      true,
    );
    const addedDef = createBody(added, undefined).definition;
    expect(addedDef.reads).toMatchObject({ plugin_tools: ['acme-sync.export_contacts'] });
    expect(addedDef.writes).toEqual(['acme-sync.run']);

    const removed = withoutPluginRef(withoutPluginRef(vm, 'acme-sync.status'), 'acme-sync.run');
    const removedDef = createBody(removed, undefined).definition;
    expect(removedDef.reads).not.toHaveProperty('plugin_tools');
    expect(removedDef.writes).toEqual(['notes.create']);
  });

  it('removes a tool and a saved reference of either kind', () => {
    let s = {
      ...fresh,
      pluginReads: ['acme-sync.status'],
      writes: ['acme-sync.run', 'notes.create'],
    };
    s = withPluginTool(s, toolOf('acme-sync.status'), false);
    expect(s.pluginReads).toEqual([]);
    s = withoutPluginRef(s, 'acme-sync.run');
    expect(s.writes).toEqual(['notes.create']);
  });

  it('groups the tools under the plugin name and marks the chosen ones', () => {
    const s = withPluginTool(fresh, toolOf('acme-sync.status'), true);
    const picker = pluginPicker(s, catalog);
    expect(picker.groups.map((g) => g.name)).toEqual(['Acme Sync']);
    expect(picker.groups[0]?.tools.map((t) => [t.title, t.checked])).toEqual([
      ['Sync status', true],
      ['Run a sync', false],
      ['Export contacts', false],
    ]);
    expect(picker.unavailable).toEqual([]);
  });

  it('disables a tool whose data classes the run would not hold, with the reason', () => {
    const picker = pluginPicker(fresh, catalog);
    const tools = picker.groups[0]?.tools ?? [];
    const contacts = tools.find((t) => t.name === 'acme-sync.export_contacts');
    expect(contacts?.disabled).toBe(true);
    expect(contacts?.problem).toBe('Needs CRM personal data access, which you do not hold');
    expect(tools.find((t) => t.name === 'acme-sync.status')?.disabled).toBe(false);
  });

  it('holds every class back when the loop has web access', () => {
    const listing: PluginToolListing = {
      held_classes: ['crm.pii'],
      groups: catalog.groups,
    };
    expect(
      toolProblem(toolOf('acme-sync.export_contacts'), listing.held_classes, false),
    ).toBeNull();
    expect(toolProblem(toolOf('acme-sync.export_contacts'), listing.held_classes, true)).toContain(
      'web access',
    );
    expect(toolProblem(toolOf('acme-sync.status'), [], true)).toBeNull();
    const web = { ...fresh, internet: true };
    const contacts = pluginPicker(web, listing).groups[0]?.tools.find(
      (t) => t.name === 'acme-sync.export_contacts',
    );
    expect(contacts?.disabled).toBe(true);
  });

  it('lets a chosen tool with a problem be unticked', () => {
    const s = { ...fresh, pluginReads: ['acme-sync.export_contacts'] };
    const tool = pluginPicker(s, catalog).groups[0]?.tools.find(
      (t) => t.name === 'acme-sync.export_contacts',
    );
    expect(tool).toMatchObject({ checked: true, disabled: false });
    expect(tool?.problem).not.toBeNull();
  });

  it('shows a saved reference the catalog does not have as unavailable, never as an id', () => {
    const s = {
      ...fresh,
      pluginReads: ['acme-sync.status', 'old-plugin.retired_report'],
      writes: ['notes.create', 'old-plugin.push_update'],
    };
    const picker = pluginPicker(s, catalog);
    expect(picker.unavailable).toEqual([
      { name: 'old-plugin.retired_report', label: 'Retired report', access: 'read' },
      { name: 'old-plugin.push_update', label: 'Push update', access: 'write' },
    ]);
    expect(companyWrites(s, catalog)).toEqual(['notes.create']);
    expect(keepsUnavailable(s, catalog)).toBe(true);
    expect(
      keepsUnavailable(
        withoutPluginRef(
          withoutPluginRef(s, 'old-plugin.retired_report'),
          'old-plugin.push_update',
        ),
        catalog,
      ),
    ).toBe(false);
  });

  it('keeps the unavailable references and sends the keep flag, until they are removed', () => {
    const base = {
      class: 'agent',
      instructions: 'Check the sync.',
      reads: {
        integrations: [],
        internet: { search: false, fetch: false },
        plugin_tools: ['old-plugin.retired_report'],
      },
      writes: ['old-plugin.push_update'],
      triggers: [{ kind: 'manual' }],
    } as unknown as LoopDefinition;
    const s = stateFromDefinition(base, 'Sync check', null, 'UTC');
    expect(s.pluginReads).toEqual(['old-plugin.retired_report']);
    expect(keepsUnavailable(s, catalog)).toBe(true);
    const kept = editedDefinition(base, s, undefined);
    expect(kept.writes).toEqual(['old-plugin.push_update']);
    expect(kept.reads).toMatchObject({ plugin_tools: ['old-plugin.retired_report'] });
    expect(createBody(s, undefined, true)).toMatchObject({ keep_unavailable_plugin_tools: true });
    expect(createBody(s, undefined)).not.toHaveProperty('keep_unavailable_plugin_tools');

    const removed = withoutPluginRef(
      withoutPluginRef(s, 'old-plugin.retired_report'),
      'old-plugin.push_update',
    );
    const out = editedDefinition(base, removed, undefined);
    expect(out.reads).not.toHaveProperty('plugin_tools');
    expect(out.writes).toEqual([]);
    expect(keepsUnavailable(removed, catalog)).toBe(false);
  });

  it('reads the loop web access into the candidate definition', () => {
    const base = {
      class: 'agent',
      reads: { integrations: [], internet: { search: true, fetch: false } },
    } as unknown as LoopDefinition;
    expect(stateFromDefinition(base, 'L', null, 'UTC').internet).toBe(true);
    expect(stateFromDefinition({ class: 'agent' }, 'L', null, 'UTC').internet).toBe(false);
  });

  it('hides the field for a template and an empty catalog without references', () => {
    expect(pluginFieldVisible(fresh, catalog)).toBe(true);
    expect(pluginFieldVisible(fresh, { held_classes: [], groups: [] })).toBe(false);
    expect(
      pluginFieldVisible(fresh, {
        held_classes: [],
        groups: [{ plugin: 'p', name: 'P', tools: [] }],
      }),
    ).toBe(false);
    expect(pluginFieldVisible(fresh, undefined)).toBe(false);
    expect(pluginFieldVisible({ ...fresh, kind: 'sandbox' }, catalog)).toBe(true);
    expect(pluginFieldVisible({ ...fresh, kind: 'sandbox' }, undefined)).toBe(false);
    expect(
      pluginFieldVisible({ ...fresh, kind: 'sandbox', template: 'weekly_digest' }, catalog),
    ).toBe(false);
    expect(pluginFieldVisible({ ...fresh, template: 'weekly_digest' }, catalog)).toBe(false);
    const saved = { ...fresh, pluginReads: ['old-plugin.retired_report'] };
    expect(pluginFieldVisible(saved, { held_classes: [], groups: [] })).toBe(true);
    expect(pluginFieldVisible(saved, undefined)).toBe(true);
  });

  it('tells a plugin write from a company write', () => {
    expect(isPluginWrite('notes.create', catalog)).toBe(false);
    expect(isPluginWrite('crm.update_company', undefined)).toBe(false);
    expect(isPluginWrite('acme-sync.run', catalog)).toBe(true);
    expect(isPluginWrite('old-plugin.push_update', catalog)).toBe(true);
  });

  it('keeps a VM loop outreach.draft write on an unchanged edit', () => {
    const base = {
      class: 'sandbox',
      agent: 'claude-code',
      instructions: 'Draft the follow-ups.',
      reads: { integrations: [], internet: { search: false, fetch: false } },
      writes: ['outreach.draft', 'notes.create'],
      triggers: [{ kind: 'manual' }],
    } as unknown as LoopDefinition;
    const s = stateFromDefinition(base, 'Follow-ups', null, 'UTC');
    expect(isPluginWrite('outreach.draft', undefined)).toBe(false);
    expect(editedDefinition(base, s, undefined).writes).toEqual(['outreach.draft', 'notes.create']);
  });

  it('shows a saved read that became a write as changed, not available', () => {
    const s = { ...fresh, pluginReads: ['acme-sync.run'], writes: ['acme-sync.status'] };
    const picker = pluginPicker(s, catalog);
    expect(picker.unavailable).toEqual([
      { name: 'acme-sync.run', label: 'Run', access: 'read', changed: true },
      { name: 'acme-sync.status', label: 'Status', access: 'write', changed: true },
    ]);
    const tools = picker.groups[0]?.tools ?? [];
    expect(tools.find((t) => t.name === 'acme-sync.run')?.checked).toBe(false);
    expect(tools.find((t) => t.name === 'acme-sync.status')?.checked).toBe(false);
    // Removing the stale reference lets the person tick the tool with its new access.
    const fixed = withPluginTool(
      withoutPluginRef(s, 'acme-sync.run'),
      toolOf('acme-sync.run'),
      true,
    );
    expect(fixed.pluginReads).toEqual([]);
    expect(fixed.writes).toEqual(['acme-sync.status', 'acme-sync.run']);
  });

  it('sends no keep flag for a changed reference: only a missing one is kept', () => {
    const s = { ...fresh, pluginReads: ['acme-sync.run'] };
    expect(keepsUnavailable(s, catalog)).toBe(false);
    expect(keepsUnavailable({ ...s, pluginReads: ['old-plugin.gone'] }, catalog)).toBe(true);
  });

  it('keepsUnavailable works for a VM loop as for an agent loop (D7)', () => {
    for (const kind of ['agent', 'sandbox'] as const) {
      const s = { ...fresh, kind, pluginReads: ['old-plugin.gone'] };
      expect(keepsUnavailable(s, catalog)).toBe(true);
      expect(keepsUnavailable(withoutPluginRef(s, 'old-plugin.gone'), catalog)).toBe(false);
      expect(keepsUnavailable({ ...s, pluginReads: ['acme-sync.status'] }, catalog)).toBe(false);
    }
  });

  it('shows a plugin_tool_module_off pointer in the plugin tools field', () => {
    expect(fieldOf('/definition/reads/plugin_tools/0')).toBe('pluginTools');
    expect(fieldOf('/definition/writes/2', (i) => i === 2)).toBe('pluginTools');
  });

  it('maps the server pointers to the plugin field', () => {
    expect(fieldOf('/definition/reads/plugin_tools/1')).toBe('pluginTools');
    expect(fieldOf('/definition/reads/plugin_tools')).toBe('pluginTools');
    expect(fieldOf('/definition/writes/0')).toBe('writes');
    expect(fieldOf('/definition/writes/1', (i) => i === 1)).toBe('pluginTools');
    expect(fieldOf('/definition/writes/0', (i) => i === 1)).toBe('writes');
  });
});

describe('withPrompt (threads-composer TC3, Make it a loop…)', () => {
  const base = emptyState('UTC');

  it('prefills the instructions and names the loop from the first line', () => {
    const s = withPrompt(base, 'Watch the deploys\nand tell me');
    expect(s.name).toBe('Watch the deploys');
    expect(s.instructions).toBe('Watch the deploys\nand tell me');
  });

  it('names the loop from the first non-empty line, cut to the limit', () => {
    const s = withPrompt(base, `\n  \n   ${'x'.repeat(300)}  \nsecond`);
    expect(s.name).toBe('x'.repeat(200));
  });

  it('a missing or blank prompt changes nothing', () => {
    expect(withPrompt(base, undefined)).toBe(base);
    expect(withPrompt(base, '  \n ')).toBe(base);
  });

  it("wins over a template's name and instructions and keeps its other fields", () => {
    const s = withPrompt(withTemplate(base, digest), 'Summarise deploys\nonly prod');
    expect(s.name).toBe('Summarise deploys');
    expect(s.instructions).toBe('Summarise deploys\nonly prod');
    expect(s.template).toBe('weekly_digest');
    expect(s.inputs).toEqual(withTemplate(base, digest).inputs);
  });
});
