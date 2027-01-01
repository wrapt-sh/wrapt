import { clockTime } from '../format';
import { EMPTY_DELTAS, type Deltas } from './deltas';
import type {
  ApprovalDecision,
  ApprovalKind,
  ApprovalView,
  EventOrigin,
  FileChange,
  PlanItem,
  PrState,
  SubagentStatus,
  SubagentView,
  ThreadEventV1,
  ToolFamily,
  ToolStatus,
  TurnStatus,
} from '../types';

/*
 * The timeline reducer (AG6b D5): events, partial deltas and approvals in, rows out. Pure; the
 * rows are what the screen draws. Unknown event kinds produce no row, `usage` is not a row.
 */

interface RowBase {
  /** Stable React key. */
  id: string;
  seq: number;
  at: string;
  origin: EventOrigin;
  /** Typed in the console (THR-FR-53): the row says "in console". */
  inConsole: boolean;
}

export interface UserRow extends RowBase {
  kind: 'user';
  /** Empty when the text is stored as a blob (`textRef`, a first message over 64 KiB). */
  text: string;
  textRef?: string | undefined;
  by: string | undefined;
  attachments: { name: string; file_id?: string }[];
  /** Posted during a running turn: waits for the next `turn.started` (THR-FR-22). */
  queued: boolean;
  /** The console has the agent; the message goes out when it is idle (THR-FR-52). */
  waitingForConsole: boolean;
  /**
   * The container stopped while the message was on its way (`message.undelivered`), so it may not
   * have reached the agent: `open` offers to send it again, `resent` says that somebody did.
   */
  undelivered?: 'open' | 'resent';
}
export interface AgentRow extends RowBase {
  kind: 'agent';
  msgId: string;
  text: string;
  /** Still streaming: only deltas so far. */
  partial: boolean;
}
export interface ReasoningRow extends RowBase {
  kind: 'reasoning';
  summary: string;
}
export interface ToolRow extends RowBase {
  kind: 'tool';
  callId: string;
  family: ToolFamily;
  name: string;
  server: string | undefined;
  module: string | undefined;
  /** `name` plus a one-line summary of the input. */
  call: string;
  status: 'running' | ToolStatus;
  summary: string | undefined;
  exitCode: number | undefined;
  output: string | undefined;
  outputRef: string | undefined;
  /** Output received so far while the tool runs. */
  liveOutput: string | undefined;
}
export interface FileRow extends RowBase {
  kind: 'file';
  path: string;
  change: FileChange;
  additions: number | undefined;
  deletions: number | undefined;
  diff: string | undefined;
  diffRef: string | undefined;
}
export interface ApprovalRow extends RowBase {
  kind: 'approval';
  approvalId: string;
  approvalKind: ApprovalKind;
  callId: string | undefined;
  tool: string | undefined;
  details: unknown;
  status: 'pending' | 'resolved' | 'expired';
  decision: ApprovalDecision | undefined;
  decidedBy: string | undefined;
  message: string | undefined;
}

/**
 * A subagent of the main agent (TC7): the main agent's `Agent` or `Task` call, drawn as one card
 * that opens the subagent view. What happens inside it never becomes a row of this timeline.
 */
export interface SubagentRow extends RowBase {
  kind: 'subagent';
  /** The tool-use id: the `subagent` of the route and of `GET /events?subagent=`. */
  callId: string;
  /** What kind of subagent (`Explore`), else the tool's name. */
  subagentKind: string;
  title: string;
  prompt: string;
  startedAt: string;
  finishedAt: string | undefined;
  state: SubagentStatus;
  /** Its approvals, pending or answered, oldest first; the card draws the pending ones. */
  approvals: ApprovalRow[];
  /** The report: the output of its call. */
  output: string | undefined;
  outputRef: string | undefined;
}

/** The typed cards of `system` events (D2.7); everything else is a plain centred note. */
export type SystemCard = 'note' | 'pr' | 'error';
export interface SystemRow extends RowBase {
  kind: 'system';
  code: string;
  text: string;
  card: SystemCard;
  repo: string | undefined;
  number: number | undefined;
  url: string | undefined;
  prState: PrState | undefined;
  port: number | undefined;
}
export interface TurnRow extends RowBase {
  kind: 'turn';
  status: Exclude<TurnStatus, 'done'>;
  error: string | undefined;
}

