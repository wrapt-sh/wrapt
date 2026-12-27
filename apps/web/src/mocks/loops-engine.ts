/*
 * Small pure helpers of the Loops mock (AG7b D15): cron patterns and their next fires, the access
 * digest, and the definition rules of the server (`definition.rs`) as a list of pointer errors.
 */

// ---------------------------------------------------------------- cron

interface CronSets {
  minute: Set<number>;
  hour: Set<number>;
  dom: Set<number>;
  month: Set<number>;
  dow: Set<number>;
  domAny: boolean;
  dowAny: boolean;
}

function parseField(field: string, min: number, max: number): Set<number> | undefined {
  const out = new Set<number>();
  for (const part of field.split(',')) {
    const m = /^(\*|\d{1,2}(?:-\d{1,2})?)(?:\/(\d{1,2}))?$/.exec(part);
    if (!m) return undefined;
    const step = m[2] === undefined ? 1 : Number(m[2]);
    if (step < 1) return undefined;
    let from = min;
    let to = max;
    if (m[1] !== '*') {
      const [a = '', b] = (m[1] ?? '').split('-');
      from = Number(a);
      to = b === undefined ? (m[2] === undefined ? from : max) : Number(b);
    }
    if (from < min || to > max || from > to) return undefined;
    for (let v = from; v <= to; v += step) out.add(v);
  }
  return out.size > 0 ? out : undefined;
}

/** A 5-field cron pattern parsed, or `undefined` when it is not valid. */
export function parseCron(cron: string): CronSets | undefined {
  const f = cron.trim().split(/\s+/);
  if (f.length !== 5) return undefined;
  const [mi = '', h = '', d = '', mo = '', w = ''] = f;
  const minute = parseField(mi, 0, 59);
  const hour = parseField(h, 0, 23);
  const dom = parseField(d, 1, 31);
  const month = parseField(mo, 1, 12);
  const dowRaw = parseField(w, 0, 7);
  if (!minute || !hour || !dom || !month || !dowRaw) return undefined;
  const dow = new Set([...dowRaw].map((v) => v % 7));
  return { minute, hour, dom, month, dow, domAny: d === '*', dowAny: w === '*' };
}

/** Whether `zone` is an IANA zone this runtime knows. */
export function validZone(zone: string): boolean {
  try {
    new Intl.DateTimeFormat('en-US', { timeZone: zone });
    return true;
  } catch {
    return false;
  }
}

/** The offset of `zone` from UTC at `at`, in minutes (daylight saving is read once, not tracked). */
function offsetMinutes(zone: string, at: number): number {
  if (zone === 'UTC') return 0;
  try {
    const part = new Intl.DateTimeFormat('en-US', { timeZone: zone, timeZoneName: 'longOffset' })
      .formatToParts(new Date(at))
      .find((p) => p.type === 'timeZoneName')?.value;
    const m = /GMT([+-])(\d{2}):(\d{2})/.exec(part ?? '');
    if (!m) return 0;
    return (m[1] === '-' ? -1 : 1) * (Number(m[2]) * 60 + Number(m[3]));
  } catch {
    return 0;
  }
}

/** The next `count` fire instants of `cron` in `zone` strictly after `after` (ms), as ISO strings. */
export function nextFires(cron: string, zone: string, after: number, count: number): string[] {
  const sets = parseCron(cron);
  if (!sets) return [];
  const offset = offsetMinutes(zone, after) * 60_000;
  // Work in "local" wall-clock time held in a UTC Date, then shift back.
  let t = Math.floor((after + offset) / 60_000) * 60_000 + 60_000;
  const end = t + 400 * 86_400_000;
  const out: string[] = [];
  while (t < end && out.length < count) {
    const d = new Date(t);
    const dayOk = (): boolean => {
      if (!sets.month.has(d.getUTCMonth() + 1)) return false;
      const domOk = sets.dom.has(d.getUTCDate());
      const dowOk = sets.dow.has(d.getUTCDay());
      if (sets.domAny && sets.dowAny) return true;
      if (sets.domAny) return dowOk;
      if (sets.dowAny) return domOk;
      return domOk || dowOk;
    };
    if (!dayOk()) {
      t = Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate() + 1);
      continue;
    }
    if (!sets.hour.has(d.getUTCHours())) {
      t = Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCHours() + 1);
      continue;
    }
    if (sets.minute.has(d.getUTCMinutes())) out.push(new Date(t - offset).toISOString());
    t += 60_000;
  }
  return out;
}

