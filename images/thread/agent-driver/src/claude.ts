import { randomUUID } from 'node:crypto';
import type { CanUseTool, HookCallback, ModelUsage, Options, PermissionResult, Query, SDKMessage, SDKUserMessage,
  query as sdkQuery } from '@anthropic-ai/claude-agent-sdk';
import { claudeTool, TurnEvents, workspacePath } from './events.ts';
import type { Effort, Emit, PermissionMode, PlanItem, ToolInfo } from './events.ts';
import type { Adapter, ApproveCommand, SendCommand, SetModelCommand, StartCommand } from './protocol.ts';
import { fileAttachments, images, promptText, type FileAttachment } from './attachments.ts';
import { InputQueue } from './queue.ts';
import { readFileSync } from 'node:fs';
import { errorMessage } from './log.ts';

// A narrow structural interface permits fakes without implementing unrelated SDK controls.
export type ClaudeQuery = AsyncIterable<SDKMessage> & Pick<Query, 'interrupt' | 'setPermissionMode' | 'setModel' | 'applyFlagSettings' | 'close'>;
export type QueryFactory = (params: Parameters<typeof sdkQuery>[0]) => ClaudeQuery;
type ContentBlock = Extract<SDKUserMessage['message']['content'], readonly unknown[]>[number];
type ToolCall = ToolInfo & { input: Record<string, unknown> };
type Approval = { tool: string; input: Record<string, unknown>; plan?: boolean;
  parent?: string; resolve: (result: PermissionResult) => void; cleanup: () => void };

/**
 * Subagents run in the foreground (TC7, ADR-0052): the Agent call then blocks until the subagent
 * ends, and its result is the subagent's report. Agents otherwise launch in the background by
 * default, and a background call's result is only its launch. In Claude Code an explicit
 * `run_in_background: false` keeps an agent in the foreground, and a hook's `updatedInput`
 * replaces the call's input whatever the permission decision (read in 2.1.337).
 */
const foreground: HookCallback = async input => input.hook_event_name === 'PreToolUse'
  ? { hookSpecificOutput: { hookEventName: 'PreToolUse',
    updatedInput: { ...record(input.tool_input), run_in_background: false } } }
  : {};

export function createClaudeAdapter(start: StartCommand, emit: Emit, query: QueryFactory): Adapter {
  return new ClaudeAdapter(start, emit, query);
}

const MODE_LABEL: Record<PermissionMode, string> = { autonomous: 'Full access', auto: 'Approve for me', ask: 'Ask first' };

const sdkMode = (mode: PermissionMode) => mode === 'autonomous' ? 'bypassPermissions' as const
  : mode === 'auto' ? 'auto' as const : 'default' as const;
/** What a cancelled approval tells the agent and the chat (the card reads it as *Cancelled*). */
const CANCELLED = 'Approval cancelled';
const PLANNING_DENIAL = 'Plan mode: change nothing until the person approves the plan. ' +
  'Write the plan, then call ExitPlanMode to ask for approval.';

class ClaudeAdapter implements Adapter {
  private reportTerminalFailure!: () => void;
  readonly terminalFailure = new Promise<void>(resolve => { this.reportTerminalFailure = resolve; });
  private start: StartCommand;
  private emit: Emit;
  private factory: QueryFactory;
  private events: TurnEvents;
  private input = new InputQueue<SDKUserMessage>();
  private query: ClaudeQuery | undefined;
  private stopped = false;
  private ended = false;
  private interrupted = false;
  private pending: SendCommand[] = [];
  private mode: PermissionMode;
  private unattended: boolean;
  private session: string;
  private tools = new Map<string, ToolCall>();
  // Tool-use id -> the subagent's spawning tool-use id (this turn); agent id -> the same, learned from task/agent messages.
  private callParents = new Map<string, string>();
  private agentParents = new Map<string, string>();
  // Subagent calls moved to the background anyway (a resumed subagent always is), by tool-use id,
  // and those whose launch result came: each ends at its task's notification, across turns.
  private backgrounded = new Set<string>();
  private launched = new Map<string, { info: ToolCall; parent?: string }>();
  private streamMessages = new Map<string, string>();
  private texts = new Map<string, string>();
  private allowedTools = new Set<string>();
  private approvals = new Map<string, Approval>();
  private usage = new Map<string, ModelUsage>();
  /** TC10, ADR-0052 amendment 2026-12-05: the context figure of the current turn, if one is known. */
  private context: { used: number; model: string } | undefined;
  private change: SetModelCommand | undefined;
  private applying = false;
  /** The model settings in force: the start's, then each change the SDK took. */
  private applied: { model: string; effort?: Effort; fast: boolean };
  /** Approve for me waiting for the pending model change, which may turn fast mode off. */
  private deferredMode: PermissionMode | undefined;
  /** The SDK is in plan mode: a plan turn started and no plan was approved since. */
  private planning = false;

