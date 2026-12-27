import type {
  ErrorClass,
  LoopClass,
  OutputDecl,
  PauseInfo,
  ReadsDecl,
  RunStatus,
  TemplateInfo,
  TriggerDef,
} from './types';

/*
 * The words for the machine values of Loops (AG7b D9): pure functions, no React. Cron patterns,
 * trigger summaries, run statuses, durations, token counts, dates in the mockup's style, policy
 * sentences, module and tool names, error classes, pause banners and unavailable reasons.
 */

// ---------------------------------------------------------------- time zones and dates

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

export const viewerTimeZone = (): string => {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    return 'UTC';
  }
};

const normalZone = (zone: string): string =>
  zone === 'Etc/UTC' || zone === 'Z' || zone === 'GMT' || zone === 'Etc/GMT' ? 'UTC' : zone;

export interface DateOptions {
  /** The reference "now", for Today and Yesterday. Defaults to the clock. */
  now?: Date;
  /** The IANA zone the date is shown in. Defaults to the viewer's. */
  timeZone?: string;
}

interface Parts {
  year: number;
  month: number;
  day: number;
  hour: number;
  minute: number;
  weekday: number;
}

function partsOf(date: Date, timeZone: string): Parts {
  const f = new Intl.DateTimeFormat('en-US', {
    timeZone,
    hourCycle: 'h23',
    year: 'numeric',
    month: 'numeric',
    day: 'numeric',
    hour: 'numeric',
    minute: 'numeric',
    weekday: 'short',
  });
  const get: Record<string, string> = {};
  for (const p of f.formatToParts(date)) get[p.type] = p.value;
  return {
    year: Number(get['year']),
    month: Number(get['month']),
    day: Number(get['day']),
    hour: Number(get['hour']),
    minute: Number(get['minute']),
    weekday: WEEKDAYS.indexOf(get['weekday'] ?? ''),
  };
}

const pad2 = (n: number): string => String(n).padStart(2, '0');
const dayNumber = (p: Parts): number => Math.round(Date.UTC(p.year, p.month - 1, p.day) / 864e5);
const dateText = (p: Parts): string => `${MONTHS[p.month - 1] ?? ''} ${String(p.day)}`;

/**
 * The mockup's `fmtWhen`: "Today 09:14", "Yesterday 17:02", "Tomorrow 02:23", "Sat, Oct 24 08:00"
 * within a week, else "Oct 13 08:00".
 */
export function fmtWhen(iso: string, options: DateOptions = {}): string {
  const timeZone = options.timeZone ?? viewerTimeZone();
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  const p = partsOf(at, timeZone);
  const diff = dayNumber(p) - dayNumber(partsOf(options.now ?? new Date(), timeZone));
  const clock = `${pad2(p.hour)}:${pad2(p.minute)}`;
  let day: string;
  if (diff === 0) day = 'Today';
  else if (diff === -1) day = 'Yesterday';
  else if (diff === 1) day = 'Tomorrow';
  else if (Math.abs(diff) < 7) day = `${WEEKDAYS[p.weekday] ?? ''}, ${dateText(p)}`;
  else day = dateText(p);
  return `${day} ${clock}`;
}

/** "Oct 13": the date alone. */
export function fmtDate(iso: string, options: DateOptions = {}): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  return dateText(partsOf(at, options.timeZone ?? viewerTimeZone()));
}

/** "Oct 20 09:14": the date and the clock, never "Today". For run pages and tooltips. */
export function fmtStamp(iso: string, options: DateOptions = {}): string {
  const at = new Date(iso);
  if (Number.isNaN(at.getTime())) return iso;
  const p = partsOf(at, options.timeZone ?? viewerTimeZone());
  return `${dateText(p)} ${pad2(p.hour)}:${pad2(p.minute)}`;
}

// ---------------------------------------------------------------- cron

const DAY_NAMES = [
  'Sundays',
  'Mondays',
  'Tuesdays',
  'Wednesdays',
  'Thursdays',
  'Fridays',
  'Saturdays',
];

