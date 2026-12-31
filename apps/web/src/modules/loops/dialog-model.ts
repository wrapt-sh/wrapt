import { dataClassName } from './format';
import type {
  CreateLoopBody,
  LoopDefinition,
  OutputPolicy,
  PluginToolAccess,
  PluginToolInfo,
  PluginToolListing,
  TaskMode,
  TemplateInfo,
  TriggerDef,
} from './types';

/*
 * The loop dialog's state and its mapping to a definition (AG7b D11). Pure: the component keeps a
 * `DialogState`; this file turns it into the `CreateLoop` body or the definition `:saveDraft`
 * sends. Fictional data only.
 */

/** The schedule presets of the mockup, with their cron patterns. */
export const PRESETS = [
  { id: 'hourly', label: 'Every hour', cron: '0 * * * *' },
  { id: 'daily', label: 'Every day at 09:00', cron: '0 9 * * *' },
  { id: 'weekdays', label: 'Weekdays at 08:00', cron: '0 8 * * 1-5' },
  { id: 'mondays', label: 'Mondays at 08:00', cron: '0 8 * * 1' },
  { id: 'nightly', label: 'Every night at 02:00', cron: '0 2 * * *' },
] as const;

export type ScheduleChoice = (typeof PRESETS)[number]['id'] | 'custom' | 'manual' | 'event';

const isEventTrigger = (t: TriggerDef | null | undefined): boolean => t?.kind === 'event';

/** The event types the loop's event trigger listens to; empty when it has none. */
export function eventTypesOf(state: DialogState): string[] {
  const base = state.baseTrigger;
  return base && isEventTrigger(base) ? [...(base.event_types ?? [])] : [];
}

/** What a custom loop may write in v0 (the output policy then governs each write). */
export const WRITE_TOOLS: readonly { id: string; label: string; plugin: 'notes' | 'tasks' }[] = [
  { id: 'notes.create', label: 'Notes', plugin: 'notes' },
  { id: 'tasks.create', label: 'Tasks', plugin: 'tasks' },
];

/**
 * The write options the dialog offers: those of a plugin that is off are left out (PL7). A loop that
 * already has one keeps it in the dialog's list (the extras of `state.writes`).
 */
export function writeTools(on: {
  notes: boolean;
  tasks: boolean;
}): readonly { id: string; label: string }[] {
  return WRITE_TOOLS.filter((tool) => on[tool.plugin]);
}

export const POLICIES: readonly { id: OutputPolicy; label: string }[] = [
  { id: 'direct', label: 'Apply automatically' },
  { id: 'review', label: 'Every result needs approval' },
  { id: 'direct_above', label: 'Apply above a confidence threshold, review the rest' },
];

export type LoopKind = 'agent' | 'sandbox';

export interface DialogState {
  /** The template id, or null for a custom loop. */
  template: string | null;
  name: string;
  instructions: string;
  schedule: ScheduleChoice;
  cron: string;
  timezone: string;
  /** Template inputs as typed. */
  inputs: Record<string, string>;
  /** Company and plugin write tools alike: `writes` of the definition. */
  writes: string[];
  /** The plugin read tools (`reads.plugin_tools`). */
  pluginReads: string[];
  /** The loop declares web access: a run then holds no data classes (PL8-4 D6). */
  internet: boolean;
  kind: LoopKind;
  agent: 'claude' | 'codex';
  /** The project a VM loop works in (`machine.project`); empty is "No project". */
  project: string;
  /** The branch of that project (`machine.branch`), as typed; empty is the project's own. */
  branch: string;
  /** The stored version names repos directly (`machine.repos`): it opens with no project (D9). */
  legacyRepos: boolean;
  policy: OutputPolicy;
  /** The threshold in percent, as typed. */
  threshold: string;
  taskMode: TaskMode;
  taskRef: string;
  /** Several triggers cannot be shown: they are kept as they are. */
  keptTriggers: TriggerDef[] | null;
  /** The trigger the schedule started from: `catch_up` and `precondition` survive an unchanged cron. */
  baseTrigger: TriggerDef | null;
}

