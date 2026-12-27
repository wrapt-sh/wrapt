import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { TurnEvents, workspacePath } from './events.ts';
import type { Emit, PermissionMode, ToolInfo } from './events.ts';
import type { Adapter, ApproveCommand, SendCommand, SetModelCommand, StartCommand } from './protocol.ts';
import { fileAttachments, images, promptText } from './attachments.ts';
import { AcpError, NOT_STARTED, spawnAcp } from './acp.ts';
import type { AcpConnect, AcpPeer } from './acp.ts';
import { AgentUnavailableError } from './claude-sdk.ts';
import { errorMessage } from './log.ts';
import { shellWithoutKeys, VENDOR_KEYS } from './opencode-shell.ts';
import { LIMIT, modelChangedText, openCodeTool } from './opencode-tools.ts';

// OpenCode over its Agent Client Protocol server, `opencode acp` (ADR-0118 decision 6, OS5c-1).
// OpenCode 2.4.6 was spiked on 2026-12-08: the session id is known at `session/new`, `session/load` resumes in a new process,
// the model and effort are `session/set_config_option`s, the Wrapt MCP server is passed per session.
// Full access only (PRD-04 THR-FR-30): a permission request is allowed at once, as Codex runs.

export const OPENCODE_UNAVAILABLE = 'opencode is not installed on this machine (install OpenCode, or rebuild the thread image)';
export const SESSION_RESTARTED = "The earlier OpenCode conversation could not be restored on this machine; OpenCode starts a new conversation. The thread's history above is kept.";

/** What the agent's process gets besides the driver's own environment. */
export const OPENCODE_ENV: Readonly<Record<string, string>> = {
  // Pinned with the image or the host toolchain: never update itself.
  OPENCODE_DISABLE_AUTOUPDATE: '1',
  // The bundled model catalog: no request to models.dev, a third party.
  OPENCODE_DISABLE_MODELS_FETCH: '1',
  // No free models of OpenCode's own hosted service (a vendor Wrapt does not use).
  OPENCODE_DISABLE_FREE_MODELS: '1',
  // No "project" configuration: OpenCode collects `.opencode`, `.claude`, `.agents` and `opencode.json`
  // (skills, agents, commands, plugins, MCP servers) from the working folder and every folder above
  // it, also past a git root. On the host runner the person's own home is one of them. Wrapt's skills
  // are in the thread's home, and a repository is below the working folder: its AGENTS.md still
  // reaches the model when OpenCode reads a file there (checked with 2.4.6 and 2.2.7).
  OPENCODE_CONFIG_PROJECT_DISABLE: '1',
};

/**
 * OpenCode's environment: the driver's, with only the account's own provider. OpenCode 2.4.6 adds
 * every provider whose key variable it finds (one an agent's tool or plugin credential set, say), and
 * would use that key for a model of it. `enabled_providers` keeps every other provider out; another
 * vendor's key Wrapt delivers is also removed, so no other configuration can enable that vendor
 * again. Sessions are never shared to opencode.ai. Its commands run in `shellWithoutKeys`. `config` adds
 * to the inline configuration.
 */
export function openCodeEnvironment(model: string, base: NodeJS.ProcessEnv = process.env, config: Json = {}): NodeJS.ProcessEnv {
  const provider = modelVendor(model);
  const env: NodeJS.ProcessEnv = { ...base, ...OPENCODE_ENV };
  for (const [vendor, key] of Object.entries(VENDOR_KEYS)) if (vendor !== provider) delete env[key];
  env.OPENCODE_CONFIG_CONTENT = JSON.stringify({ share: 'disabled', enabled_providers: provider ? [provider] : [],
    shell: shellWithoutKeys(base), ...config });
  return env;
}

/** The part of a model's name before the slash: OpenCode's provider (`anthropic/claude-opus-5-5`). */
export function modelVendor(model: string): string {
  const slash = model.indexOf('/');
  return slash > 0 ? model.slice(0, slash) : '';
}

export const openCodeBinary = (): string => process.env.WRAPT_OPENCODE_BINARY || '/usr/local/bin/opencode';