export interface CronOptions {
  /** The trigger's zone; shown after the time when it differs from the viewer's. */
  zone?: string;
  /** The viewer's zone. Defaults to the browser's. */
  viewerZone?: string;
}

const isNum = (s: string): boolean => /^\d{1,2}$/.test(s);

function joinList(items: readonly string[]): string {
  if (items.length <= 1) return items.join('');
  return `${items.slice(0, -1).join(', ')} and ${items[items.length - 1] ?? ''}`;
}

/** The day names of a day-of-week field (`1`, `1,4`, `0-6` is not handled), or undefined. */
function weekdays(field: string): string[] | undefined {
  const parts = field.split(',');
  const names: string[] = [];
  for (const part of parts) {
    if (!/^[0-7]$/.test(part)) return undefined;
    const name = DAY_NAMES[Number(part) % 7];
    if (name === undefined) return undefined;
    names.push(name);
  }
  return new Set(names).size === names.length ? names : undefined;
}

/**
 * A 5-field cron pattern in words: "Every hour", "Every day at 09:00", "Every night at 02:23"
 * (hours 00 to 05), "Weekdays at 08:30", "Mondays and Thursdays at 08:00", "Every 15 minutes",
 * "Monthly on day 1 at 10:00"; anything else is returned as it is.
 */
export function cronText(cron: string, options: CronOptions = {}): string {
  const fields = cron.trim().split(/\s+/);
  const zone = options.zone === undefined ? undefined : normalZone(options.zone);
  const viewer = normalZone(options.viewerZone ?? viewerTimeZone());
  const zoneSuffix = zone !== undefined && zone !== viewer ? ` ${zone}` : '';
  const raw = (): string => (zoneSuffix === '' ? cron : `${cron} (${zone ?? ''})`);
  if (fields.length !== 5) return raw();
  const [minute = '', hour = '', dom = '', month = '', dow = ''] = fields;

  const step = /^\*\/(\d{1,2})$/.exec(minute);
  if (step && hour === '*' && dom === '*' && month === '*' && dow === '*') {
    const n = Number(step[1]);
    return n === 1 ? 'Every minute' : `Every ${String(n)} minutes`;
  }
  if (minute === '0' && hour === '*' && dom === '*' && month === '*' && dow === '*') {
    return 'Every hour';
  }
  if (!isNum(minute) || !isNum(hour) || Number(minute) > 59 || Number(hour) > 23) return raw();
  const clock = `${pad2(Number(hour))}:${pad2(Number(minute))}${zoneSuffix}`;
  if (month !== '*') return raw();

  if (dom === '*' && dow === '*') {
    return `${Number(hour) <= 5 ? 'Every night' : 'Every day'} at ${clock}`;
  }
  if (dom === '*' && dow === '1-5') return `Weekdays at ${clock}`;
  if (dom === '*') {
    const names = weekdays(dow);
    return names === undefined ? raw() : `${joinList(names)} at ${clock}`;
  }
  if (isNum(dom) && dow === '*' && Number(dom) >= 1 && Number(dom) <= 31) {
    return `Monthly on day ${String(Number(dom))} at ${clock}`;
  }
  return raw();
}

export type ParsedTrigger = { kind: 'manual' } | { kind: 'cron'; cron: string; zone: string };

/** `LoopListItem.trigger_summary`: `"<cron> (<zone>)"` joined by `"; "`, or `Manual`. */
export function parseTriggerSummary(summary: string): ParsedTrigger[] {
  return summary
    .split('; ')
    .map((part) => part.trim())
    .filter((part) => part !== '')
    .map((part): ParsedTrigger => {
      if (part === 'Manual') return { kind: 'manual' };
      const m = /^(.*) \(([^()]+)\)$/.exec(part);
      return m
        ? { kind: 'cron', cron: m[1] ?? '', zone: m[2] ?? 'UTC' }
        : { kind: 'cron', cron: part, zone: 'UTC' };
    });
}