export const emptyState = (timezone: string): DialogState => ({
  template: null,
  name: '',
  instructions: '',
  schedule: 'hourly',
  cron: '',
  timezone,
  inputs: {},
  writes: [],
  pluginReads: [],
  internet: false,
  kind: 'agent',
  agent: 'claude',
  project: '',
  branch: '',
  legacyRepos: false,
  policy: 'direct',
  threshold: '80',
  taskMode: 'suggest',
  taskRef: '',
  keptTriggers: null,
  baseTrigger: null,
});

/** A typed or stored scalar as the text of its field; anything else is empty. */
const scalarText = (v: unknown): string =>
  typeof v === 'string' ? v : typeof v === 'number' || typeof v === 'boolean' ? String(v) : '';

const normalCron = (cron: string): string => cron.trim().replace(/\s+/g, ' ');

/** Applies a trigger to the schedule fields: a preset when its cron is one, else Custom. */
export function withTrigger(
  state: DialogState,
  trigger: TriggerDef | null | undefined,
): DialogState {
  if (trigger && isEventTrigger(trigger)) {
    return { ...state, schedule: 'event', baseTrigger: trigger };
  }
  if (!trigger || trigger.kind !== 'cron' || !trigger.cron) {
    return { ...state, schedule: 'manual', baseTrigger: null };
  }
  const cron = normalCron(trigger.cron);
  const preset = PRESETS.find((p) => p.cron === cron);
  return {
    ...state,
    schedule: preset ? preset.id : 'custom',
    cron,
    timezone: trigger.timezone ?? 'UTC',
    baseTrigger: trigger,
  };
}

/** Choosing a template fills the name, instructions, schedule and inputs from it. */
export function withTemplate(state: DialogState, template: TemplateInfo): DialogState {
  const inputs: Record<string, string> = {};
  for (const input of template.inputs) {
    if (input.default !== undefined && input.default !== null) {
      inputs[input.name] = scalarText(input.default);
    }
  }
  return withTrigger(
    {
      ...state,
      template: template.id,
      name: template.name,
      // The template's own standing text: the server keeps a typed value as it is, so seeding
      // the short description here would replace the real instructions for good.
      instructions: template.instructions,
      inputs,
      keptTriggers: null,
    },
    template.trigger,
  );
}

/** The longest loop name the dialog accepts. */
export const NAME_MAX = 200;

/**
 * Opens a state with a prompt (threads-composer TC3's *Make it a loop…*): its first non-empty
 * line, trimmed and cut to [`NAME_MAX`], names the loop, and all of it instructs. A missing or
 * blank prompt changes nothing.
 */
export const withPrompt = (state: DialogState, prompt: string | undefined): DialogState => {
  if (prompt === undefined || prompt.trim() === '') return state;
  const first = prompt.split('\n').find((line) => line.trim() !== '') ?? '';
  return { ...state, instructions: prompt, name: first.trim().slice(0, NAME_MAX).trim() };
};

/** Back to a custom loop: the template's fixed parts stop applying. */
export const withCustom = (state: DialogState): DialogState => ({
  ...state,
  template: null,
  inputs: {},
  keptTriggers: null,
});

/** The cron the schedule resolves to, or null for *Only when started* or an empty custom cron. */
export function cronOf(state: DialogState): string | null {
  if (state.schedule === 'manual') return null;
  if (state.schedule === 'custom') {
    return state.cron.trim() === '' ? null : normalCron(state.cron);
  }
  return PRESETS.find((p) => p.id === state.schedule)?.cron ?? null;
}

/** The `triggers` member: an explicit manual trigger for *Only when started*. */
export function triggersOf(state: DialogState): TriggerDef[] {
  if (state.keptTriggers) return state.keptTriggers;
  // An event trigger has no cron: it goes back exactly as stored until a schedule replaces it.
  if (state.schedule === 'event' && state.baseTrigger && isEventTrigger(state.baseTrigger)) {
    return [state.baseTrigger];
  }
  const cron = cronOf(state);
  if (cron === null) return [{ kind: 'manual' }];
  const base = state.baseTrigger;
  const keep =
    base?.kind === 'cron' &&
    base.cron !== undefined &&
    base.cron !== null &&
    normalCron(base.cron) === cron;
  const trigger: TriggerDef = { kind: 'cron', cron, timezone: state.timezone };
  if (keep && base.catch_up) trigger.catch_up = base.catch_up;
  if (keep && base.precondition) trigger.precondition = base.precondition;
  return [trigger];
}