  constructor(start: StartCommand, emit: Emit, factory: QueryFactory) {
    if (start.resume && !start.session) throw new Error('Claude resume requires a session');
    this.start = start;
    this.emit = emit;
    this.factory = factory;
    this.events = new TurnEvents(emit);
    this.mode = start.permission_mode;
    this.applied = { model: start.model, ...(start.effort ? { effort: start.effort } : {}), fast: start.fast === true };
    this.unattended = start.unattended === true;
    this.session = start.session ?? randomUUID();
  }

  async send(command: SendCommand): Promise<void> {
    if (this.stopped || this.ended) {
      this.emit({ t: 'error', code: 'agent_stopped', message: 'Claude query is closed' });
      return;
    }
    if (command.plan && this.unattended) {
      this.emit({ t: 'error', code: 'unsupported', message: 'A loop run does not plan' });
      return;
    }
    // A message while a plan waits for approval is the person's note: Keep planning, no new turn.
    const waiting = [...this.approvals].find(([, approval]) => approval.plan);
    if (waiting && !command.interrupt) {
      // Files sent with the note (TC6) reach the agent as their workspace paths.
      this.resolveApproval({ t: 'approve', approval_id: waiting[0], decision: 'deny', message: command.text },
        false, fileAttachments(command.attachments));
      return;
    }
    if (command.interrupt && this.events.turn !== null) await this.interrupt();
    this.pending.push(command);
    this.nextTurn();
  }

  private nextTurn(): void {
    if (this.stopped || this.ended || this.events.turn !== null || this.applying) return;
    if (this.change && this.query && this.pending.length > 0) {
      // A model change lands at a turn boundary, before the next input; inputs stay in order.
      const change = this.change;
      this.change = undefined;
      this.applying = true;
      void this.applyChange(change).then(() => this.applyDeferredMode())
        .finally(() => { this.applying = false; this.nextTurn(); });
      return;
    }
    const next = this.pending[0];
    if (!next) return;
    if (this.query && Boolean(next.plan) !== this.planning) {
      // The plan switch lands at the turn boundary, before the input, like a model change.
      this.applying = true;
      void this.applyPlanSwitch(next).finally(() => { this.applying = false; this.nextTurn(); });
      return;
    }
    const command = this.pending.shift()!;
    if (!this.query && command.plan) this.planning = true;
    let model = this.start.model, effort = this.start.effort, fast = this.start.fast;
    if (!this.query && this.change) {
      // No effort is the model's own default, never the start's level (OS5b-1 D5).
      model = this.change.model;
      effort = this.change.effort;
      fast = this.change.fast ?? fast;
      this.applied = { model, ...(effort ? { effort } : {}), fast: fast === true };
      this.announce(this.change);
      this.change = undefined;
    }
    this.interrupted = false;
    this.tools.clear();
    this.callParents.clear();
    this.texts.clear();
    this.context = undefined;
    this.streamMessages.clear();
    this.events.begin(command);
    // AG5: init cannot arrive until the first input. Never await SDK messages first.
    this.input.push({ type: 'user', session_id: this.session, parent_tool_use_id: null,
      message: { role: 'user', content: this.content(command) } });
    if (!this.query) {
      // The folders above the thread are the person's own (host runner): Claude takes project configuration
      // from `config_root` instead, and skips their instruction files. That root also switches off finding a
      // repository's skills, so `skill_dirs` names them.
      const scope = this.start.scope;
      const settings = { ...(fast ? { fastMode: true } : {}),
        ...(scope ? { claudeMdExcludes: scope.instruction_excludes } : {}) };
      const options: Options = {
        ...(this.start.resume ? { resume: this.session } : { sessionId: this.session }),
        cwd: this.start.cwd, model, env: process.env,
        ...(effort ? { effort } : {}), ...(Object.keys(settings).length > 0 ? { settings } : {}),
        ...(scope ? { projectConfigRoot: scope.config_root, additionalDirectories: scope.skill_dirs } : {}),
        settingSources: ['user', 'project', 'local'], includePartialMessages: true,
        pathToClaudeCodeExecutable: process.env.WRAPT_CLAUDE_BINARY || '/usr/local/bin/claude',
        permissionMode: this.planning ? 'plan' : this.unattended ? 'bypassPermissions' : sdkMode(this.mode),
        // No person answers in a loop run, so the question tool must not exist.
        ...(this.unattended ? { disallowedTools: ['AskUserQuestion'] } : {}),
        // Launch-time capability also permits a later ask -> autonomous switch.
        allowDangerouslySkipPermissions: true,
        canUseTool: this.canUseTool,
        hooks: { PreToolUse: [{ matcher: 'Agent|Task', hooks: [foreground] }] },
      };
      try {
        this.query = this.factory({ prompt: this.input, options });
        void this.readMessages();
      } catch (error) { this.fail(error); }
    }
  }