// ---------------------------------------------------------------- digest

/** A 64-digit hex digest of a canonical JSON text (the mock has no SHA-256 at hand synchronously). */
export function digestOf(value: unknown): string {
  const text = canonical(value);
  let out = '';
  for (let seed = 0; seed < 8; seed++) {
    let h = 0x811c9dc5 ^ (seed * 0x9e3779b1);
    for (let i = 0; i < text.length; i++) {
      h ^= text.charCodeAt(i);
      h = Math.imul(h, 0x01000193);
    }
    out += (h >>> 0).toString(16).padStart(8, '0');
  }
  return out;
}

function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`;
  if (typeof value === 'object' && value !== null) {
    const o = value as Record<string, unknown>;
    return `{${Object.keys(o)
      .sort()
      .map((k) => `${JSON.stringify(k)}:${canonical(o[k])}`)
      .join(',')}}`;
  }
  return value === undefined ? 'null' : JSON.stringify(value);
}

// ---------------------------------------------------------------- definitions

export const PLATFORM_MODULES = [
  'tasks',
  'notes',
  'meetings',
  'threads',
  'loops',
  'web',
  'product',
  'ab',
  'revenue',
  'crm',
  'inbox',
  'review',
  'comments',
  'activity',
  'search',
  'links',
  'internet',
  'metering',
  'harness',
];
const INTEGRATIONS = ['acme', 'github'];

export interface DefinitionProblem {
  pointer: string;
  code: string;
  message: string;
}

export interface TemplateRules {
  id: string;
  rev: number;
  description: string;
  class: 'workflow' | 'agent' | 'sandbox';
  trigger: { cron: string; timezone: string; precondition?: string };
  reads: { integrations: string[]; internet: { search: boolean; fetch: boolean } };
  writes: string[];
  output: { policy: string };
  task_mode: string;
  inputs: {
    name: string;
    type: string;
    required: boolean;
    default: unknown;
    min: number | null;
    max: number | null;
  }[];
}

export interface DefinitionContext {
  templates: readonly TemplateRules[];
  admin: boolean;
  /** The loop already has `task_mode: create`, so a non-admin may keep it. */
  keepsCreate?: boolean;
}

type Json = Record<string, unknown>;
const isObj = (v: unknown): v is Json => typeof v === 'object' && v !== null && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const str = (v: unknown, fallback = ''): string => (typeof v === 'string' ? v : fallback);

const WALL_CLOCK: Record<string, number> = { workflow: 10, agent: 30, sandbox: 60 };

/**
 * Validates a `LoopDefinition` body and fills the defaults, like the server: every problem is
 * returned at once, with a pointer under `/definition`.
 */
export function normaliseDefinition(
  input: unknown,
  ctx: DefinitionContext,
): { definition: Json } | { problems: DefinitionProblem[] } {
  const problems: DefinitionProblem[] = [];
  const bad = (pointer: string, code: string, message: string): undefined => {
    problems.push({ pointer: `/definition${pointer}`, code, message });
    return undefined;
  };
  const d: Json = isObj(input) ? input : {};
  if (input !== undefined && input !== null && !isObj(input))
    bad('', 'invalid', 'Expected an object.');

  let template: TemplateRules | undefined;
  if (d['template'] !== undefined && d['template'] !== null) {
    const raw = isStr(d['template']) ? d['template'] : '';
    const id = raw.split('@')[0] ?? '';
    template = ctx.templates.find((t) => t.id === id);
    if (!template) bad('/template', 'unknown_template', `Unknown template ${raw}.`);
  }
  const instructions = d['instructions'];
  if (instructions !== undefined && !isStr(instructions))
    bad('/instructions', 'invalid', 'Use text.');
  if (isStr(instructions) && instructions.length > 20_000)
    bad('/instructions', 'too_long', 'Use at most 20,000 characters.');

  let cls = d['class'];
  if (cls !== undefined && cls !== null && !['workflow', 'agent', 'sandbox'].includes(str(cls)))
    bad('/class', 'invalid', 'Use workflow, agent or sandbox.');
  if (template) {
    if (cls !== undefined && cls !== null && cls !== template.class)
      bad('/class', 'template_bound', 'The template decides the class.');
    cls = template.class;
  } else {
    cls ??= 'sandbox';
    if (cls === 'workflow') bad('/template', 'required', 'A workflow needs a template.');
  }
  const klass = str(cls);

  let agent = d['agent'];
  if (agent !== undefined && agent !== null) {
    if (!['claude', 'codex'].includes(str(agent))) bad('/agent', 'invalid', 'Use claude or codex.');
    else if (klass === 'workflow') bad('/agent', 'not_allowed', 'A workflow has no agent.');
  } else agent = klass === 'workflow' ? null : 'claude';

  for (const key of ['model', 'effort'] as const) {
    const v = d[key];
    if (v === undefined || v === null) continue;
    if (!isStr(v) || v.length < 1 || v.length > 100)
      bad(`/${key}`, 'invalid', 'Use 1 to 100 characters.');
    else if (key === 'effort' && !['low', 'medium', 'high', 'xhigh'].includes(v))
      bad('/effort', 'invalid', 'Use low, medium, high or xhigh.');
  }

  // Triggers: a template's default returns when none are given; `manual` keeps only manual.
  let triggers: Json[] = [];
  const rawTriggers = d['triggers'];
  if (rawTriggers !== undefined && rawTriggers !== null && !Array.isArray(rawTriggers))
    bad('/triggers', 'invalid', 'Use a list.');
  else {
    const list = (rawTriggers ?? []) as unknown[];
    if (list.length > 5) bad('/triggers', 'too_many', 'Use at most 5 triggers.');
    list.forEach((t, i) => {
      if (!isObj(t)) {
        bad(`/triggers/${String(i)}`, 'invalid', 'Expected an object.');
        return;
      }
      if (t['kind'] === 'manual') {
        if (Object.keys(t).some((k) => k !== 'kind'))
          bad(`/triggers/${String(i)}`, 'not_allowed', 'A manual trigger has no other members.');
        triggers.push({ kind: 'manual' });
        return;
      }
      if (t['kind'] !== 'cron') {
        bad(`/triggers/${String(i)}/kind`, 'invalid', 'Use cron or manual.');
        return;
      }
      if (!isStr(t['cron']) || !parseCron(t['cron'])) {
        bad(`/triggers/${String(i)}/cron`, 'invalid', 'Use a 5-field cron pattern.');
        return;
      }
      const zone = t['timezone'] ?? 'UTC';
      if (!isStr(zone) || !validZone(zone)) {
        bad(`/triggers/${String(i)}/timezone`, 'invalid', 'Use an IANA time zone.');
        return;
      }
      if (t['precondition'] !== undefined && t['precondition'] !== null && !template) {
        bad(
          `/triggers/${String(i)}/precondition`,
          'not_allowed',
          'Only templates have preconditions.',
        );
        return;
      }
      const catchUp = t['catch_up'] ?? 'none';
      if (!['none', 'last_only'].includes(str(catchUp))) {
        bad(`/triggers/${String(i)}/catch_up`, 'invalid', 'Use none or last_only.');
        return;
      }
      triggers.push({
        kind: 'cron',
        cron: t['cron'].trim(),
        timezone: zone,
        catch_up: catchUp,
        ...(t['precondition'] ? { precondition: t['precondition'] } : {}),
      });
    });
  }
  if (template && (rawTriggers === undefined || rawTriggers === null || triggers.length === 0)) {
    triggers = [
      {
        kind: 'cron',
        cron: template.trigger.cron,
        timezone: template.trigger.timezone,
        catch_up: 'none',
        ...(template.trigger.precondition ? { precondition: template.trigger.precondition } : {}),
      },
    ];
  }

  // Reads, writes, output, task mode.
  const rawReads = isObj(d['reads']) ? d['reads'] : {};
  const reads = {
    integrations: [] as string[],
    internet: { search: false, fetch: false },
    plugin_tools: [] as string[],
  };
  if (template) {
    reads.integrations = [...template.reads.integrations];
    reads.internet = { ...template.reads.internet };
  } else {
    // The request refuses what a loop no longer declares (deny_unknown_fields, D9).
    for (const legacy of ['modules', 'data_classes']) {
      if (rawReads[legacy] !== undefined)
        bad(`/reads/${legacy}`, 'unknown_field', 'A loop reads what its owner can read.');
    }
    const integrations = rawReads['integrations'] ?? [];
    if (!Array.isArray(integrations)) bad('/reads/integrations', 'invalid', 'Use a list.');
    else
      integrations.forEach((m, i) => {
        if (!isStr(m) || !INTEGRATIONS.includes(m))
          bad(`/reads/integrations/${String(i)}`, 'unknown_integration', 'Unknown integration.');
        else reads.integrations.push(m);
      });
    const internet = isObj(rawReads['internet']) ? rawReads['internet'] : {};
    reads.internet = { search: internet['search'] === true, fetch: internet['fetch'] === true };
    // Plugin read tools (PL8-4): the mock keeps well-formed doc names; the catalog check is the
    // server's.
    const pluginTools = rawReads['plugin_tools'] ?? [];
    if (!Array.isArray(pluginTools)) bad('/reads/plugin_tools', 'invalid', 'Use a list.');
    else
      pluginTools.forEach((t, i) => {
        if (!isStr(t) || !/^[a-z][a-z0-9-]*\.[a-z][a-z0-9_]*$/.test(t))
          bad(`/reads/plugin_tools/${String(i)}`, 'invalid_tool', 'Use <plugin>.<tool>.');
        else if (!reads.plugin_tools.includes(t)) reads.plugin_tools.push(t);
      });
  }
  // Absent when empty, as the server leaves it out.
  const readsOut: Record<string, unknown> = { ...reads };
  if (reads.plugin_tools.length === 0) delete readsOut['plugin_tools'];

  let writes: string[] = [];
  if (template) writes = [...template.writes];
  else {
    const raw = d['writes'] ?? [];
    if (!Array.isArray(raw)) bad('/writes', 'invalid', 'Use a list.');
    else
      raw.forEach((w, i) => {
        const m = isStr(w) ? /^([a-z]+)\.([a-z0-9_]{1,40})$/.exec(w) : null;
        if (!m || !PLATFORM_MODULES.includes(m[1] ?? ''))
          bad(`/writes/${String(i)}`, 'invalid_tool', 'Use <module>.verb_noun.');
        else writes.push(w as string);
      });
  }

  let output: Json = { policy: 'review' };
  if (template) output = { ...template.output };
  else if (d['output'] !== undefined && d['output'] !== null) {
    const o = d['output'];
    if (!isObj(o) || !['direct', 'direct_above', 'review'].includes(String(o['policy']))) {
      bad('/output/policy', 'invalid', 'Use direct, direct_above or review.');
    } else {
      const min = o['min_confidence'];
      if (o['policy'] === 'direct_above') {
        if (typeof min !== 'number' || !(min > 0 && min <= 1))
          bad('/output/min_confidence', 'out_of_range', 'Use a number above 0 up to 1.');
      } else if (min !== undefined && min !== null) {
        bad('/output/min_confidence', 'not_allowed', 'Only direct_above takes a threshold.');
      }
      output = { policy: o['policy'], ...(typeof min === 'number' ? { min_confidence: min } : {}) };
      if (o['guards'] !== undefined) output['guards'] = o['guards'];
    }
  }

  let taskMode = 'suggest';
  if (template) taskMode = template.task_mode;
  else if (d['task_mode'] !== undefined && d['task_mode'] !== null) {
    if (!['suggest', 'create'].includes(str(d['task_mode'])))
      bad('/task_mode', 'invalid', 'Use suggest or create.');
    else taskMode = str(d['task_mode']);
  }
  if (taskMode === 'create' && !ctx.admin && !ctx.keepsCreate)
    bad('/task_mode', 'admin_only', 'Only an admin can let a loop create tasks.');

  // The machine of a VM loop: a project and a branch; `repos` are refused (D9).
  const rawMachine = d['machine'];
  if (rawMachine !== undefined && rawMachine !== null && !isObj(rawMachine)) {
    bad('/machine', 'invalid', 'Use an object.');
  } else if (isObj(rawMachine)) {
    if (rawMachine['repos'] !== undefined)
      bad('/machine/repos', 'not_allowed', 'Name a project; its repositories come with it.');
    if (rawMachine['project'] !== undefined && !isStr(rawMachine['project']))
      bad('/machine/project', 'invalid', 'Choose a project.');
    if (rawMachine['branch'] !== undefined && !isStr(rawMachine['branch']))
      bad('/machine/branch', 'invalid', 'Use a branch name.');
  }

  if (Array.isArray(d['outbound']) && d['outbound'].length > 0)
    bad('/outbound', 'not_available', 'Outbound channels arrive in a later phase.');

  // Template inputs.
  const inputs: Json = {};
  const rawInputs = d['inputs'];
  if (rawInputs !== undefined && rawInputs !== null && !isObj(rawInputs))
    bad('/inputs', 'invalid', 'Use an object.');
  if (template) {
    const given = isObj(rawInputs) ? rawInputs : {};
    for (const key of Object.keys(given)) {
      if (!template.inputs.some((i) => i.name === key))
        bad(`/inputs/${key}`, 'invalid', 'Unknown input.');
    }
    for (const spec of template.inputs) {
      const v = given[spec.name];
      if (v === undefined || v === null) {
        if (spec.default !== null) inputs[spec.name] = spec.default;
        continue;
      }
      if (spec.type === 'integer') {
        if (!Number.isInteger(v)) bad(`/inputs/${spec.name}`, 'invalid', 'Use a whole number.');
        else if (
          (spec.min !== null && (v as number) < spec.min) ||
          (spec.max !== null && (v as number) > spec.max)
        )
          bad(
            `/inputs/${spec.name}`,
            'out_of_range',
            `Use ${String(spec.min)} to ${String(spec.max)}.`,
          );
        else inputs[spec.name] = v;
      } else if (!isStr(v) || v.trim() === '' || v.length > 200) {
        bad(`/inputs/${spec.name}`, 'invalid', 'Use 1 to 200 characters.');
      } else inputs[spec.name] = v;
    }
  } else if (isObj(rawInputs) && Object.keys(rawInputs).length > 0) {
    for (const key of Object.keys(rawInputs))
      bad(`/inputs/${key}`, 'invalid', 'Only templates take inputs.');
  }

  // Limits and concurrency.
  const rawLimits = isObj(d['limits']) ? d['limits'] : {};
  const limitRanges: Record<string, [number, number, number]> = {
    wall_clock_minutes: [
      1,
      [60, 60, 240][['workflow', 'agent', 'sandbox'].indexOf(klass)] ?? 60,
      WALL_CLOCK[klass] ?? 30,
    ],
    tool_calls: [1, 1000, 200],
    proposals: [1, 1000, 200],
    task_creates: [0, 100, 20],
    iterations: [1, 200, 40],
  };
  const limits: Json = {};
  for (const [name, [lo, hi, dflt]] of Object.entries(limitRanges)) {
    const v = rawLimits[name];
    if (v === undefined || v === null) limits[name] = dflt;
    else if (!Number.isInteger(v) || (v as number) < lo || (v as number) > hi)
      bad(`/limits/${name}`, 'out_of_range', `Use ${String(lo)} to ${String(hi)}.`);
    else limits[name] = v;
  }
  let concurrency: Json = { mode: 'skip_if_running' };
  if (isObj(d['concurrency'])) {
    const c = d['concurrency'];
    if (!['skip_if_running', 'queue', 'parallel'].includes(String(c['mode'])))
      bad('/concurrency/mode', 'invalid', 'Unknown mode.');
    else if (c['mode'] === 'parallel') {
      if (
        !Number.isInteger(c['parallel']) ||
        (c['parallel'] as number) < 2 ||
        (c['parallel'] as number) > 5
      )
        bad('/concurrency/parallel', 'out_of_range', 'Use 2 to 5.');
      else concurrency = { mode: 'parallel', parallel: c['parallel'] };
    } else if (c['parallel'] !== undefined && c['parallel'] !== null) {
      bad('/concurrency/parallel', 'not_allowed', 'Only parallel takes a count.');
    } else concurrency = { mode: c['mode'] };
  }

  const alerts = d['alert_recipients'] ?? [];
  if (!Array.isArray(alerts) || alerts.length > 20)
    bad('/alert_recipients', 'too_many', 'Use at most 20.');

  if (problems.length > 0) return { problems };
  return {
    definition: {
      instructions:
        isStr(instructions) && instructions !== '' ? instructions : (template?.description ?? ''),
      class: klass,
      ...(template ? { template: `${template.id}@${String(template.rev)}` } : {}),
      agent,
      ...(isStr(d['model']) ? { model: d['model'] } : {}),
      ...(isStr(d['effort']) ? { effort: d['effort'] } : {}),
      inputs,
      triggers,
      reads: readsOut,
      writes,
      output,
      task_mode: taskMode,
      outbound: [],
      limits,
      concurrency,
      alert_recipients: [...new Set((alerts as unknown[]).filter(isStr))],
      ...(klass === 'sandbox'
        ? { machine: d['machine'] ?? {}, skills: Array.isArray(d['skills']) ? d['skills'] : [] }
        : {}),
    },
  };
}