/** The template inputs to send: non-empty values, integers as numbers. */
export function inputsOf(state: DialogState, template: TemplateInfo): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const input of template.inputs) {
    const raw = (state.inputs[input.name] ?? '').trim();
    if (raw === '') continue;
    out[input.name] = input.type === 'integer' ? Number(raw) : raw;
  }
  return out;
}

/** What the dialog controls of a template loop; the template fixes the rest. */
export function templateDefinition(state: DialogState, template: TemplateInfo): LoopDefinition {
  const instructions = state.instructions.trim();
  return {
    template: template.id,
    inputs: inputsOf(state, template),
    ...(instructions === '' ? {} : { instructions }),
    triggers: triggersOf(state),
  };
}

/** The plugin read tools to send: an agent or a VM loop has them (D7). */
const pluginReadsOf = (state: DialogState): string[] => [...state.pluginReads];

/** The writes to send: company and plugin tools alike, for either kind (D7). */
const writesOf = (state: DialogState): string[] => [...state.writes];

const withPluginReads = (state: DialogState): { plugin_tools?: string[] } => {
  const reads = pluginReadsOf(state);
  return reads.length === 0 ? {} : { plugin_tools: reads };
};

/** The definition of a custom loop. */
export function customDefinition(state: DialogState): LoopDefinition {
  const output =
    state.policy === 'direct_above'
      ? { policy: state.policy, min_confidence: Number(state.threshold) / 100 }
      : { policy: state.policy };
  return {
    class: state.kind,
    ...(state.kind === 'sandbox' ? { agent: state.agent } : {}),
    instructions: state.instructions.trim(),
    // A loop reads everything its owner can (D9): the dialog asks for no modules, classes or web.
    reads: {
      integrations: [],
      internet: { search: false, fetch: false },
      ...withPluginReads(state),
    },
    writes: writesOf(state),
    output,
    task_mode: state.taskMode,
    triggers: triggersOf(state),
    ...(state.kind === 'sandbox' && state.project !== '' ? { machine: machineOf(state) } : {}),
  };
}

/** `machine.project` and the optional `branch`; never `repos` (the server refuses them, D9). */
function machineOf(state: DialogState): Record<string, unknown> {
  const branch = state.branch.trim();
  return { project: state.project, ...(branch === '' ? {} : { branch }) };
}

const asRecord = (v: unknown): Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : {};

/** The merged `machine`: the loop's own members stay; a chosen project replaces its repos. */
function mergedMachine(
  base: LoopDefinition,
  state: DialogState,
): Record<string, unknown> | undefined {
  const own = asRecord(base.machine);
  if (state.kind !== 'sandbox') return base.machine === undefined ? undefined : own;
  const without = (keys: string[]): Record<string, unknown> =>
    Object.fromEntries(Object.entries(own).filter(([k]) => !keys.includes(k)));
  if (state.project === '') {
    // Without a project the stored repos stay as they are: the server then names the field.
    const rest = without(['project', 'branch']);
    return Object.keys(rest).length === 0 && base.machine === undefined ? undefined : rest;
  }
  return { ...without(['repos', 'project', 'branch']), ...machineOf(state) };
}

/**
 * The `CreateLoop` body. `keepUnavailable` sends `keep_unavailable_plugin_tools`: the saved plugin
 * tool references the catalog does not have stay (PL8-4 D8).
 */
export function createBody(
  state: DialogState,
  template: TemplateInfo | undefined,
  keepUnavailable = false,
): CreateLoopBody {
  const ref = state.taskRef.trim();
  return {
    name: state.name.trim(),
    ...(ref === '' ? {} : { task_ref: ref }),
    definition: template ? templateDefinition(state, template) : customDefinition(state),
    ...(keepUnavailable ? { keep_unavailable_plugin_tools: true } : {}),
  };
}

/**
 * The definition `:saveDraft` sends for *Edit*: the loop's own definition with what the dialog
 * controls laid over it (a template's fixed parts are not touched).
 */