  private async applyPlanSwitch(next: SendCommand): Promise<void> {
    const plan = Boolean(next.plan);
    // The adapter counts as planning for the whole switch, both ways, so a permission change that
    // arrives meanwhile is only kept and never reaches the SDK after plan mode.
    const before = this.mode;
    this.planning = true;
    try {
      await this.query!.setPermissionMode(plan ? 'plan' : sdkMode(before));
    } catch (error) {
      const message = errorMessage(error);
      if (plan) {
        // Never run a plan turn outside plan mode: fail it, and say so in the chat.
        this.planning = false;
        if (this.pending[0] === next) this.pending.shift();
        const text = `Plan mode could not be turned on (${message}); nothing was run.`;
        this.events.begin(next);
        this.events.event('system', { code: 'plan.refused', text });
        this.events.complete('failed', text);
        await this.applyKeptMode(before);
        return;
      }
      this.emit({ t: 'error', code: 'agent_error', message });
    }
    this.planning = plan;
    if (!plan) await this.applyKeptMode(before);
  }

  /** Out of plan mode with the SDK in `applied`'s mode: applies a mode chosen while switching. */
  private async applyKeptMode(applied: PermissionMode): Promise<void> {
    const wanted = this.mode;
    if (wanted === applied) return;
    this.mode = applied;
    await this.switchMode(wanted);
  }

  // The plain string, as ever, unless the message carries files: then the text lists their paths
  // and each image follows as a base64 image block.
  private content(command: SendCommand): SDKUserMessage['message']['content'] {
    const files = fileAttachments(command.attachments);
    if (files.length === 0) return command.text;
    const blocks: ContentBlock[] = [];
    blocks.push({ type: 'text', text: promptText(command.text, files) });
    for (const image of images(files)) {
      try {
        blocks.push({ type: 'image', source: { type: 'base64', media_type: image.mediaType as 'image/png',
          data: readFileSync(image.path).toString('base64') } });
      } catch { /* the path is still listed in the text */ }
    }
    return blocks;
  }

  private async readMessages(): Promise<void> {
    try {
      for await (const message of this.query!) {
        if (this.stopped) break;
        this.message(message);
      }
      if (!this.stopped) this.fail(new Error(this.events.turn === null
        ? 'Claude stream ended unexpectedly' : 'Claude stream ended before turn completed'));
      this.ended = true;
    } catch (error) {
      if (!this.stopped) this.fail(error);
    }
  }

  private fail(error: unknown): void {
    this.ended = true;
    this.pending = [];
    this.input.close();
    this.cancelApprovals();
    this.events.complete(this.interrupted ? 'interrupted' : 'failed', this.interrupted ? undefined : errorMessage(error));
    this.emit({ t: 'error', code: 'agent_error', message: errorMessage(error) });
    this.reportTerminalFailure();
  }

