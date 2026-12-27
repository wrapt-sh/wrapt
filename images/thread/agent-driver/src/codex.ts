import type { CodexOptions, Input, RunStreamedResult, ThreadEvent, ThreadItem,
  ThreadOptions, TurnOptions } from '@openai/codex-sdk';
import { mcpInfo, TurnEvents, workspacePath } from './events.ts';
import type { Emit, PermissionMode, ToolInfo } from './events.ts';
import type { Adapter, ApproveCommand, SendCommand, SetModelCommand, StartCommand } from './protocol.ts';
import { fileAttachments, images, promptText } from './attachments.ts';
import { errorMessage } from './log.ts';

type CodexThread = { runStreamed(input: Input, options?: TurnOptions): Promise<RunStreamedResult> };
type CodexClient = {
  startThread(options?: ThreadOptions): CodexThread;
  resumeThread(id: string, options?: ThreadOptions): CodexThread;
};
export type CodexFactory = (options: CodexOptions) => CodexClient;

export function createCodexAdapter(start: StartCommand, emit: Emit, factory: CodexFactory): Adapter {
  return new CodexAdapter(start, emit, factory);
}

class CodexAdapter implements Adapter {
  private start: StartCommand;
  private emit: Emit;
  private events: TurnEvents;
  private client: CodexClient;
  private thread: CodexThread | undefined;
  private options: ThreadOptions;
  private sessionId: string | undefined;
  private change: SetModelCommand | undefined;
  private mode: PermissionMode;
  private stopped = false;
  private active = false;
  private pending: SendCommand[] = [];
  private controller: AbortController | undefined;
  private tools = new Set<string>();
  private completedTools = new Set<string>();
  private outputs = new Map<string, string>();
  private texts = new Map<string, string>();
  private summaries = new Map<string, string>();

  constructor(start: StartCommand, emit: Emit, factory: CodexFactory) {
    if (start.resume && !start.session) throw new Error('Codex resume requires a session');
    this.start = start;
    this.emit = emit;
    this.events = new TurnEvents(emit);
    this.mode = start.permission_mode;
    this.client = factory({ codexPathOverride: process.env.WRAPT_CODEX_BINARY || '/usr/local/bin/codex', env: process.env as Record<string, string>,
      // The workspace is the project root. Codex otherwise looks for a `.git` above it, and on the host
      // runner finds a person's home that is kept in git: its AGENTS.md, `.agents/skills` and
      // `.codex/config.toml` (MCP servers too) would become the thread's.
      config: { project_root_markers: [] } });
    this.options = { workingDirectory: start.cwd, skipGitRepoCheck: true,
      model: start.model, sandboxMode: 'danger-full-access', approvalPolicy: 'never',
      ...(start.effort ? { modelReasoningEffort: start.effort } : {}),
    };
    if (start.resume) {
      this.sessionId = start.session!;
      this.thread = this.client.resumeThread(this.sessionId, this.options);
    }
    if (this.mode === 'ask') this.unsupportedMode();
  }

  async send(command: SendCommand): Promise<void> {
    if (this.stopped) {
      this.emit({ t: 'error', code: 'agent_stopped', message: 'Codex driver is stopped' });
      return;
    }
    if (command.plan) {
      this.emit({ t: 'error', code: 'unsupported', message: 'Codex cannot plan first' });
      return;
    }
    if (this.mode === 'ask') { this.unsupportedMode(); return; }
    if (command.interrupt && this.active) await this.interrupt();
    this.pending.push(command);
    this.nextTurn();
  }

  private nextTurn(): void {
    if (this.stopped || this.active) return;
    const command = this.pending.shift();
    if (!command) return;
    this.applyChange();
    this.active = true;
    this.tools.clear();
    this.completedTools.clear();
    this.outputs.clear();
    this.texts.clear();
    this.summaries.clear();
    this.controller = new AbortController();
    this.events.begin(command);
    void this.run(this.input(command), this.controller.signal);
  }