export function editedDefinition(
  base: LoopDefinition,
  state: DialogState,
  template: TemplateInfo | undefined,
): LoopDefinition {
  if (template) {
    const mine = templateDefinition(state, template);
    return { ...base, ...mine, inputs: { ...(base.inputs ?? {}), ...(mine.inputs ?? {}) } };
  }
  if (state.template !== null) {
    // A template this workspace no longer lists: only the text and the schedule are the dialog's.
    return { ...base, instructions: state.instructions.trim(), triggers: triggersOf(state) };
  }
  const mine = customDefinition(state);
  // Nested settings the dialog does not control (guards, integration scopes, data classes, any
  // other member) stay as the loop has them.
  const baseOutput = { ...base.output };
  delete baseOutput.min_confidence;
  const merged: LoopDefinition = {
    ...base,
    ...mine,
    // Only `integrations` and `internet` exist now: a stored `modules` or `data_classes` is never
    // sent back (the request refuses them, D9).
    reads: {
      integrations: base.reads?.integrations ?? [],
      internet: {
        search: base.reads?.internet?.search ?? false,
        fetch: base.reads?.internet?.fetch ?? false,
      },
      ...withPluginReads(state),
    },
    output: { ...baseOutput, ...mine.output } as NonNullable<LoopDefinition['output']>,
  };
  if (state.kind !== 'sandbox') {
    if (base.class === 'sandbox') merged.agent = null;
    else if (base.agent !== undefined) merged.agent = base.agent;
  }
  const machine = mergedMachine(base, state);
  if (machine === undefined) delete merged.machine;
  else merged.machine = machine;
  return merged;
}

const canonical = (v: unknown): string =>
  JSON.stringify(v ?? null, (_k, x: unknown) =>
    x && typeof x === 'object' && !Array.isArray(x)
      ? Object.fromEntries(Object.entries(x).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))
      : x,
  );

/**
 * What a person's Edit changes, laid over the definition the server holds now (ADR-0021): each
 * member of `mine` that differs from `origin` (the definition the edit started from) replaces the
 * member of `latest`; every other member stays as `latest` has it. `changed` is false when `mine`
 * does not differ from `latest`, so nothing needs saving.
 */
export function mergeEdits(
  origin: LoopDefinition,
  mine: LoopDefinition,
  latest: LoopDefinition,
): { definition: LoopDefinition; changed: boolean } {
  const definition = new Map<string, unknown>(Object.entries(latest));
  const o = origin as Record<string, unknown>;
  const m = mine as Record<string, unknown>;
  for (const k of new Set([...Object.keys(o), ...Object.keys(m)])) {
    if (canonical(m[k]) !== canonical(o[k])) {
      if (m[k] === undefined) definition.delete(k);
      else definition.set(k, m[k]);
    }
  }
  const merged = Object.fromEntries(definition) as LoopDefinition;
  return { definition: merged, changed: canonical(merged) !== canonical(latest) };
}

/** The dialog's state for a loop's definition: *Edit* and *Duplicate*. */
export function stateFromDefinition(
  def: LoopDefinition,
  name: string,
  taskRef: string | null | undefined,
  timezone: string,
): DialogState {
  const triggers = def.triggers ?? [];
  const confidence = def.output?.min_confidence;
  const machine = asRecord(def.machine);
  const state: DialogState = {
    ...emptyState(timezone),
    name,
    taskRef: taskRef ?? '',
    instructions: def.instructions ?? '',
    template: def.template ? (def.template.split('@')[0] ?? null) : null,
    inputs: Object.fromEntries(
      Object.entries(def.inputs ?? {}).map(([k, v]) => [k, scalarText(v)]),
    ),
    project: typeof machine['project'] === 'string' ? machine['project'] : '',
    branch: typeof machine['branch'] === 'string' ? machine['branch'] : '',
    legacyRepos: Array.isArray(machine['repos']),
    writes: [...(def.writes ?? [])],
    pluginReads: [...(def.reads?.plugin_tools ?? [])],
    internet: (def.reads?.internet?.search ?? false) || (def.reads?.internet?.fetch ?? false),
    kind: def.class === 'sandbox' ? 'sandbox' : 'agent',
    agent: def.agent === 'codex' ? 'codex' : 'claude',
    policy: def.output?.policy ?? 'direct',
    threshold:
      confidence === null || confidence === undefined ? '80' : String(Math.round(confidence * 100)),
    taskMode: def.task_mode ?? 'suggest',
  };
  if (triggers.length > 1) return { ...state, keptTriggers: triggers, schedule: 'custom' };
  return withTrigger(state, triggers[0]);
}