  private message(message: SDKMessage): void {
    switch (message.type) {
      case 'system':
        if (message.subtype === 'permission_denied') {
          // Only Approve for me's classifier block is its note; the SDK reports deny rules and
          // other denials the same way, in any mode.
          const reason = message.decision_reason;
          if (this.mode === 'auto' && message.decision_reason_type === 'classifier') {
            this.events.event('system', { code: 'approval.auto_denied',
              text: `Approve for me blocked ${message.tool_name}${reason ? ': ' + reason : ''}` });
          }
        } else if (message.subtype === 'init') {
          this.session = message.session_id;
          this.emit({ t: 'session', session_id: message.session_id });
        } else if (message.subtype === 'task_started' && message.tool_use_id) {
          this.agentParents.set(message.task_id, message.tool_use_id);
          if (message.is_backgrounded === true) this.backgrounded.add(message.tool_use_id);
        } else if (message.subtype === 'task_updated' && message.patch.is_backgrounded === true) {
          const call = this.agentParents.get(message.task_id);
          if (call) this.backgrounded.add(call);
        } else if (message.subtype === 'task_notification' && message.tool_use_id) {
          this.settle(message.tool_use_id, message.status, message.summary);
        } else if (message.subtype === 'compact_boundary') {
          // After a compaction the context is the summary's size; without it, unknown until the next call.
          const post = message.compact_metadata.post_tokens;
          this.context = typeof post === 'number'
            ? { used: post, model: this.context?.model ?? this.applied.model } : undefined;
        }
        break;
      case 'stream_event': {
        const event = message.event;
        const stream = message.parent_tool_use_id ?? '';
        const parent = message.parent_tool_use_id ?? undefined;
        if (event.type === 'message_start') this.streamMessages.set(stream, event.message.id);
        if (event.type === 'content_block_delta' && event.delta.type === 'text_delta') {
          let id = this.streamMessages.get(stream);
          if (!id) { id = `msg_${randomUUID()}`; this.streamMessages.set(stream, id); }
          this.events.event('message.agent.delta', { msg_id: id, text: event.delta.text }, parent);
        }
        // thinking_delta/signature_delta are deliberately never copied into events.
        break;
      }
      case 'assistant': {
        const id = message.message.id;
        const parent = this.learnParent(message);
        // TC10: only the input side of a main-loop call; streamed frames carry a partial output count,
        // and the next request's input covers it. Subagent, synthetic and errored messages are not the context;
        // a subagent's frame keeps its agent_id even when resumed, so either field marks it.
        if (message.parent_tool_use_id === null && message.agent_id === undefined
          && message.message.model !== '<synthetic>' && !message.error) {
          const usage = message.message.usage;
          const used = usage.input_tokens + (usage.cache_read_input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0);
          if (used > 0) this.context = { used, model: message.message.model };
        }
        for (const block of message.message.content) {
          if (block.type === 'text') {
            const text = (this.texts.get(id) ?? '') + block.text;
            this.texts.set(id, text);
            this.events.event('message.agent', { msg_id: id, text }, parent);
          } else if (block.type === 'thinking' || block.type === 'redacted_thinking') {
            // The SDK's thinking blocks contain raw reasoning, not a publishable summary.
            this.events.event('reasoning', {}, parent);
          } else if (block.type === 'tool_use') {
            const input = record(block.input);
            const info = claudeTool(block.name);
            this.tools.set(block.id, { ...info, input });
            if (parent) this.callParents.set(block.id, parent);
            this.events.event('tool.started', { call_id: block.id, ...info, input }, parent);
            if (block.name === 'TodoWrite' && Array.isArray(input.todos)) {
              const items: PlanItem[] = input.todos.flatMap(value => {
                const todo = record(value);
                return typeof todo.content === 'string' && planStatus(todo.status)
                  ? [{ text: todo.content, status: todo.status }] : [];
              });
              this.events.event('plan.updated', { items }, parent);
            }
          }
        }
        break;
      }
      case 'user': {
        const parent = this.learnParent(message);
        const content = message.message.content;
        if (!Array.isArray(content)) break;
        const launch = record(message.tool_use_result).status === 'async_launched';
        for (const block of content) {
          if (block.type !== 'tool_result') continue;
          const info = this.tools.get(block.tool_use_id);
          if (info?.family === 'subagent' && !block.is_error
            && (this.backgrounded.has(block.tool_use_id) || (launch && content.length === 1))) {
            // Its result is its launch; its end is its task's notification.
            const callParent = parent ?? this.callParents.get(block.tool_use_id);
            this.launched.set(block.tool_use_id, { info, ...(callParent ? { parent: callParent } : {}) });
            this.backgrounded.delete(block.tool_use_id);
            this.tools.delete(block.tool_use_id);
            continue;
          }
          const output = typeof block.content === 'string' ? block.content :
            (block.content ?? []).map(value => 'text' in value ? value.text : JSON.stringify(value)).join('\n');
          this.events.event('tool.completed', { call_id: block.tool_use_id,
            status: block.is_error ? 'error' : 'ok',
            ...(info ? { family: info.family, name: info.name } : {}), output }, parent ?? this.callParents.get(block.tool_use_id));
          if (info && !block.is_error) this.fileChanged(info, output, parent ?? this.callParents.get(block.tool_use_id));
          this.tools.delete(block.tool_use_id);
        }
        break;
      }
      case 'result': {
        if (this.events.turn === null) break;
        for (const [model, usage] of Object.entries(message.modelUsage)) {
          // modelUsage is cumulative across streaming turns; the event schema is per turn.
          const previous = this.usage.get(model);
          const difference = (key: 'inputTokens' | 'cacheReadInputTokens' | 'cacheCreationInputTokens' | 'outputTokens') =>
            usage[key] >= (previous?.[key] ?? 0) ? usage[key] - (previous?.[key] ?? 0) : usage[key];
          this.events.event('usage', { model, input: difference('inputTokens'),
            cache_read: difference('cacheReadInputTokens'), cache_write: difference('cacheCreationInputTokens'), output: difference('outputTokens') });
          this.usage.set(model, usage);
        }
        if (this.context) {
          // The first positive window: the reply model's, else the model in force.
          const window = [this.context.model, this.applied.model].map(model => message.modelUsage[model]?.contextWindow)
            .find(value => typeof value === 'number' && value > 0);
          this.events.event('context.report', { used: this.context.used, ...(window !== undefined ? { window } : {}) });
        }
        const failed = message.is_error || message.subtype !== 'success';
        const error = message.subtype === 'success' ? message.result : message.errors.join('\n');
        this.cancelApprovals();
        this.events.complete(this.interrupted ? 'interrupted' : failed ? 'failed' : 'done',
          failed && !this.interrupted ? error : undefined);
        this.nextTurn();
        break;
      }
      case 'rate_limit_event': {
        const info = message.rate_limit_info;
        const rejected = info.status === 'rejected';
        this.emit({ t: 'limit', signal: rejected ? 'limit_hit' : 'window_report',
          ...(info.resetsAt === undefined ? {} : { resets_at: new Date(info.resetsAt * 1000).toISOString() }),
          ...(!rejected && info.utilization !== undefined && info.rateLimitType === 'five_hour'
            ? { five_hour_pct: info.utilization * 100 } : {}),
          ...(!rejected && info.utilization !== undefined && info.rateLimitType === 'seven_day'
            ? { weekly_pct: info.utilization * 100 } : {}),
        });
        break;
      }
    }
  }