/** The list row's trigger text: the humanised crons joined by "; ", or "Manual". */
export function triggerSummaryText(summary: string, options: { viewerZone?: string } = {}): string {
  const triggers = parseTriggerSummary(summary);
  if (triggers.length === 0) return 'Manual';
  return triggers
    .map((t) =>
      t.kind === 'manual'
        ? 'Manual'
        : cronText(t.cron, {
            zone: t.zone,
            ...(options.viewerZone === undefined ? {} : { viewerZone: options.viewerZone }),
          }),
    )
    .join('; ');
}

/** The detail's trigger line, from `definition.triggers`. */
export function triggersText(
  triggers: readonly Pick<TriggerDef, 'kind' | 'cron' | 'timezone'>[] | undefined,
  options: { viewerZone?: string } = {},
): string {
  const crons = (triggers ?? []).filter((t) => t.kind === 'cron' && t.cron);
  if (crons.length === 0) return 'Runs when started';
  return crons
    .map((t) =>
      cronText(t.cron ?? '', {
        zone: t.timezone ?? 'UTC',
        ...(options.viewerZone === undefined ? {} : { viewerZone: options.viewerZone }),
      }),
    )
    .join('; ');
}

/** The detail's "Next: Oct 27 11:00" / "Next: Paused" / "Runs when started". */
export function nextText(input: {
  status: string;
  nextFire: string | null | undefined;
  scheduled: boolean;
  now?: Date;
  timeZone?: string;
}): string {
  if (input.status === 'paused') return 'Next: Paused';
  if (input.status === 'draft') return 'Starts when published';
  if (!input.scheduled) return 'Runs when started';
  if (!input.nextFire) return 'Next: –';
  return `Next: ${fmtWhen(input.nextFire, {
    ...(input.now === undefined ? {} : { now: input.now }),
    ...(input.timeZone === undefined ? {} : { timeZone: input.timeZone }),
  })}`;
}

// ---------------------------------------------------------------- numbers

/** "2m 40s", "0m 48s", "1h 23m"; a dash for none. */
export function formatDuration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return '–';
  const total = Math.max(0, Math.round(ms / 1000));
  if (total >= 3600) {
    return `${String(Math.floor(total / 3600))}h ${pad2(Math.floor((total % 3600) / 60))}m`;
  }
  return `${String(Math.floor(total / 60))}m ${pad2(total % 60)}s`;
}

const trim0 = (s: string): string => s.replace(/\.0$/, '');

/** "840", "1.5k", "84k", "1.2M". */
export function formatTokens(n: number): string {
  if (n < 1000) return String(Math.round(n));
  if (n < 10_000) return `${trim0((n / 1000).toFixed(1))}k`;
  const k = Math.round(n / 1000);
  if (k < 1000) return `${String(k)}k`;
  return `${trim0((n / 1e6).toFixed(1))}M`;
}

/** The "Succeeded" tile: a whole percentage of the finished runs, or a dash when none finished. */
export function successText(stats: { succeeded: number; finished: number }): string {
  return stats.finished > 0
    ? `${String(Math.round((stats.succeeded / stats.finished) * 100))}%`
    : '–';
}

// ---------------------------------------------------------------- labels

const RUN_STATUS_LABELS: Record<RunStatus, string> = {
  queued: 'Queued',
  running: 'Running',
  succeeded: 'Done',
  needs_review: 'Needs review',
  failed: 'Failed',
  skipped: 'Skipped',
  cancelled: 'Cancelled',
  timed_out: 'Timed out',
  test: 'Test',
};

export const runStatusLabel = (status: RunStatus): string => RUN_STATUS_LABELS[status];

/** The list row's last-run dot: bad on `failed` and `timed_out`, none without a run. */
export function lastRunDot(status: RunStatus | null | undefined): 'good' | 'bad' | 'none' {
  if (status === null || status === undefined) return 'none';
  return status === 'failed' || status === 'timed_out' ? 'bad' : 'good';
}