/** Maps a 422 pointer (`/name`, `/definition/inputs/space`, ...) to a dialog field. */
export function fieldOf(
  pointer: string,
  /** Whether the `writes` entry at an index is a plugin tool (those show under Plugin tools). */
  pluginWriteAt?: (index: number) => boolean,
): string {
  if (pointer === '/name') return 'name';
  if (pointer === '/task_ref') return 'taskRef';
  if (pointer.startsWith('/definition/inputs/')) {
    return `input:${pointer.slice('/definition/inputs/'.length)}`;
  }
  if (pointer.startsWith('/definition/triggers')) return 'schedule';
  if (pointer === '/definition/instructions') return 'instructions';
  if (pointer.startsWith('/definition/machine')) return 'project';
  if (pointer.startsWith('/definition/reads/plugin_tools')) return 'pluginTools';
  if (pointer.startsWith('/definition/writes')) {
    const index = /^\/definition\/writes\/(\d+)$/.exec(pointer)?.[1];
    return index !== undefined && pluginWriteAt?.(Number(index)) === true
      ? 'pluginTools'
      : 'writes';
  }
  if (pointer.startsWith('/definition/output')) return 'output';
  if (pointer === '/definition/task_mode') return 'taskMode';
  if (pointer === '/definition/class' || pointer === '/definition/agent') return 'kind';
  return 'form';
}

/*
 * The plugin tools picker (PL8-4 D7). A plugin tool is named `<plugin id>.<tool>`; a read one is in
 * `reads.plugin_tools`, a write one in `writes` beside the company tools. Names only, never ids.
 */

/**
 * The built-in modules, as the backend's `MODULES` names them (`crates/platform/core/src/
 * principal.rs`): a `writes` entry whose module is not one of them is a plugin's (Loops'
 * `tool_is_valid`).
 */
const COMPANY_MODULES: ReadonlySet<string> = new Set([
  'tasks',
  'notes',
  'boards',
  'meetings',
  'threads',
  'loops',
  'web',
  'product',
  'ab',
  'revenue',
  'crm',
  'campaigns',
  'outreach',
  'inbox',
  'review',
  'comments',
  'activity',
  'search',
  'links',
  'internet',
  'metering',
  'harness',
  'sandbox',
]);

const catalogTools = (catalog: PluginToolListing | undefined): PluginToolInfo[] =>
  catalog === undefined ? [] : catalog.groups.flatMap((g) => g.tools);

/** Whether a `writes` entry is a plugin tool: the catalog lists it, or no company module owns it. */
export function isPluginWrite(id: string, catalog: PluginToolListing | undefined): boolean {
  if (catalogTools(catalog).some((t) => t.name === id)) return true;
  return !COMPANY_MODULES.has(id.split('.')[0] ?? '');
}

/** The `writes` entries that are not plugin tools: the company list's own. */
export const companyWrites = (
  state: DialogState,
  catalog: PluginToolListing | undefined,
): string[] => state.writes.filter((w) => !isPluginWrite(w, catalog));

/** Why a run of the candidate loop would not hold the classes a tool needs, or null. */
export function toolProblem(
  tool: Pick<PluginToolInfo, 'data_classes'>,
  heldClasses: readonly string[],
  internet: boolean,
): string | null {
  // A loop with web access holds no data class at all (PL8-4 D6).
  const lacking = internet
    ? tool.data_classes
    : tool.data_classes.filter((c) => !heldClasses.includes(c));
  if (lacking.length === 0) return null;
  const names = lacking.map(dataClassName).join(', ');
  return internet
    ? `Needs ${names} access, which a loop with web access does not hold`
    : `Needs ${names} access, which you do not hold`;
}

export interface PluginToolChoice {
  name: string;
  title: string;
  description: string;
  access: PluginToolAccess;
  checked: boolean;
  /** Why the tool cannot be added, or null. */
  problem: string | null;
  /** A tool with a problem cannot be added; one already chosen can always be unticked. */
  disabled: boolean;
}