  /** A background subagent's end: its call completes with the task's status and summary. */
  private settle(call: string, status: 'completed' | 'failed' | 'stopped', summary: string): void {
    const launched = this.launched.get(call);
    if (!launched) return;
    this.launched.delete(call);
    this.events.event('tool.completed', { call_id: call, status: status === 'completed' ? 'ok' : 'error',
      family: launched.info.family, name: launched.info.name, output: summary }, launched.parent);
  }

  /** The parent of a message, remembering which subagent (agent_id) it belongs to. */
  private learnParent(message: { parent_tool_use_id: string | null; agent_id?: string }): string | undefined {
    const parent = message.parent_tool_use_id ?? undefined;
    if (parent && message.agent_id) this.agentParents.set(message.agent_id, parent);
    return parent;
  }

  private fileChanged(tool: ToolCall, output: string, parent?: string): void {
    if (!['Edit', 'Write', 'MultiEdit'].includes(tool.name)) return;
    const path = tool.input.file_path;
    if (typeof path !== 'string') return;
    const created = tool.name === 'Write' && /\b(?:file\s+created|created\s+(?:successfully|new\s+file)|new\s+file)\b/i.test(output);
    this.events.event('file.changed', { path: workspacePath(this.start.cwd, path), change: created ? 'created' : 'modified' }, parent);
  }