// OpenCode's effort value for "the model's own default" (the ACP `effort` option's `default`).
const DEFAULT_EFFORT = 'default';

type Json = Record<string, unknown>;
type Tool = { id: string; name: string; kind: string; input: Json; locations: string[]; started: boolean; done: boolean };

const object = (value: unknown): Json => value !== null && typeof value === 'object' && !Array.isArray(value) ? value as Json : {};
const text = (value: unknown): string | undefined => typeof value === 'string' ? value : undefined;

/** Starts `opencode acp`, opens or loads the session and applies the model; the adapter is ready to send. */
export async function createOpenCodeAdapter(start: StartCommand, emit: Emit, connect: AcpConnect = spawnAcp): Promise<Adapter> {
  const adapter = new OpenCodeAdapter(start, emit, connect);
  try { await adapter.open(); }
  catch (error) {
    await adapter.discard();
    if (error instanceof AcpError && error.code === NOT_STARTED) throw new AgentUnavailableError(OPENCODE_UNAVAILABLE);
    throw error;
  }
  return adapter;
}

class OpenCodeAdapter implements Adapter {
  readonly terminalFailure: Promise<void>;
  private start: StartCommand;
  private emit: Emit;
  private events: TurnEvents;
  private peer: AcpPeer;
  private sessionId = '';
  private model: string;
  private effort: string | undefined;
  private change: SetModelCommand | undefined;
  private mode: PermissionMode;
  private ready = false;
  private replaying = false;
  private stopped = false;
  private active = false;
  private cancelling = false;
  private pending: SendCommand[] = [];
  // The turn's state.
  private message: { id: string; text: string } | undefined;
  private thought = '';
  private tools = new Map<string, Tool>();
  private usage: { used: number; window?: number } | undefined;

  constructor(start: StartCommand, emit: Emit, connect: AcpConnect) {
    if (start.resume && !start.session) throw new Error('OpenCode resume requires a session');
    this.start = start;
    this.emit = emit;
    this.events = new TurnEvents(emit);
    this.mode = start.permission_mode;
    this.model = start.model;
    this.effort = start.effort;
    this.peer = connect({
      command: openCodeBinary(),
      args: ['acp'], cwd: start.cwd, env: openCodeEnvironment(start.model),
    });
    this.peer.onNotification((method, params) => { if (method === 'session/update') this.update(params); });
    this.peer.onRequest((method, params) => this.request(method, params));
    this.terminalFailure = this.peer.closed.then(reason => {
      if (this.stopped || !this.ready) return;
      this.stopped = true;
      this.pending = [];
      this.flush();
      this.events.complete('failed', 'OpenCode ended unexpectedly');
      this.emit({ t: 'error', code: 'agent_exited', message: `OpenCode ended (${reason})` });
    });
  }

  async open(): Promise<void> {
    await this.peer.request('initialize', {
      protocolVersion: 1,
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
      clientInfo: { name: 'wrapt-agent-driver', version: '0.0.0' },
    });
    const mcpServers = this.mcpServers();
    let restarted = false;
    if (this.start.resume && this.start.session) {
      // The replayed history is already the thread's: dropped until the load returns.
      this.replaying = true;
      try {
        await this.peer.request('session/load', { sessionId: this.start.session, cwd: this.start.cwd, mcpServers });
        this.sessionId = this.start.session;
      } catch (error) {
        if (error instanceof AcpError && error.code === NOT_STARTED) throw error;
        restarted = true;
      } finally { this.replaying = false; }
    }
    if (!this.sessionId) {
      const created = object(await this.peer.request('session/new', { cwd: this.start.cwd, mcpServers }));
      const id = text(created.sessionId);
      if (!id) throw new Error('OpenCode did not name its session');
      this.sessionId = id;
    }
    this.emit({ t: 'session', session_id: this.sessionId });
    if (!this.start.resume || restarted) {
      this.events.event('system', { code: 'session.started', session_id: this.sessionId, text: 'OpenCode session started' });
    }
    if (restarted) this.events.event('system', { code: 'session.restarted', text: SESSION_RESTARTED });
    await this.applyModel(this.model, this.effort, false);
    this.ready = true;
    if (this.mode !== 'autonomous') this.unsupportedMode();
  }