/** A dev-server preview of the sandbox (AG4). Its data source is a separate route, not `system` events. */
export interface PreviewRow extends RowBase {
  kind: 'preview';
  port: number;
  process: string | undefined;
}

export type TimelineRow =
  | UserRow
  | AgentRow
  | ReasoningRow
  | ToolRow
  | FileRow
  | ApprovalRow
  | SubagentRow
  | SystemRow
  | TurnRow
  | PreviewRow;

export interface Timeline {
  rows: TimelineRow[];
  /** The latest `plan.updated`, pinned at the top of the chat. */
  plan: PlanItem[] | null;
}

export interface TimelineOptions {
  /** `seq` of messages the server held back because the console has the agent. */
  consoleQueued?: ReadonlySet<number>;
  /** Previews to place by time (AG4's route; none until it exists). */
  previews?: readonly { port: number; process?: string; at: string }[];
  /** The thread's subagents as the server lists them: their status wins over what the events say. */
  subagents?: readonly SubagentView[];
  /**
   * How many subagents the thread has in all (`subagent_count`). The list is capped and holds
   * every waiting and running one first, so when it is full and ends with an ended one, a
   * subagent it leaves out that started no later than that one has ended too.
   */
  subagentCount?: number | undefined;
  /**
   * A subagent's tool-use id: the timeline of that subagent's own events (the subagent view).
   * Its events are the top level then; the main agent's and the other subagents' are not rows.
   */
  scope?: string;
}

/**
 * The plumbing the chat does not draw (OS5c-3 D4): which driver has the agent, a switch asked for,
 * and a session that started. The header's Chat | Console switch says where the agent is. The
 * events stay in the API, the CLI and MCP, and old history loses the lines too. A failed switch
 * (`driver.switch.failed`) is drawn.
 */
const HIDDEN_SYSTEM_CODES: ReadonlySet<string> = new Set([
  'driver.switched',
  'driver.switch_requested',
  'session.started',
]);

/** The mapping of `system` codes to cards (D2.7). */
export function systemCard(code: string): SystemCard {
  switch (code) {
    case 'pr.linked':
      return 'pr';
    default:
      return code === 'error' || code.endsWith('.failed') ? 'error' : 'note';
  }
}

const SUMMARY_KEYS = ['command', 'pattern', 'query', 'url', 'file_path', 'path', 'name'] as const;
const MAX_SUMMARY = 120;

/** One line for a tool's input: the command, path or pattern if there is one, else the first value. */
export function inputSummary(input: unknown): string {
  if (typeof input === 'string') return clip(input);
  if (typeof input !== 'object' || input === null) return '';
  const record = input as Record<string, unknown>;
  const parts: string[] = [];
  for (const key of SUMMARY_KEYS) {
    const value = record[key];
    if (typeof value === 'string' && value !== '') {
      parts.push(value);
      if (key === 'pattern' && typeof record['path'] === 'string') parts.push(record['path']);
      break;
    }
  }
  if (parts.length === 0) {
    const first = Object.values(record).find((v) => typeof v === 'string' || typeof v === 'number');
    if (first !== undefined) parts.push(String(first));
  }
  return clip(parts.join(' '));
}

const POSITIONAL_KEYS = new Set(['query', 'key', 'id']);

function quoteArg(value: unknown): string {
  if (typeof value === 'string') return JSON.stringify(value);
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return JSON.stringify(value);
}

/**
 * The call line of a tool card (mockup `.call`): the command for the shell family, the path for
 * the edit family, `name(args)` for mcp tools, else the name and the first input value.
 */
export function toolCall(family: ToolFamily, name: string, input: unknown): string {
  const record =
    typeof input === 'object' && input !== null && !Array.isArray(input)
      ? (input as Record<string, unknown>)
      : undefined;
  if (family === 'shell') {
    const command = record?.['command'];
    if (typeof command === 'string' && command.trim() !== '') return clip(command);
  }
  if (family === 'edit') {
    const path = record?.['file_path'] ?? record?.['path'];
    if (typeof path === 'string' && path !== '') return clip(path);
  }
  if (family === 'mcp' && (record !== undefined || input === undefined)) {
    const entries = Object.entries(record ?? {});
    const args = entries.map(([key, value], i) =>
      i === 0 && POSITIONAL_KEYS.has(key) ? quoteArg(value) : `${key}=${quoteArg(value)}`,
    );
    return `${name}(${args.join(', ')})`;
  }
  return [name, inputSummary(input)].filter(Boolean).join(' ');
}