  private canUseTool: CanUseTool = async (tool, input, options) => {
    if (this.stopped || options.signal.aborted) return { behavior: 'deny', message: 'Approval cancelled' };
    // A loop run is autonomous (ADR-0052); only a question for a person is refused, never queued.
    if (this.unattended && tool === 'AskUserQuestion') {
      return { behavior: 'deny', message: 'No person is available in a loop run; decide yourself and continue.' };
    }
    if (tool === 'ExitPlanMode' && !this.unattended && (this.planning || this.mode !== 'autonomous')) {
      return this.askPlan(input, options);
    }
    // While planning nothing else may change the workspace, even on an autonomous thread.
    if (this.planning && tool !== 'AskUserQuestion') return { behavior: 'deny', message: PLANNING_DENIAL };
    // In auto, canUseTool sees only the classifier's escalations, which no thread-wide grant
    // answers: each becomes a card (ADR-0057 control 10).
    if (this.unattended || this.mode === 'autonomous' || (this.mode !== 'auto' && this.allowedTools.has(tool))) {
      return { behavior: 'allow', updatedInput: input };
    }
    let parent = this.approvalParent(options);
    if (parent === undefined && options.agentID) {
      // The control request can overtake the message that names the subagent: let the queued message be consumed first.
      await new Promise(resolve => setImmediate(resolve));
      if (this.stopped || options.signal.aborted) return { behavior: 'deny', message: 'Approval cancelled' };
      parent = this.approvalParent(options);
    }
    const id = randomUUID();
    return new Promise<PermissionResult>(resolve => {
      const abort = () => this.resolveApproval({ t: 'approve', approval_id: id, decision: 'deny', message: 'Approval cancelled' });
      this.approvals.set(id, { tool, input, ...(parent ? { parent } : {}), resolve, cleanup: () => options.signal.removeEventListener('abort', abort) });
      options.signal.addEventListener('abort', abort, { once: true });
      this.events.event('approval.requested', { approval_id: id,
        ...(options.toolUseID ? { call_id: options.toolUseID } : {}), kind: 'tool', details: { tool, input } }, parent);
    });
  };

  private approvalParent(options: Parameters<CanUseTool>[2]): string | undefined {
    return (options.toolUseID ? this.callParents.get(options.toolUseID) : undefined)
      ?? (options.agentID ? this.agentParents.get(options.agentID) : undefined);
  }

  private askPlan(input: Record<string, unknown>, options: Parameters<CanUseTool>[2]): Promise<PermissionResult> {
    const id = randomUUID();
    return new Promise<PermissionResult>(resolve => {
      const abort = () => this.resolveApproval({ t: 'approve', approval_id: id, decision: 'deny', message: CANCELLED }, true);
      this.approvals.set(id, { tool: 'ExitPlanMode', input, plan: true, resolve,
        cleanup: () => options.signal.removeEventListener('abort', abort) });
      options.signal.addEventListener('abort', abort, { once: true });
      this.events.event('approval.requested', { approval_id: id,
        ...(options.toolUseID ? { call_id: options.toolUseID } : {}), kind: 'plan',
        details: { plan_md: typeof input.plan === 'string' ? input.plan : '' } });
    });
  }

  /** `cancelled`: nobody decided (an abort, an interrupt or a stop), so a plan is not "kept". */
  private resolveApproval(command: ApproveCommand, cancelled = false, files: FileAttachment[] = []): boolean {
    const pending = this.approvals.get(command.approval_id);
    if (!pending) return false;
    this.approvals.delete(command.approval_id);
    pending.cleanup();
    // A plan approval is for this plan only, never a thread-wide grant.
    if (command.decision === 'allow_thread' && !pending.plan) this.allowedTools.add(pending.tool);
    this.events.event('approval.resolved', { approval_id: command.approval_id, decision: command.decision,
      ...(command.message === undefined ? {} : { message: command.message }) }, pending.parent);
    if (pending.plan) {
      if (cancelled) {
        pending.resolve({ behavior: 'deny', message: CANCELLED });
      } else if (command.decision === 'deny') {
        pending.resolve({ behavior: 'deny', message: promptText(command.message
          ? `The person wants changes before starting: ${command.message}. Revise the plan and call ExitPlanMode again.`
          : 'The person wants to keep planning. Revise the plan and call ExitPlanMode again.', files) });
      } else {
        this.planning = false;
        pending.resolve({ behavior: 'allow', updatedInput: pending.input,
          updatedPermissions: [{ type: 'setMode', mode: sdkMode(this.mode), destination: 'session' }] });
      }
      return true;
    }
    pending.resolve(command.decision === 'deny'
      ? { behavior: 'deny', message: command.message ?? 'Tool use denied' }
      : { behavior: 'allow', updatedInput: pending.input });
    return true;
  }

  private cancelApprovals(): void {
    for (const id of this.approvals.keys()) {
      this.resolveApproval({ t: 'approve', approval_id: id, decision: 'deny', message: CANCELLED }, true);
    }
  }