  /** Ends the process of an adapter that never became ready. */
  async discard(): Promise<void> {
    this.stopped = true;
    await this.peer.close().catch(() => {});
  }

  // Only the Wrapt server, through threadd's loopback forwarder, which adds the bearer: the agent
  // never holds the Wrapt token (ADR-0012, ADR-0057).
  private mcpServers(): unknown[] {
    if (!process.env.WRAPT_MCP_URL) return [];
    const url = process.env.WRAPT_MCP_LOCAL_URL || 'http://127.0.0.1:874/mcp';
    return [{ type: 'http', name: 'wrapt', url, headers: [] }];
  }

  // `model` and `effort` are the whole snapshot (ADR-0052 amendment 2026-12-04): no effort means the
  // model's default, which is OpenCode's `default` variant, never the level set before.
  // Each step is recorded as it lands, so a refusal reports the settings really in force (M1).
  private async applyModel(model: string, effort: string | undefined, announce: boolean): Promise<void> {
    try {
      await this.peer.request('session/set_config_option', { sessionId: this.sessionId, configId: 'model', value: model });
      this.model = model;
      await this.peer.request('session/set_config_option', { sessionId: this.sessionId, configId: 'effort', value: effort ?? DEFAULT_EFFORT });
      this.effort = effort;
      if (announce) {
        this.events.event('system', { code: 'model.changed', model, ...(effort ? { effort } : {}), text: modelChangedText(model, effort) });
      }
    } catch (error) {
      if (error instanceof AcpError && error.code === NOT_STARTED) throw error;
      // The core shows what this event names as the settings in force (as Claude's adapter does).
      this.events.event('system', { code: 'model.refused', model: this.model, ...(this.effort ? { effort: this.effort } : {}),
        fast: false, text: `OpenCode did not take ${model}${effort ? ` at effort ${effort}` : ''}: ${errorMessage(error)}; ${this.model} stays on.` });
    }
  }

  async send(command: SendCommand): Promise<void> {
    if (this.stopped) {
      this.emit({ t: 'error', code: 'agent_stopped', message: 'OpenCode driver is stopped' });
      return;
    }
    if (command.plan) {
      this.emit({ t: 'error', code: 'unsupported', message: 'OpenCode cannot plan first' });
      return;
    }
    if (this.mode !== 'autonomous') { this.unsupportedMode(); return; }
    if (command.interrupt && this.active) await this.interrupt();
    this.pending.push(command);
    this.nextTurn();
  }

  private nextTurn(): void {
    if (this.stopped || this.active) return;
    const command = this.pending.shift();
    if (!command) return;
    this.active = true;
    this.cancelling = false;
    this.message = undefined;
    this.thought = '';
    this.tools.clear();
    this.usage = undefined;
    this.events.begin(command);
    void this.run(command);
  }

  private async run(command: SendCommand): Promise<void> {
    try {
      // A model change waits for the turn boundary, never mid-turn.
      const change = this.change;
      if (change) {
        this.change = undefined;
        await this.applyModel(change.model, change.effort, true);
      }
      const result = object(await this.peer.request('session/prompt', { sessionId: this.sessionId, prompt: this.prompt(command) }));
      if (this.stopped) return;
      this.flush();
      if (this.usage) this.events.event('context.report', this.usage);
      const usage = object(result.usage);
      const count = (key: string) => typeof usage[key] === 'number' ? usage[key] as number : 0;
      if (Object.keys(usage).length > 0) {
        this.events.event('usage', { model: this.model, input: count('inputTokens'), cache_read: count('cachedReadTokens'),
          cache_write: count('cachedWriteTokens'), output: count('outputTokens') });
      }
      const stop = text(result.stopReason);
      if (stop === 'cancelled' || this.cancelling) this.events.complete('interrupted');
      else if (stop === 'refusal') this.events.complete('failed', 'The model refused the request');
      else this.events.complete('done');
    } catch (error) {
      if (this.stopped) return;
      this.flush();
      const message = errorMessage(error) + (error instanceof AcpError ? detail(error.data) : '');
      if (this.cancelling) this.events.complete('interrupted');
      else {
        if (LIMIT.test(message)) this.emit({ t: 'limit', signal: 'limit_hit' });
        this.events.complete('failed', message);
      }
    } finally {
      this.active = false;
      this.nextTurn();
    }
  }