  // The plain string, as ever, unless the message carries files: then the text lists their paths
  // and each image is also passed as a local_image input.
  private input(command: SendCommand): Input {
    const files = fileAttachments(command.attachments);
    if (files.length === 0) return command.text;
    const text = promptText(command.text, files);
    const pictures = images(files);
    return pictures.length === 0 ? text
      : [{ type: 'text', text }, ...pictures.map(image => ({ type: 'local_image' as const, path: image.path }))];
  }

  private async run(input: Input, signal: AbortSignal): Promise<void> {
    let terminal = false;
    let streamError: string | undefined;
    try {
      // Before any turn there is no thread: the first one starts with the options as they stand now.
      this.thread ??= this.client.startThread(this.options);
      const result = await this.thread.runStreamed(input, { signal });
      for await (const event of result.events) {
        if (this.stopped || terminal) break;
        if (signal.aborted) break;
        switch (event.type) {
          case 'thread.started': {
            // Every run reports its session, resumed ones included: the note is only for a new one.
            const fresh = event.thread_id !== this.sessionId;
            this.sessionId = event.thread_id;
            this.emit({ t: 'session', session_id: event.thread_id });
            if (fresh) this.events.event('system', { code: 'session.started', session_id: event.thread_id, text: 'Codex session started' });
            break;
          }
          case 'turn.started':
            // begin() already opened exactly one turn when its input was sent.
            break;
          case 'turn.completed':
            // TC10: no context.report; this SDK has only the turn's totals over all its requests and no window.
            this.events.event('usage', { model: this.options.model ?? this.start.model, input: event.usage.input_tokens,
              cache_read: event.usage.cached_input_tokens, cache_write: event.usage.cache_write_input_tokens,
              output: event.usage.output_tokens });
            this.events.complete('done');
            terminal = true;
            break;
          case 'turn.failed':
            this.limit(event.error.message);
            this.events.complete('failed', event.error.message);
            terminal = true;
            break;
          case 'error':
            streamError = event.message;
            this.events.event('system', { code: 'agent.error', text: event.message });
            break;
          case 'item.started': case 'item.updated': case 'item.completed':
            this.item(event);
            break;
        }
      }
      if (!this.stopped && !terminal) {
        const error = streamError ?? 'Codex stream ended before turn completed';
        if (!signal.aborted) this.limit(error);
        this.events.complete(signal.aborted ? 'interrupted' : 'failed', signal.aborted ? undefined : error);
      }
    } catch (error) {
      if (!this.stopped && !terminal) {
        const message = errorMessage(error);
        if (!signal.aborted) this.limit(message);
        this.events.complete(signal.aborted ? 'interrupted' : 'failed', signal.aborted ? undefined : message);
      }
    } finally {
      this.active = false;
      this.controller = undefined;
      this.nextTurn();
    }
  }