export const classLabel = (c: LoopClass): string =>
  c === 'workflow' ? 'Workflow' : c === 'agent' ? 'Agent' : 'VM';

/** The "Runs on" row, by class (PRD-05 section 6). */
export function runsOn(c: LoopClass): string {
  if (c === 'workflow') return 'Coded workflow (no VM)';
  if (c === 'agent') return 'Agent without a machine';
  return 'A fresh wrapt VM per run; the account is borrowed from the shared pool';
}

const MODULE_NAMES: Record<string, string> = {
  tasks: 'Tasks',
  notes: 'Notes',
  meetings: 'Meetings',
  threads: 'Threads',
  loops: 'Loops',
  web: 'Web analytics',
  product: 'Product analytics',
  ab: 'A/B tests',
  revenue: 'Revenue analytics',
  crm: 'CRM',
  inbox: 'Inbox',
  review: 'Review',
  comments: 'Comments',
  activity: 'Activity',
  search: 'Search',
  links: 'Links',
  internet: 'Internet',
  metering: 'Metering',
  harness: 'Wrapt',
};

const cap = (s: string): string => (s === '' ? s : (s[0] ?? '').toUpperCase() + s.slice(1));

export const moduleName = (id: string): string => MODULE_NAMES[id] ?? cap(id);

const DATA_CLASS_NAMES: Record<string, string> = {
  revenue: 'Revenue',
  'crm.pii': 'CRM personal data',
  'recordings.private': 'Private recordings',
  'analytics.pii': 'Analytics personal data',
  secrets: 'Secrets',
};

/** A data class in words (`crm.pii` is "CRM personal data"). */
export const dataClassName = (id: string): string =>
  DATA_CLASS_NAMES[id] ?? cap(id.replaceAll('.', ' ').replaceAll('_', ' '));

/** The tools a version may call, readable: module toolsets are left out, every module is one. */
export const allowedToolNames = (tools: readonly string[]): string[] =>
  tools.filter((t) => t.startsWith('tool:')).map((t) => toolName(t.slice('tool:'.length)));

const INTEGRATION_NAMES: Record<string, string> = { github: 'GitHub' };
export const integrationName = (id: string): string => INTEGRATION_NAMES[id] ?? cap(id);

/** "notes.create" is "Create notes"; "crm.update_company" is "Update company in CRM". */
export function toolName(tool: string): string {
  const dot = tool.indexOf('.');
  if (dot < 0) return cap(tool.replaceAll('_', ' '));
  const mod = moduleName(tool.slice(0, dot));
  const [verb = '', ...noun] = tool.slice(dot + 1).split('_');
  if (noun.length === 0) {
    return `${cap(verb)} ${mod === mod.toUpperCase() ? mod : mod.toLowerCase()}`;
  }
  return `${cap(verb)} ${noun.join(' ')} in ${mod}`;
}

const OUTPUT_KINDS: Record<string, string> = {
  entity_create: 'New item',
  entity_patch: 'Field change',
  draft: 'Draft',
  outbound_action: 'Outbound post',
  alert: 'Alert',
  pull_request: 'Pull request',
  run_report: 'Run report',
};

export const outputKindLabel = (kind: string): string =>
  OUTPUT_KINDS[kind] ?? cap(kind.replaceAll('_', ' '));

/** The tags of what a loop reaches beyond company data: integrations, then the internet scopes. */
export function readTags(reads: Pick<ReadsDecl, 'integrations' | 'internet'>): string[] {
  return [
    ...(reads.integrations ?? []).map(integrationName),
    ...(reads.internet?.search ? ['Web search'] : []),
    ...(reads.internet?.fetch ? ['Read web pages'] : []),
  ];
}

// ---------------------------------------------------------------- sentences

/** The "Results" sentence of an output policy. */
export function policySentence(output: Pick<OutputDecl, 'policy' | 'min_confidence'>): string {
  if (output.policy === 'direct') return 'Apply automatically';
  if (output.policy === 'review') return 'Every result needs approval';
  return output.min_confidence === null || output.min_confidence === undefined
    ? 'Apply above a confidence threshold, review the rest'
    : `Apply at ${String(Math.round(output.min_confidence * 100))}% confidence or higher, review the rest`;
}