  // The text, with the attached files' paths listed; each image also goes as an image block.
  private prompt(command: SendCommand): unknown[] {
    const files = fileAttachments(command.attachments);
    const blocks: unknown[] = [{ type: 'text', text: promptText(command.text, files) }];
    for (const image of images(files)) {
      try { blocks.push({ type: 'image', mimeType: image.mediaType, data: readFileSync(image.path).toString('base64') }); }
      catch { /* listed by path only */ }
    }
    return blocks;
  }

  // ---- session/update --------------------------------------------------------------------------
  private update(params: unknown): void {
    const p = object(params);
    if (this.replaying || this.stopped || !this.active || p.sessionId !== this.sessionId) return;
    const update = object(p.update);
    switch (update.sessionUpdate) {
      case 'agent_message_chunk': {
        const chunk = text(object(update.content).text);
        if (!chunk) return;
        this.flushThought();
        const id = text(update.messageId);
        if (this.message && id && id !== this.message.id) this.flushMessage();
        this.message ??= { id: id ?? `msg_${randomUUID()}`, text: '' };
        this.message.text += chunk;
        this.events.event('message.agent.delta', { msg_id: this.message.id, text: chunk });
        return;
      }
      case 'agent_thought_chunk': {
        const chunk = text(object(update.content).text);
        if (chunk) this.thought += chunk;
        return;
      }
      case 'tool_call': case 'tool_call_update':
        this.flush();
        this.tool(update);
        return;
      case 'plan': {
        this.flush();
        const entries = Array.isArray(update.entries) ? update.entries : [];
        this.events.event('plan.updated', { items: entries.map(entry => {
          const e = object(entry);
          const status = e.status === 'in_progress' || e.status === 'completed' ? e.status : 'pending';
          return { text: text(e.content) ?? '', status };
        }) });
        return;
      }
      case 'usage_update':
        if (typeof update.used === 'number') {
          this.usage = { used: update.used, ...(typeof update.size === 'number' ? { window: update.size } : {}) };
        }
        return;
      default:
        return;
    }
  }

  private tool(update: Json): void {
    const id = text(update.toolCallId);
    if (!id) return;
    let tool = this.tools.get(id);
    if (!tool) {
      tool = { id, name: '', kind: 'other', input: {}, locations: [], started: false, done: false };
      this.tools.set(id, tool);
    }
    tool.name = text(update.name) ?? (tool.name || text(update.title) || 'tool');
    if (text(update.kind)) tool.kind = update.kind as string;
    tool.input = { ...tool.input, ...object(update.rawInput) };
    if (Array.isArray(update.locations)) {
      for (const location of update.locations) {
        const path = text(object(location).path);
        if (path && !tool.locations.includes(path)) tool.locations.push(path);
      }
    }
    const status = text(update.status);
    if (!tool.started && (status === 'in_progress' || status === 'completed' || status === 'failed')) {
      tool.started = true;
      const { cwd: _cwd, ...input } = tool.input;
      this.events.event('tool.started', { call_id: id, ...this.info(tool), input });
    }
    if (!tool.done && (status === 'completed' || status === 'failed')) {
      tool.done = true;
      const info = this.info(tool);
      const content = Array.isArray(update.content) ? update.content.map(object) : [];
      const output = content.map(c => text(object(c.content).text)).filter((t): t is string => t !== undefined).join('\n');
      const exit = object(object(update.rawOutput).metadata).exit;
      const failed = status === 'failed' || (typeof exit === 'number' && exit !== 0);
      this.events.event('tool.completed', { call_id: id, status: failed ? 'error' : 'ok', family: info.family, name: info.name,
        ...(output ? { output } : {}), ...(typeof exit === 'number' ? { exit_code: exit } : {}) });
      if (!failed) this.files(tool, content);
    }
  }