  private item(event: Extract<ThreadEvent, { item: ThreadItem }>): void {
    const item = event.item;
    switch (item.type) {
      case 'agent_message': {
        const previous = this.texts.get(item.id) ?? '';
        if (event.type === 'item.updated') {
          const text = addedText(previous, item.text);
          if (text) this.events.event('message.agent.delta', { msg_id: item.id, text });
        }
        this.texts.set(item.id, item.text);
        if (event.type === 'item.completed') this.events.event('message.agent', { msg_id: item.id, text: item.text });
        break;
      }
      case 'reasoning':
        if (this.summaries.get(item.id) !== item.text) {
          this.events.event('reasoning', { summary: item.text });
          this.summaries.set(item.id, item.text);
        }
        break;
      case 'command_execution': case 'mcp_tool_call': case 'web_search': {
        const info: ToolInfo = item.type === 'command_execution'
          ? { family: 'shell', name: 'command_execution' }
          : item.type === 'mcp_tool_call'
            ? { family: 'mcp', name: item.tool, ...mcpInfo(item.server, item.tool) }
            : { family: 'web', name: 'web_search' };
        if (!this.tools.has(item.id)) {
          const input = item.type === 'command_execution' ? { command: item.command }
            : item.type === 'mcp_tool_call' ? item.arguments : { query: item.query };
          this.events.event('tool.started', { call_id: item.id, ...info, input });
          this.tools.add(item.id);
        }
        if (item.type === 'command_execution') {
          const previous = this.outputs.get(item.id) ?? '';
          if (event.type === 'item.updated') {
            const chunk = addedText(previous, item.aggregated_output);
            if (chunk) this.events.event('tool.output.delta', { call_id: item.id, chunk });
          }
          this.outputs.set(item.id, item.aggregated_output);
        }
        if (event.type === 'item.completed' && !this.completedTools.has(item.id)) {
          const failed = item.type !== 'web_search' && (item.status === 'failed' ||
            item.type === 'command_execution' && item.exit_code !== undefined && item.exit_code !== 0);
          const output = item.type === 'command_execution' ? item.aggregated_output
            : item.type === 'mcp_tool_call' ? item.error?.message ?? (item.result === undefined ? undefined : JSON.stringify(item.result)) : undefined;
          this.events.event('tool.completed', { call_id: item.id, status: failed ? 'error' : 'ok',
            family: info.family, name: info.name, ...(output === undefined ? {} : { output }),
            ...(item.type === 'command_execution' && item.exit_code !== undefined ? { exit_code: item.exit_code } : {}),
          });
          this.completedTools.add(item.id);
        }
        break;
      }
      case 'file_change':
        if (event.type === 'item.completed' && item.status === 'completed') {
          for (const change of item.changes) {
            this.events.event('file.changed', { path: workspacePath(this.start.cwd, change.path),
              change: change.kind === 'add' ? 'created' : change.kind === 'delete' ? 'deleted' : 'modified' });
          }
        }
        break;
      case 'todo_list':
        this.events.event('plan.updated', { items: item.items.map(todo => ({
          text: todo.text, status: todo.completed ? 'completed' : 'pending',
        })) });
        break;
      case 'error':
        this.events.event('system', { code: 'agent.error', text: item.message });
        break;
    }
  }

  private limit(message: string): void {
    if (/usage limit|rate limit/i.test(message)) this.emit({ t: 'limit', signal: 'limit_hit' });
  }

  async interrupt(): Promise<void> { this.controller?.abort(); }

  private unsupportedMode(): void {
    this.emit({ t: 'error', code: 'unsupported', message: 'Codex runs autonomous only' });
  }

  async setModel(command: SetModelCommand): Promise<void> {
    if (command.fast === true) {
      this.emit({ t: 'error', code: 'unsupported', message: 'Codex has no fast mode' });
      return;
    }
    // Applied at the next turn boundary, never mid-turn. `set_model` carries the settings after the change, not a
    // delta, so a later one replaces an earlier pending one (a missing effort is the model's default, OS5b-1).
    this.change = command;
  }

  // Codex reads its options per `codex exec`, so a change is a resumed thread with replaced options.
  private applyChange(): void {
    const change = this.change;
    if (!change) return;
    this.change = undefined;
    // Without an effort the thread goes back to the model's default: the option is left out, not kept.
    const { modelReasoningEffort: _earlier, ...rest } = this.options;
    this.options = { ...rest, model: change.model, ...(change.effort ? { modelReasoningEffort: change.effort } : {}) };
    if (this.sessionId !== undefined) this.thread = this.client.resumeThread(this.sessionId, this.options);
    else this.thread = undefined;
    this.events.event('system', { code: 'model.changed', text: `From the next message: ${change.model}` +
      `${change.effort ? `, effort ${change.effort}` : ''}` });
  }

  async setPermissionMode(mode: PermissionMode): Promise<void> {
    if (mode !== 'autonomous') this.unsupportedMode();
    else this.mode = 'autonomous';
  }

  async approve(_command: ApproveCommand): Promise<void> {
    this.emit({ t: 'error', code: 'unsupported', message: 'Codex does not support approvals' });
  }

  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    this.pending = [];
    this.controller?.abort();
    this.events.complete('interrupted');
    this.emit({ t: 'stopped' });
  }
}

function addedText(previous: string, current: string): string {
  return current.startsWith(previous) ? current.slice(previous.length) : current;
}