export interface PluginGroupChoice {
  /** The plugin id (the React key only). */
  plugin: string;
  /** The plugin's display name. */
  name: string;
  tools: PluginToolChoice[];
}

/** A saved reference the catalog does not offer: kept until the person removes it. */
export interface UnavailableToolRef {
  name: string;
  /** The tool part in words ("Retired report"); never the plugin id. */
  label: string;
  access: PluginToolAccess;
  /** Set when the catalog offers the tool now with the other access: remove it, tick it again. */
  changed?: true;
}

export interface PluginPicker {
  groups: PluginGroupChoice[];
  unavailable: UnavailableToolRef[];
}

const isChosen = (state: DialogState, tool: Pick<PluginToolInfo, 'name' | 'access'>): boolean =>
  tool.access === 'read' ? state.pluginReads.includes(tool.name) : state.writes.includes(tool.name);

/** The tool part of a doc name in words: `acme-sync.retired_report` is "Retired report". */
export function toolPartLabel(name: string): string {
  const part = name.slice(name.indexOf('.') + 1).replaceAll('_', ' ');
  return part === '' ? part : (part[0] ?? '').toUpperCase() + part.slice(1);
}

/** The picker's rows and the saved references the catalog does not have. */
export function pluginPicker(
  state: DialogState,
  catalog: PluginToolListing | undefined,
): PluginPicker {
  if (catalog === undefined) return { groups: [], unavailable: [] };
  const offered = new Map(catalogTools(catalog).map((t) => [t.name, t.access] as const));
  const saved: UnavailableToolRef[] = [
    ...state.pluginReads.map((name) => ({ name, access: 'read' as const })),
    ...state.writes
      .filter((w) => isPluginWrite(w, catalog))
      .map((name) => ({ name, access: 'write' as const })),
  ]
    .filter((ref) => offered.get(ref.name) !== ref.access)
    .map((ref) => ({
      ...ref,
      label: toolPartLabel(ref.name),
      ...(offered.has(ref.name) ? { changed: true as const } : {}),
    }));
  return {
    groups: catalog.groups
      .filter((g) => g.tools.length > 0)
      .map((g) => ({
        plugin: g.plugin,
        name: g.name,
        tools: g.tools.map((t) => {
          const checked = isChosen(state, t);
          const problem = toolProblem(t, catalog.held_classes, state.internet);
          return {
            name: t.name,
            title: t.title,
            description: t.description,
            access: t.access,
            checked,
            problem,
            disabled: problem !== null && !checked,
          };
        }),
      })),
    unavailable: saved,
  };
}

/**
 * Whether the dialog shows Plugin tools: an agent or VM loop that is not a template, when the catalog
 * has tools or the loop has saved references (loading shows them as they are).
 */
export function pluginFieldVisible(
  state: DialogState,
  catalog: PluginToolListing | undefined,
): boolean {
  if (state.template !== null) return false;
  const saved = state.pluginReads.length > 0 || state.writes.some((w) => isPluginWrite(w, catalog));
  return saved || catalogTools(catalog).length > 0;
}

/** Ticks or unticks a tool: a read one in `pluginReads`, a write one in `writes`. */
export function withPluginTool(
  state: DialogState,
  tool: Pick<PluginToolInfo, 'name' | 'access'>,
  on: boolean,
): DialogState {
  const list = tool.access === 'read' ? state.pluginReads : state.writes;
  const next = on
    ? list.includes(tool.name)
      ? list
      : [...list, tool.name]
    : list.filter((x) => x !== tool.name);
  return tool.access === 'read' ? { ...state, pluginReads: next } : { ...state, writes: next };
}

/** Removes a saved reference (the Remove button of an unavailable one). */
export const withoutPluginRef = (state: DialogState, name: string): DialogState => ({
  ...state,
  pluginReads: state.pluginReads.filter((x) => x !== name),
  writes: state.writes.filter((x) => x !== name),
});

/** Whether the dialog must send `keep_unavailable_plugin_tools`: an unavailable reference stays. */
export const keepsUnavailable = (
  state: DialogState,
  catalog: PluginToolListing | undefined,
): boolean => pluginPicker(state, catalog).unavailable.some((u) => u.changed === undefined);