  private info(tool: Tool): ToolInfo { return openCodeTool(tool.name, tool.input, tool.kind); }

  // A change OpenCode reports as a diff, else the places an edit tool names.
  private files(tool: Tool, content: Json[]): void {
    const seen = new Set<string>();
    const changed = (path: string, change: 'created' | 'modified' | 'deleted') => {
      const relative = workspacePath(this.start.cwd, path);
      if (seen.has(relative)) return;
      seen.add(relative);
      this.events.event('file.changed', { path: relative, change });
    };
    for (const c of content) {
      if (c.type !== 'diff' || !text(c.path)) continue;
      changed(c.path as string, c.oldText === null || c.oldText === undefined ? 'created' : 'modified');
    }
    if (seen.size > 0 || this.info(tool).family !== 'edit') return;
    for (const path of tool.locations) changed(path, tool.kind === 'delete' ? 'deleted' : 'modified');
  }

  private flush(): void { this.flushThought(); this.flushMessage(); }

  private flushThought(): void {
    if (this.thought.trim()) this.events.event('reasoning', { summary: this.thought });
    this.thought = '';
  }

  private flushMessage(): void {
    if (this.message && this.message.text) this.events.event('message.agent', { msg_id: this.message.id, text: this.message.text });
    this.message = undefined;
  }

  // ---- requests from OpenCode ------------------------------------------------------------------
  private async request(method: string, params: unknown): Promise<unknown> {
    if (method !== 'session/request_permission') throw new AcpError(-32601, `Method not found: ${method}`);
    const options = Array.isArray(object(params).options) ? object(params).options as unknown[] : [];
    if (this.stopped) return { outcome: { outcome: 'cancelled' } };
    // Full access: the machine is the sandbox (PRD-04 THR-FR-30), so every ask is allowed once.
    const pick = (kind: string) => options.map(object).find(o => o.kind === kind && text(o.optionId));
    const option = pick('allow_once') ?? pick('allow_always');
    return option ? { outcome: { outcome: 'selected', optionId: option.optionId } } : { outcome: { outcome: 'cancelled' } };
  }

  // ---- commands ----------------------------------------------------------------------------------
  async interrupt(): Promise<void> {
    if (!this.active || this.stopped) return;
    this.cancelling = true;
    this.peer.notify('session/cancel', { sessionId: this.sessionId });
  }

  private unsupportedMode(): void {
    this.emit({ t: 'error', code: 'unsupported', message: 'OpenCode runs with full access only' });
  }

  async setModel(command: SetModelCommand): Promise<void> {
    if (command.fast === true) {
      this.emit({ t: 'error', code: 'unsupported', message: 'OpenCode has no fast mode' });
      return;
    }
    // Applied at the next turn boundary, never mid-turn. Each command is the whole snapshot, so a later
    // one replaces a waiting one: merged, an effort the later one leaves out would survive.
    this.change = command;
  }

  async setPermissionMode(mode: PermissionMode): Promise<void> {
    if (mode !== 'autonomous') this.unsupportedMode();
    else this.mode = 'autonomous';
  }

  async approve(_command: ApproveCommand): Promise<void> {
    this.emit({ t: 'error', code: 'unsupported', message: 'OpenCode does not support approvals' });
  }

  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    this.pending = [];
    if (this.active) this.peer.notify('session/cancel', { sessionId: this.sessionId });
    this.flush();
    this.events.complete('interrupted');
    await this.peer.close().catch(() => {});
    this.emit({ t: 'stopped' });
  }
}

// The error's data says more than its message when OpenCode adds it (a provider's refusal).
function detail(data: unknown): string {
  const message = text(object(data).message) ?? text(data);
  return message ? `: ${message}` : '';
}
