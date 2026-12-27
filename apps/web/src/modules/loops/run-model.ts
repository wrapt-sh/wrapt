import {
  errorClassText,
  fmtStamp,
  formatTokens,
  outputKindLabel,
  runStatusLabel,
  toolName,
  type DateOptions,
} from './format';
import type { ErrorClass, OutputState, Run, RunLogEntry, RunStatus } from './types';

/*
 * The words of the run page (AG7b D12): the log line per event kind, the state of an output, how
 * a run started and what its tokens were. Pure and unit-tested; nothing here reads the DOM.
 */

const OUTPUT_STATES: Record<OutputState, string> = {
  applied: 'Applied',
  pending: 'Waiting for review',
  accepted: 'Accepted',
  edited: 'Accepted with edits',
  rejected: 'Rejected',
  expired: 'Expired',
  withdrawn: 'Withdrawn',
  failed: 'Failed',
  recorded: 'Recorded',
  test: 'Test only',
};

export const outputStateLabel = (state: OutputState): string => OUTPUT_STATES[state];

/** "Manual", or "Scheduled for Oct 20 08:00" for a run a schedule queued. */
export function triggerText(
  run: Pick<Run, 'trigger_kind' | 'queued_at'>,
  options: DateOptions = {},
): string {
  return run.trigger_kind === 'cron'
    ? `Scheduled for ${fmtStamp(run.queued_at, options)}`
    : 'Manual';
}

const SKIP_REASONS: Record<string, string> = {
  skip_if_running: 'A run was already in progress',
  queue_full: 'The queue was full',
  frozen: 'Loops were frozen',
  loop_not_active: 'The loop was not active',
  precondition: 'A check before the run failed',
};

export const skipReasonText = (reason: string | null | undefined): string =>
  (reason ? SKIP_REASONS[reason] : undefined) ?? 'Not started';

const num = (v: unknown): number => (typeof v === 'number' && Number.isFinite(v) ? v : 0);

/** The tokens of a run: the total the stats count (in plus out) and the parts it reports. */
export function tokenParts(usage: unknown): { total: number; parts: string[] } {
  const u = (typeof usage === 'object' && usage !== null ? usage : {}) as Record<string, unknown>;
  const input = num(u['input_tokens']);
  const output = num(u['output_tokens']);
  const cached = num(u['cache_read_tokens']);
  const parts: string[] = [];
  if (input > 0) parts.push(`${formatTokens(input)} in`);
  if (output > 0) parts.push(`${formatTokens(output)} out`);
  if (cached > 0) parts.push(`${formatTokens(cached)} cached`);
  return { total: input + output, parts };
}

/** One row of the log: a short title, what it carried, and a thread for the machine's start. */
export interface LogLine {
  title: string;
  detail?: string;
  thread?: string;
}

const ARGS_LIMIT = 240;

/** `JSON.stringify` answers `undefined` for `undefined` though it is typed `string`. */
const orEmpty = (text: string | undefined): string => text ?? '';
const json = (value: unknown): string => orEmpty(JSON.stringify(value));

function compact(value: unknown): string {
  let text = json(value);
  if (text.length > ARGS_LIMIT) text = `${text.slice(0, ARGS_LIMIT)}…`;
  return text;
}

const asObject = (payload: unknown): Record<string, unknown> =>
  typeof payload === 'object' && payload !== null ? (payload as Record<string, unknown>) : {};
const str = (v: unknown): string | undefined => (typeof v === 'string' && v !== '' ? v : undefined);

/** The log row of one event; an unknown kind shows its name and JSON (the engine may add kinds). */
export function describeLogEntry(entry: Pick<RunLogEntry, 'kind' | 'payload'>): LogLine {
  const p = asObject(entry.payload);
  switch (entry.kind) {
    case 'status': {
      const status = str(p['status']);
      if (status === 'running') return { title: 'Started' };
      const title = `Ended: ${status ? runStatusLabel(status as RunStatus) : 'unknown'}`;
      const errorClass = str(p['error_class']);
      return errorClass ? { title, detail: errorClassText(errorClass as ErrorClass) } : { title };
    }
    case 'retry': {
      const step = str(p['step']) ?? 'unknown';
      const attempt = num(p['attempt']);
      const why = errorClassText(str(p['class']) as ErrorClass | undefined);
      return {
        title: 'Waiting to retry',
        detail: `Step ${step}, attempt ${String(attempt)}: ${why}`,
      };
    }
    case 'tool.call': {
      const tool = toolName(str(p['tool']) ?? 'tool');
      return p['args'] === undefined
        ? { title: `Called ${tool}` }
        : { title: `Called ${tool}`, detail: compact(p['args']) };
    }
    case 'tool.result': {
      const tool = toolName(str(p['tool']) ?? 'tool');
      if (p['error'] !== undefined) {
        return {
          title: `${tool} failed`,
          detail: str(p['message']) ?? str(p['error']) ?? 'Failed',
        };
      }
      const size = json(p['value']).length;
      return {
        title: `${tool} returned`,
        detail: `${str(p['outcome']) ?? 'ok'} · ${String(size)} characters`,
      };
    }
    case 'message.agent':
      return { title: 'Agent', detail: str(p['text']) ?? '' };
    case 'output': {
      const state = str(p['state']);
      return {
        title: `Output: ${outputKindLabel(str(p['kind']) ?? 'output')}`,
        ...(state ? { detail: outputStateLabel(state as OutputState) } : {}),
      };
    }
    case 'digest': {
      const left = num(p['restricted']);
      return {
        title: 'Read the work',
        detail: `${String(num(p['tasks_read']))} tasks, ${String(num(p['notes_read']))} notes${
          left > 0 ? `, ${String(left)} not allowed to be read` : ''
        }`,
      };
    }
    case 'host.started': {
      const thread = str(p['thread']);
      return thread ? { title: 'Machine started', thread } : { title: 'Machine started' };
    }
    case 'sandbox.finished':
      return {
        title: 'Machine finished',
        detail: p['succeeded'] === true ? 'It succeeded' : 'It did not succeed',
      };
    case 'egress.denied':
      return {
        title: 'Blocked a request',
        detail: `${str(p['host']) ?? 'unknown host'}:${String(num(p['port']))} (${str(p['reason']) ?? 'not allowed'})`,
      };
    default:
      return { title: entry.kind, detail: compact(entry.payload) };
  }
}