/** A run's error class in words. `wallClockMinutes` is the loop's limit, for a timeout. */
export function errorClassText(
  errorClass: ErrorClass | null | undefined,
  options: { wallClockMinutes?: number } = {},
): string {
  switch (errorClass) {
    case 'limit_exceeded':
      return 'The run hit its tool-call limit';
    case 'timeout':
      return options.wallClockMinutes === undefined
        ? 'The run timed out'
        : `Timed out after ${String(options.wallClockMinutes)} minutes`;
    case 'permission_revoked':
      return 'The owner lost access to what the loop uses';
    case 'invalid_definition':
      return 'The loop’s settings are not valid';
    case 'refusal':
      return 'The model declined to do the task';
    case 'precondition_error':
      return 'A check before the run failed';
    default:
      return 'The run stopped on an error';
  }
}

const FROZEN_DEFAULT = 'Frozen by an admin';

/** The banner of a paused loop, worded per cause (D7). */
export function pauseBanner(
  paused: Pick<PauseInfo, 'cause'> & Partial<PauseInfo>,
  options: DateOptions & { by?: string } = {},
): string {
  const reason = paused.reason?.trim() ?? '';
  switch (paused.cause) {
    case 'manual': {
      const when =
        paused.paused_at === undefined || paused.paused_at === null
          ? ''
          : ` ${fmtDate(paused.paused_at, options)}`;
      const by = options.by === undefined ? '' : ` by ${options.by}`;
      return `Paused${when}${by}${reason === '' ? '' : `: ${reason}`}`;
    }
    case 'auto_failures':
      return 'Paused after 3 failed runs in a row';
    case 'permission_revoked':
      return reason === '' ? 'Stopped: the owner lost access' : `Stopped: ${reason}`;
    case 'frozen':
      return reason === '' || reason === FROZEN_DEFAULT
        ? FROZEN_DEFAULT
        : `${FROZEN_DEFAULT}: ${reason}`;
    case 'moving':
      return 'Paused while Wrapt is moving';
  }
}

function missingItem(item: string): string {
  const [kind = '', ...rest] = item.split(' ');
  const name = rest.join(' ');
  if (kind === 'integration' && name !== '') return `the ${integrationName(name)} integration`;
  if (kind === 'module' && name !== '') return `the ${moduleName(name)} module`;
  if (item === 'sandbox host') return 'a sandbox host';
  if (item === 'workflow body') return 'its workflow';
  if (item === 'AI service') return 'the AI service';
  return item;
}

/** Why a template or a loop cannot be used yet, from the API's `missing` list. */
export function unavailableText(template: Pick<TemplateInfo, 'missing' | 'available_in'>): string {
  const needs =
    template.missing.length === 0
      ? ''
      : `: it needs ${joinList(template.missing.map(missingItem))}`;
  return `Not available yet${needs}.`;
}

const REASONS: Record<string, string> = {
  class_unavailable: 'This kind of loop cannot run in this workspace yet.',
  loop_not_active: 'The loop is not active, so this is not possible now.',
  not_owner: 'Only the loop’s owner or an admin can do this.',
  access_changed: 'What the loop can read or write changed. Review the access again.',
  draft_is_for_tests: 'A draft can only be tested, not run for real. Publish it first.',
  admin_only: 'Only an admin can choose this.',
  limit_exceeded: 'A limit was exceeded.',
  invalid_definition: 'Some settings of the loop are not valid.',
};

/** The sentence for a problem's `reason` extension (D4); undefined for an unknown one. */
export function reasonSentence(reason: string | undefined, detail?: string): string | undefined {
  if (reason === undefined) return undefined;
  if (reason === 'class_unavailable' && detail !== undefined && detail !== '') {
    return `This kind of loop cannot run in this workspace yet: ${detail}.`;
  }
  return REASONS[reason];
}
