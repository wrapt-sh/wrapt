import type { Attachment, Decision, Effort, NewEvent, PermissionMode } from './events.ts';

// What keeps the person's own Claude setup out of a thread on their computer (ADR-0118, amendment 2026-12-20).
export type ClaudeScope = { config_root: string; instruction_excludes: string[]; skill_dirs: string[] };
export type StartCommand = {
  t: 'start'; agent: 'claude' | 'codex' | 'opencode'; session: string | null; resume: boolean;
  cwd: string; model: string; permission_mode: PermissionMode;
  // A loop run: no person is available, so nothing may wait for one (ADR-0052).
  unattended?: boolean;
  effort?: Effort; fast?: boolean;
  // OpenCode only (OS5c-2): run the server behind its terminal, not the chat; a random id of this opening.
  console?: string;
  // Openings of the console whose events threadd still holds, and those the core has.
  consoles?: { held: string[]; delivered: string[] };
  scope?: ClaudeScope;
};
export type SetModelCommand = { t: 'set_model'; model: string; effort?: Effort; fast?: boolean };
// `plan`: run this turn in plan mode (`plan_mode_v1`, Claude only, never a loop run).
export type SendCommand = { t: 'send'; text: string; attachments: Attachment[]; interrupt: boolean; plan?: boolean };
export type ApproveCommand = { t: 'approve'; approval_id: string; decision: Decision; message?: string };
export type Command = StartCommand | SendCommand | ApproveCommand | { t: 'interrupt' } | SetModelCommand |
  { t: 'set_permission_mode'; mode: PermissionMode } | { t: 'stop' };
export type DriverLine =
  { t: 'hello'; nonce: string; version: string; agent: null } |
  // `console`: the opening an event of OpenCode's terminal came from.
  { t: 'event'; event: NewEvent; console?: string } | { t: 'session'; session_id: string } |
  // OpenCode's terminal may start: its command and environment, which hold no secret of the account.
  { t: 'console'; argv: string[]; env: Record<string, string>; cwd: string } |
  // Every event of this opening has been sent.
  { t: 'console_closed'; console: string } |
  { t: 'limit'; signal: 'limit_hit' | 'window_report'; resets_at?: string; five_hour_pct?: number; weekly_pct?: number } |
  { t: 'state'; busy: boolean } | { t: 'error'; code: string; message: string } | { t: 'stopped' };

export interface Adapter {
  // Resolves after terminal output is emitted when this adapter cannot accept more turns.
  readonly terminalFailure?: Promise<void>;
  send(command: SendCommand): Promise<void>;
  interrupt(): Promise<void>;
  approve(command: ApproveCommand): Promise<void>;
  setPermissionMode(mode: PermissionMode): Promise<void>;
  setModel(command: SetModelCommand): Promise<void>;
  stop(): Promise<void>;
}

export const MAX_LINE_BYTES = 1024 * 1024;
const permissionMode = (value: unknown): value is PermissionMode => value === 'ask' || value === 'autonomous' || value === 'auto';
const effort = (value: unknown): value is Effort =>
  typeof value === 'string' && ['low', 'medium', 'high', 'xhigh', 'max'].includes(value);
const optional = (value: unknown, check: (value: unknown) => boolean) => value === undefined || check(value);
const isBoolean = (value: unknown) => typeof value === 'boolean';
// The name of a file in the thread's home, so nothing but a plain id.
const opening = (value: unknown): value is string => typeof value === 'string' && /^[0-9a-f-]{8,64}$/.test(value);
const openings = (value: unknown) => Array.isArray(value) && value.every(opening);
const object = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);
const strings = (value: unknown) => Array.isArray(value) && value.every(item => typeof item === 'string');
const claudeScope = (value: unknown) => object(value) && typeof value.config_root === 'string' && value.config_root.length > 0 &&
  strings(value.instruction_excludes) && strings(value.skill_dirs);