function clip(text: string): string {
  const line = (text.split('\n')[0] ?? '').trim();
  return line.length > MAX_SUMMARY ? `${line.slice(0, MAX_SUMMARY - 1)}…` : line;
}

export function buildTimeline(
  events: readonly ThreadEventV1[],
  deltas: Deltas,
  approvals: readonly ApprovalView[] = [],
  options: TimelineOptions = {},
): Timeline {
  const rows: TimelineRow[] = [];
  const tools = new Map<string, ToolRow>();
  const approvalRows = new Map<string, ApprovalRow>();
  const subagents = new Map<string, SubagentRow>();
  const subagentApprovals: [string, ApprovalRow][] = [];
  const finalMessages = new Set<string>();
  const finalTools = new Set<string>();
  let plan: PlanItem[] | null = null;
  let turnOpen = false;
  let pending: { row: UserRow; turn: string | null | undefined }[] = [];
  /**
   * The plan card waiting in the open turn (TC5): the next message a person sends from the chat is
   * its *Keep planning* note ("or reply below"), which the driver answers at once and runs no turn
   * for, so that message is not queued.
   */
  let planWaiting: string | undefined;
  // People's chat messages, newest last: an old driver echoed each into its turn without `by`.
  const asked: UserRow[] = [];

  for (const event of events) {
    if (event.kind === 'message.agent') finalMessages.add(event.data.msg_id);
    else if (event.kind === 'tool.completed') finalTools.add(event.data.call_id);
  }

  const base = (event: ThreadEventV1, suffix = ''): RowBase => ({
    id: `${String(event.seq)}${suffix}`,
    seq: event.seq,
    at: event.at,
    origin: event.origin,
    inConsole: event.origin === 'console',
  });

  const subagentRow = (
    event: ThreadEventV1,
    callId: string,
    name: string,
    input: unknown,
  ): SubagentRow => {
    const record =
      typeof input === 'object' && input !== null ? (input as Record<string, unknown>) : {};
    const text = (key: string): string => {
      const value = record[key];
      return typeof value === 'string' ? value.trim() : '';
    };
    const subagentKind = text('subagent_type') || name;
    return {
      ...base(event),
      kind: 'subagent',
      callId,
      subagentKind,
      title: text('description') || (text('prompt').split('\n')[0] ?? '') || subagentKind,
      prompt: text('prompt'),
      startedAt: event.at,
      finishedAt: undefined,
      state: 'running',
      approvals: [],
      output: undefined,
      outputRef: undefined,
    };
  };

  const userRow = (seq: number | undefined): UserRow | undefined =>
    rows.find((r): r is UserRow => r.kind === 'user' && r.seq === seq);

  const approvalRow = (event: ThreadEventV1 & { kind: 'approval.requested' }): ApprovalRow => {
    const details = event.data.details;
    return {
      ...base(event),
      kind: 'approval',
      approvalId: event.data.approval_id,
      approvalKind: event.data.kind,
      callId: event.data.call_id,
      tool:
        typeof details === 'object' && details !== null ? stringField(details, 'tool') : undefined,
      details,
      status: 'pending',
      decision: undefined,
      decidedBy: undefined,
      message: undefined,
    };
  };

  for (const event of events) {
    // What a subagent does is not part of the chat that started it; its approvals reach its card.
    if (event.parent !== options.scope) {
      if (event.kind === 'approval.requested') {
        const row = approvalRow(event);
        approvalRows.set(row.approvalId, row);
        if (event.parent !== undefined) subagentApprovals.push([event.parent, row]);
      } else if (event.kind === 'approval.resolved') {
        const row = approvalRows.get(event.data.approval_id);
        if (row) {
          row.status = 'resolved';
          row.decision = event.data.decision;
          // The driver echoes a decision without the person: keep the name already known.
          row.decidedBy = event.data.by ?? row.decidedBy;
          row.message = event.data.message ?? row.message;
        }
      }
      continue;
    }
    switch (event.kind) {
      case 'turn.started':
        turnOpen = true;
        planWaiting = undefined;
        for (const { row } of pending) row.queued = false;
        pending = [];
        // The chat has the agent again and works on what waited for the console.
        if (event.origin !== 'console')
          for (const row of rows) if (row.kind === 'user') row.waitingForConsole = false;
        break;
      case 'turn.completed':
        turnOpen = false;
        planWaiting = undefined;
        // A row inside this turn is not waiting for it any more (an echo is never "Queued").
        for (const item of pending)
          if (item.turn && item.turn === event.turn) item.row.queued = false;
        pending = pending.filter((item) => item.row.queued);
        // A turn that did not end done stops its subagents still running (the server's sweep).
        if (event.data.status !== 'done')
          for (const sub of subagents.values())
            if (sub.state === 'running') {
              sub.state = 'stopped';
              sub.finishedAt = event.at;
            }
        if (event.data.status !== 'done')
          rows.push({
            ...base(event),
            kind: 'turn',
            status: event.data.status,
            error: event.data.error,
          });
        break;
      case 'message.user': {
        // Threads started before the driver stopped echoing the chat message into its turn
        // store the text twice: skip the copy without `by` that repeats a message people sent.
        if (
          event.turn &&
          event.origin !== 'console' &&
          event.data.by === undefined &&
          asked.some((a) => a.text === event.data.text)
        )
          break;
        const row: UserRow = {
          ...base(event),
          kind: 'user',
          text: event.data.text ?? '',
          ...(event.data.text === undefined && event.data.text_ref !== undefined
            ? { textRef: event.data.text_ref }
            : {}),
          by: event.data.by,
          // Entity references the core stored with the message show like attachments.
          attachments: [
            ...(event.data.attachments ?? []),
            ...((event.data as { refs?: string[] }).refs ?? []).map((name) => ({ name })),
          ],
          queued: turnOpen,
          waitingForConsole: options.consoleQueued?.has(event.seq) ?? false,
        };
        if (
          turnOpen &&
          planWaiting !== undefined &&
          event.origin !== 'console' &&
          event.data.by !== undefined
        ) {
          // The reply to the plan card is its note, answered now (TC5, "or reply below").
          row.queued = false;
          planWaiting = undefined;
        }
        if (row.queued) pending.push({ row, turn: event.turn });
        const repeated = userRow(event.data.resend_of);
        if (repeated) repeated.undelivered = 'resent';
        if (event.data.by !== undefined && event.origin !== 'console') asked.push(row);
        rows.push(row);
        break;
      }
      case 'message.agent':
        rows.push({
          ...base(event),
          kind: 'agent',
          msgId: event.data.msg_id,
          text: event.data.text,
          partial: false,
        });
        break;
      case 'reasoning':
        if (event.data.summary)
          rows.push({ ...base(event), kind: 'reasoning', summary: event.data.summary });
        break;
      case 'tool.started': {
        if (event.data.family === 'subagent') {
          const row = subagentRow(event, event.data.call_id, event.data.name, event.data.input);
          subagents.set(row.callId, row);
          rows.push(row);
          break;
        }
        const row: ToolRow = {
          ...base(event),
          kind: 'tool',
          callId: event.data.call_id,
          family: event.data.family,
          name: event.data.name,
          server: event.data.server,
          module: event.data.module,
          call: toolCall(event.data.family, event.data.name, event.data.input),
          status: 'running',
          summary: undefined,
          exitCode: undefined,
          output: undefined,
          outputRef: undefined,
          liveOutput: undefined,
        };
        tools.set(row.callId, row);
        rows.push(row);
        break;
      }
      case 'tool.completed': {
        const sub = subagents.get(event.data.call_id);
        if (sub) {
          // One its turn already stopped keeps that end, as on the server.
          if (sub.state !== 'running') break;
          sub.finishedAt = event.at;
          sub.state = event.data.status === 'ok' ? 'done' : 'failed';
          sub.output = event.data.output;
          sub.outputRef = event.data.output_ref;
          break;
        }
        let row = tools.get(event.data.call_id);
        if (!row && event.data.family === 'subagent') {
          const late = subagentRow(
            event,
            event.data.call_id,
            event.data.name ?? 'Agent',
            undefined,
          );
          late.finishedAt = event.at;
          late.state = event.data.status === 'ok' ? 'done' : 'failed';
          late.output = event.data.output;
          late.outputRef = event.data.output_ref;
          subagents.set(late.callId, late);
          rows.push(late);
          break;
        }
        if (!row) {
          // A completion whose start was never seen (a late reader): still a card.
          const name = event.data.name ?? 'tool';
          row = {
            ...base(event),
            kind: 'tool',
            callId: event.data.call_id,
            family: event.data.family ?? 'other',
            name,
            server: undefined,
            module: undefined,
            call: name,
            status: 'running',
            summary: undefined,
            exitCode: undefined,
            output: undefined,
            outputRef: undefined,
            liveOutput: undefined,
          };
          tools.set(row.callId, row);
          rows.push(row);
        }
        row.status = event.data.status;
        row.summary = event.data.summary;
        row.exitCode = event.data.exit_code;
        row.output = event.data.output;
        row.outputRef = event.data.output_ref;
        break;
      }
      case 'file.changed':
        rows.push({
          ...base(event),
          kind: 'file',
          path: event.data.path,
          change: event.data.change,
          additions: event.data.additions,
          deletions: event.data.deletions,
          diff: event.data.diff,
          diffRef: event.data.diff_ref,
        });
        break;
      case 'plan.updated':
        plan = event.data.items;
        break;
      case 'approval.requested': {
        const row = approvalRow(event);
        approvalRows.set(row.approvalId, row);
        if (event.data.kind === 'plan') planWaiting = row.approvalId;
        rows.push(row);
        break;
      }
      case 'approval.resolved': {
        if (planWaiting === event.data.approval_id) planWaiting = undefined;
        const row = approvalRows.get(event.data.approval_id);
        if (row) {
          row.status = 'resolved';
          row.decision = event.data.decision;
          // The driver echoes a decision without the person: keep the name already known.
          row.decidedBy = event.data.by ?? row.decidedBy;
          row.message = event.data.message ?? row.message;
        }
        break;
      }
      case 'system': {
        const d = event.data;
        // Previews belong to AG4's route, not to system events (AG6a declined `preview.opened`).
        if (d.code === 'preview.opened' || HIDDEN_SYSTEM_CODES.has(d.code)) break;
        if (d.code === 'message.undelivered') {
          // Said at the message itself; a message that is not loaded leaves the note.
          const row = userRow(d.message);
          if (row) {
            row.undelivered = 'open';
            row.queued = false;
            pending = pending.filter((item) => item.row !== row);
            break;
          }
        }
        rows.push({
          ...base(event),
          kind: 'system',
          code: d.code,
          text: systemText(d),
          card: systemCard(d.code),
          repo: d.repo,
          number: d.number,
          url: d.url,
          prState: d.state,
          port: d.port,
        });
        break;
      }
      default:
        // `usage`, and any kind this client does not know (the schema is open): no row.
        break;
    }
  }

  // In the main chat, an approval of a subagent that has no card here (one a subagent started,
  // or whose start is not loaded) is still drawn, as an ordinary approval.
  if (options.scope === undefined)
    for (const [id, row] of subagentApprovals)
      if (!subagents.has(id)) {
        const index = rows.findIndex((r) => r.seq > row.seq);
        rows.splice(index < 0 ? rows.length : index, 0, row);
      }

  for (const preview of options.previews ?? []) {
    const row: PreviewRow = {
      id: `preview-${String(preview.port)}`,
      seq: 0,
      at: preview.at,
      origin: 'system',
      inConsole: false,
      kind: 'preview',
      port: preview.port,
      process: preview.process,
    };
    const index = rows.findIndex((r) => r.at > preview.at);
    rows.splice(index < 0 ? rows.length : index, 0, row);
  }

  // The approvals read from the server fill what the events have not said yet.
  for (const view of approvals) {
    const row = approvalRows.get(view.id);
    if (!row || row.status !== 'pending' || view.status === 'pending') continue;
    row.status = view.status;
    row.decision = view.decision ?? undefined;
    row.decidedBy = view.decided_by ?? undefined;
    row.message = view.message ?? undefined;
  }

  // Each subagent's state: the server's word when it lists the subagent, else what the events say
  // (running until its call completes; waiting while one of its approvals is pending).
  const waitingOn = new Set<string>();
  for (const view of approvals)
    if (view.status === 'pending' && view.subagent) waitingOn.add(view.subagent);
  for (const [id, row] of subagentApprovals) {
    const sub = subagents.get(id);
    if (!sub) continue;
    sub.approvals.push(row);
    if (row.status === 'pending') waitingOn.add(id);
  }
  const listed = new Map((options.subagents ?? []).map((s) => [s.id, s]));
  const last = options.subagents?.at(-1);
  const endedBefore =
    last !== undefined &&
    (options.subagentCount ?? 0) > listed.size &&
    last.status !== 'running' &&
    last.status !== 'waiting'
      ? Date.parse(last.started_at)
      : undefined;
  for (const row of subagents.values()) {
    const server = listed.get(row.callId);
    if (server) {
      row.state = server.status;
      row.startedAt = server.started_at;
      row.finishedAt = server.finished_at ?? undefined;
      // A pending approval the list has not caught up with yet still makes it wait.
      if (row.state === 'running' && waitingOn.has(row.callId)) row.state = 'waiting';
    } else if (
      row.state === 'running' &&
      endedBefore !== undefined &&
      Date.parse(row.startedAt) <= endedBefore
    ) {
      // Left out of a full list that ends with an ended one: it ended (a new sandbox
      // generation stopped it), though its events never said so.
      row.state = 'stopped';
    } else if (row.state === 'running' && waitingOn.has(row.callId)) {
      row.state = 'waiting';
    }
  }

  // Partials: the live output of a running tool, and agent text not yet final.
  for (const [callId, text] of deltas.tools) {
    const row = tools.get(callId);
    if (row && !finalTools.has(callId) && row.status === 'running') row.liveOutput = text;
  }
  let tail = events.at(-1)?.seq ?? 0;
  for (const [msgId, text] of deltas.messages) {
    if (finalMessages.has(msgId) || text === '') continue;
    // A subagent's text streams into its own view, never into the chat that started it.
    if (deltas.parents.get(msgId) !== options.scope) continue;
    tail += 1;
    rows.push({
      id: `partial-${msgId}`,
      seq: tail,
      at: events.at(-1)?.at ?? '',
      origin: 'chat',
      inConsole: false,
      kind: 'agent',
      msgId,
      text,
      partial: true,
    });
  }

  return { rows, plan };
}