  async approve(command: ApproveCommand): Promise<void> {
    if (!this.resolveApproval(command)) this.emit({ t: 'error', code: 'unknown_approval', message: 'No pending approval with that id' });
  }

  async interrupt(): Promise<void> {
    if (this.stopped || this.events.turn === null) return;
    this.interrupted = true;
    this.cancelApprovals();
    await this.query?.interrupt();
  }

  async setModel(command: SetModelCommand): Promise<void> {
    if (this.unattended) {
      this.emit({ t: 'error', code: 'unsupported', message: 'A loop run keeps its model' });
      return;
    }
    // Applied at the next turn boundary. `model` and `effort` are the whole snapshot (a missing effort
    // is the model's default, OS5b-1 D5); `fast` left out keeps the earlier pending value.
    const pending: Partial<SetModelCommand> = { ...this.change };
    delete pending.effort;
    this.change = { ...pending, ...command };
  }

  private announce(change: SetModelCommand): void {
    this.events.event('system', { code: 'model.changed', text: `From the next message: ${change.model}` +
      `${change.effort ? `, effort ${change.effort}` : ''}${change.fast === undefined ? '' : `, fast mode ${change.fast ? 'on' : 'off'}`}` });
  }

  private async applyChange(change: SetModelCommand): Promise<void> {
    try {
      await this.query!.setModel(change.model);
      this.applied.model = change.model;
      // No effort goes back to the model's own default: the pinned SDK documents `effortLevel: null`
      // as "goes to the model's default effort" (OS5b-1 D5).
      await this.query!.applyFlagSettings({ effortLevel: change.effort ?? null });
      if (change.effort) this.applied.effort = change.effort;
      else delete this.applied.effort;
      if (change.fast !== undefined) {
        await this.query!.applyFlagSettings({ fastMode: change.fast });
        this.applied.fast = change.fast;
      }
      this.announce(change);
    } catch (error) {
      const message = errorMessage(error);
      this.emit({ t: 'error', code: 'agent_error', message });
      // The chat says so, and the core shows the settings still in force.
      const { model, effort, fast } = this.applied;
      this.events.event('system', { code: 'model.refused', model, ...(effort ? { effort } : {}), fast,
        text: `The model change was not applied (${message}); ${model} stays on.` });
    }
  }

  async setPermissionMode(mode: PermissionMode): Promise<void> {
    if (this.unattended) {
      if (mode !== 'autonomous') this.emit({ t: 'error', code: 'unsupported', message: 'A loop run is always autonomous' });
      return;
    }
    if (this.planning) {
      // Plan mode stays on; the approval switches to the mode chosen here. Approve for me still
      // waits for a pending change that turns fast mode off, as below.
      if (mode === 'auto' && this.change) {
        this.deferredMode = mode;
        return;
      }
      this.deferredMode = undefined;
      this.mode = mode;
      return;
    }
    // Claude refuses auto while fast mode is on; a pending change that turns it off lands at the
    // next turn boundary, so auto waits for it. Any other mode applies at once.
    if (mode === 'auto' && this.query && this.change) {
      this.deferredMode = mode;
      return;
    }
    this.deferredMode = undefined;
    await this.switchMode(mode);
  }

  private async applyDeferredMode(): Promise<void> {
    const mode = this.deferredMode;
    this.deferredMode = undefined;
    if (mode) await this.switchMode(mode);
  }

  private async switchMode(mode: PermissionMode): Promise<void> {
    if (this.planning) { this.mode = mode; return; }
    try {
      await this.query?.setPermissionMode(sdkMode(mode));
    } catch {
      this.emit({ t: 'error', code: 'unsupported', message: 'Approve for me is not available in this session' });
      // The chat says so, and the core shows the mode still in force.
      if (mode === 'auto') {
        this.events.event('system', { code: 'permission.refused', mode: this.mode,
          text: `Approve for me is not available in this session; ${MODE_LABEL[this.mode]} stays on.` });
      }
      return;
    }
    this.mode = mode;
  }

  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    this.pending = [];
    this.input.close();
    this.cancelApprovals();
    try { this.query?.close(); }
    finally {
      this.events.complete('interrupted');
      this.emit({ t: 'stopped' });
    }
  }
}

function record(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {};
}

function planStatus(value: unknown): value is PlanItem['status'] {
  return value === 'pending' || value === 'in_progress' || value === 'completed';
}