function validCommand(value: Record<string, unknown>): boolean {
  switch (value.t) {
    case 'start': return (value.agent === 'claude' || value.agent === 'codex' || value.agent === 'opencode') &&
      (value.session === null || typeof value.session === 'string') && typeof value.resume === 'boolean' &&
      (!value.resume || typeof value.session === 'string' && value.session.length > 0) &&
      typeof value.cwd === 'string' && value.cwd.length > 0 && typeof value.model === 'string' &&
      permissionMode(value.permission_mode) && (value.unattended === undefined || typeof value.unattended === 'boolean') &&
      (value.permission_mode !== 'auto' || value.agent === 'claude' && value.unattended !== true) &&
      optional(value.effort, effort) && optional(value.fast, isBoolean) && !(value.agent !== 'claude' && value.fast === true) &&
      optional(value.console, v => opening(v) && value.agent === 'opencode') &&
      optional(value.consoles, v => object(v) && openings(v.held) && openings(v.delivered)) &&
      optional(value.scope, claudeScope) && !(value.agent !== 'claude' && value.scope !== undefined);
    case 'set_model': return typeof value.model === 'string' && value.model.length > 0 &&
      optional(value.effort, effort) && optional(value.fast, isBoolean);
    case 'send': return typeof value.text === 'string' && typeof value.interrupt === 'boolean' &&
      optional(value.plan, isBoolean) &&
      Array.isArray(value.attachments) && value.attachments.every(attachment => object(attachment) &&
        typeof attachment.name === 'string' && (attachment.file_id === undefined || typeof attachment.file_id === 'string') &&
        (attachment.path === undefined || typeof attachment.path === 'string'));
    case 'approve': return typeof value.approval_id === 'string' && typeof value.decision === 'string' &&
      ['allow_once', 'allow_thread', 'deny'].includes(value.decision) &&
      (value.message === undefined || typeof value.message === 'string');
    case 'set_permission_mode': return permissionMode(value.mode);
    case 'interrupt': case 'stop': return true;
    default: return false;
  }
}

// Keep at most one bounded line; once oversized, discard bytes until its newline.
export class LineDecoder {
  private parts: Buffer[] = [];
  private bytes = 0;
  private discarding = false;
  private command: (command: Command) => void;
  private emit: (line: DriverLine) => void;

  constructor(command: (command: Command) => void, emit: (line: DriverLine) => void) {
    this.command = command;
    this.emit = emit;
  }

  push(chunk: Buffer): void {
    let start = 0;
    while (start < chunk.length) {
      const newline = chunk.indexOf(10, start);
      const end = newline === -1 ? chunk.length : newline;
      const length = end - start;
      if (!this.discarding && this.bytes + length > MAX_LINE_BYTES) {
        this.parts = [];
        this.bytes = 0;
        this.discarding = true;
        this.emit({ t: 'error', code: 'line_too_large', message: 'JSON line exceeds 1 MiB' });
      }
      if (!this.discarding && length > 0) {
        this.parts.push(chunk.subarray(start, end));
        this.bytes += length;
      }
      if (newline === -1) break;
      if (!this.discarding) this.parse(Buffer.concat(this.parts, this.bytes).toString('utf8'));
      this.parts = [];
      this.bytes = 0;
      this.discarding = false;
      start = end + 1;
    }
  }

  private parse(line: string): void {
    let value: unknown;
    try { value = JSON.parse(line); }
    catch {
      this.emit({ t: 'error', code: 'bad_line', message: 'Invalid JSON line' });
      return;
    }
    if (!object(value) || !validCommand(value)) {
      const known = object(value) && typeof value.t === 'string' &&
        ['start', 'send', 'interrupt', 'approve', 'set_permission_mode', 'set_model', 'stop'].includes(value.t);
      this.emit({ t: 'error', code: known ? 'bad_command' : 'unknown_command', message: 'Invalid or unknown driver command' });
      return;
    }
    this.command(value as Command);
  }
}

export function encodeLine(line: DriverLine): string {
  const json = JSON.stringify(line);
  if (Buffer.byteLength(json) > MAX_LINE_BYTES) {
    return JSON.stringify({ t: 'error', code: 'line_too_large', message: 'Driver output exceeds 1 MiB' }) + '\n';
  }
  return json + '\n';
}