/** `capacity.waiting` carries a UTC clock in its text; the time shown is `resumes_at` in the viewer's zone. */
function systemText(d: { code: string; text: string }): string {
  if (d.code !== 'capacity.waiting') return d.text;
  const resumes = (d as { resumes_at?: unknown }).resumes_at;
  if (typeof resumes !== 'string' || Number.isNaN(new Date(resumes).getTime())) return d.text;
  return `Waiting for capacity; resumes at ${clockTime(resumes)}`;
}

function stringField(value: object, key: string): string | undefined {
  const field = (value as Record<string, unknown>)[key];
  return typeof field === 'string' ? field : undefined;
}

/**
 * The row of one subagent's own call (the subagent view's prompt, state and report), built in the
 * scope of whoever started it: the main agent, or the subagent a nested one runs in.
 */
export function subagentCall(
  events: readonly ThreadEventV1[],
  approvals: readonly ApprovalView[],
  options: TimelineOptions,
  id: string,
): SubagentRow | undefined {
  const own = events.find(
    (e) => (e.kind === 'tool.started' || e.kind === 'tool.completed') && e.data.call_id === id,
  );
  const scope = own?.parent;
  const scoped: TimelineOptions = { ...options };
  if (scope === undefined) delete scoped.scope;
  else scoped.scope = scope;
  return buildTimeline(events, EMPTY_DELTAS, approvals, scoped).rows.find(
    (r): r is SubagentRow => r.kind === 'subagent' && r.callId === id,
  );
}
