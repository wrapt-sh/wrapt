import { randomUUID } from 'node:crypto';
import { isAbsolute, relative } from 'node:path';
import type { DriverLine, SendCommand } from './protocol.ts';

export type ToolFamily = 'shell' | 'edit' | 'read' | 'search' | 'mcp' | 'web' | 'subagent' | 'other';
export type ToolInfo = { family: ToolFamily; name: string; server?: string; module?: string };
export type PermissionMode = 'autonomous' | 'ask' | 'auto';
export type Effort = 'low' | 'medium' | 'high' | 'xhigh' | 'max';
export type Decision = 'allow_once' | 'allow_thread' | 'deny';
export type TurnStatus = 'done' | 'interrupted' | 'failed';
// A file carries `path`, its absolute place in the workspace (set by threadd); a ref is `{ name }`.
export type Attachment = { name: string; file_id?: string; path?: string };
export type PlanItem = { text: string; status: 'pending' | 'in_progress' | 'completed' };

// The driver-facing subset of wrapt-threads-api events/v1.rs (no v/thread/seq).
export type EventData = {
  'turn.started': { by?: string };
  'turn.completed': { status: TurnStatus; error?: string };
  'message.user': { text: string; attachments: Attachment[]; by?: string };
  'message.agent.delta': { msg_id: string; text: string };
  'message.agent': { msg_id: string; text: string };
  reasoning: { summary?: string };
  'tool.started': ToolInfo & { call_id: string; input: unknown };
  'tool.completed': { call_id: string; status: 'ok' | 'error' | 'denied'; summary?: string;
    exit_code?: number; output?: string; family?: ToolFamily; name?: string };
  'tool.output.delta': { call_id: string; chunk: string };
  'file.changed': { path: string; change: 'created' | 'modified' | 'deleted' | 'renamed';
    additions?: number; deletions?: number; diff?: string };
  'plan.updated': { items: PlanItem[] };
  'approval.requested': { approval_id: string; call_id?: string; kind: 'tool' | 'question' | 'plan'; details: unknown };
  'approval.resolved': { approval_id: string; decision: Decision; message?: string };
  /** TC10: the context in use after the turn's last main-loop call; the core keeps only the latest. */
  'context.report': { used: number; window?: number };
  usage: { model: string; input: number; cache_read: number; cache_write: number; output: number };
  system: { code: string; text: string; [key: string]: unknown };
};
export type EventKind = keyof EventData;
export type NewEvent<K extends EventKind = EventKind> = {
  [P in K]: { event_id: string; at: string; turn: string | null; origin: 'chat' | 'console'; kind: P; data: EventData[P]; parent?: string }
}[K];
export type Emit = (line: DriverLine) => void;

export const MAX_FIELD_BYTES = 256 * 1024;
export const TRUNCATED = '\n…[truncated]';

export function truncate(text: string): string {
  if (Buffer.byteLength(text) <= MAX_FIELD_BYTES) return text;
  const bytes = Buffer.from(text);
  let end = MAX_FIELD_BYTES - Buffer.byteLength(TRUNCATED);
  // Do not leave a partial UTF-8 code point before the marker.
  while ((bytes[end]! & 0xc0) === 0x80) end--;
  return bytes.subarray(0, end).toString('utf8') + TRUNCATED;
}

function bounded(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(bounded);
  if (value !== null && typeof value === 'object') {
    return Object.fromEntries(Object.entries(value).map(([key, child]) => [key,
      (key === 'output' || key === 'diff' || key === 'plan_md') && typeof child === 'string' ? truncate(child) : bounded(child)]));
  }
  return value;
}

/** `parent` is the tool-use id of the subagent that produced the event; main-agent events have no such key. */
export function makeEvent<K extends EventKind>(kind: K, data: EventData[K], turn: string | null, parent?: string): NewEvent<K> {
  return { event_id: randomUUID(), at: new Date().toISOString(), turn, origin: 'chat', kind,
    data: bounded(data) as EventData[K], ...(typeof parent === 'string' && parent !== '' ? { parent } : {}) } as NewEvent<K>;
}

/** An event of the console, with the id and the time of what it was read from (`opencode-history.ts`). */
export function consoleEvent<K extends EventKind>(id: string, at: number, turn: string | null, kind: K, data: EventData[K]): NewEvent {
  return { event_id: id, at: new Date(at).toISOString(), turn, origin: 'console', kind, data: bounded(data) as EventData[K] } as NewEvent;
}

export class TurnEvents {
  turn: string | null = null;
  private emit: Emit;

  constructor(emit: Emit) { this.emit = emit; }

  event<K extends EventKind>(kind: K, data: EventData[K], parent?: string): void {
    this.emit({ t: 'event', event: makeEvent(kind, data, this.turn, parent) as NewEvent });
  }

  /** Opens a turn. The input is not echoed as `message.user`: the core stored it when it was posted. */
  begin(_command: SendCommand): void {
    this.turn = `tu_${randomUUID()}`;
    this.emit({ t: 'state', busy: true });
    this.event('turn.started', {});
  }

  complete(status: TurnStatus, error?: string): void {
    if (this.turn === null) return;
    this.event('turn.completed', { status, ...(error === undefined ? {} : { error }) });
    this.turn = null;
    this.emit({ t: 'state', busy: false });
  }
}

export function mcpInfo(server: string, tool: string): { server: string; module?: string } {
  const wrapt = ['wrapt', 'harness', 'plugin_wrapt_wrapt', 'plugin:wrapt:wrapt'].includes(server);
  return { server, ...(wrapt ? { module: tool.split(/[._]/)[0] } : {}) };
}

export function claudeTool(name: string): ToolInfo {
  const mcp = /^mcp__(.+?)__(.+)$/.exec(name);
  if (mcp) return { family: 'mcp', name, ...mcpInfo(mcp[1]!, mcp[2]!) };
  const families: Record<string, ToolFamily> = {
    Bash: 'shell', Edit: 'edit', Write: 'edit', MultiEdit: 'edit', NotebookEdit: 'edit',
    Read: 'read', Glob: 'read', LS: 'read', Grep: 'search', WebSearch: 'web', WebFetch: 'web',
    Task: 'subagent', Agent: 'subagent',
  };
  return { family: Object.hasOwn(families, name) ? families[name]! : 'other', name };
}

export function workspacePath(cwd: string, path: string): string {
  return isAbsolute(path) ? relative(cwd, path) : path;
}
