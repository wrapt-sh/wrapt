import { randomUUID } from 'node:crypto';
import { mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { HOSTED, LOCAL_PROVIDERS, safeMessage } from './catalog.ts';
import { AgentUnavailableError } from './claude-sdk.ts';
import { consoleEvent } from './events.ts';
import type { Emit, EventData, EventKind, NewEvent } from './events.ts';
import { errorMessage } from './log.ts';
import { ConsoleHistory, modelEffort, modelName, readSince } from './opencode-history.ts';
import type { Message, ModelRef, Point } from './opencode-history.ts';
import { Guard, refusedModel } from './opencode-guard.ts';
import { ServerError, startServer } from './opencode-server.ts';
import type { OpenCodeServer } from './opencode-server.ts';
import { modelVendor, openCodeBinary, openCodeEnvironment, OPENCODE_ENV, SESSION_RESTARTED } from './opencode.ts';
import type { Adapter, ApproveCommand, SendCommand, SetModelCommand, StartCommand } from './protocol.ts';

// OpenCode's terminal on the thread's conversation (OS5c-2).
// The driver owns the server; the terminal, which threadd starts in the console's window, reaches it through the
// guard. What happens there is read from the server's message list (`opencode-history.ts`).

export const UNRECOVERED = "What happened in the last console could not be read. It is still in OpenCode's own history.";

type Session = { id: string; parentID?: string; agent?: string; model?: ModelRef };
type ModelInfo = { id: string; providerID: string; limit?: { context?: number } };

// ---- the record of one opening (D4) -----------------------------------------------------------------

/**
 * `after`: everything behind it belongs to this opening, up to `until`. `kept`: events whose messages an undo may
 * remove. `unsent`: the notices of prompts that were taken back.
 */
type Opening = { v: 1; session: string; after: Point; until?: Point; kept?: NewEvent[]; unsent?: NewEvent[] };

/**
 * The folder OpenCode's terminal starts in. Its own process loads plugins from `.opencode` in that folder and in
 * every folder above it, up to a git root, whatever OPENCODE_CONFIG_PROJECT_DISABLE says (checked with 2.4.6). So
 * it gets an empty folder that looks like a git root; the guard answers for the workspace instead.
 */
function terminalFolder(): string {
  const path = join(process.env.HOME || homedir(), '.wrapt', 'opencode-terminal');
  rmSync(path, { recursive: true, force: true });
  mkdirSync(path, { recursive: true, mode: 0o700 });
  writeFileSync(join(path, '.git'), '');
  return realpathSync(path);
}

const folder = (): string => join(process.env.HOME || homedir(), '.wrapt', 'opencode-console');
const file = (id: string): string => join(folder(), `${id}.json`);

function save(id: string, opening: Opening): void {
  mkdirSync(folder(), { recursive: true, mode: 0o700 });
  writeFileSync(`${file(id)}.new`, JSON.stringify(opening), { mode: 0o600 });
  renameSync(`${file(id)}.new`, file(id));
}

function load(id: string): Opening | undefined {
  try {
    const value = JSON.parse(readFileSync(file(id), 'utf8')) as Opening;
    return value.v === 1 && typeof value.session === 'string' && typeof value.after?.at === 'number' ? value : undefined;
  } catch { return undefined; }
}

/** The openings on record: their events are not known to have reached the core. */
const records = (): string[] => {
  try { return readdirSync(folder()).flatMap(name => /^([0-9a-f-]{8,64})\.json$/.exec(name)?.[1] ?? []); } catch { return []; }
};

/** `events` after the ones already there; an event stays as it was first told. */
function joined(events: NewEvent[], more: NewEvent[]): NewEvent[] {
  const known = new Set(events.map(e => e.event_id));
  return [...events, ...more.filter(e => !known.has(e.event_id))];
}

// ---- the server -----------------------------------------------------------------------------------

/** The console's configuration on top of the chat's: the chat gives OpenCode the Wrapt server per session. */
function configuration(hosted: string[]): Record<string, unknown> {
  const url = process.env.WRAPT_MCP_LOCAL_URL || 'http://127.0.0.1:874/mcp';
  const deny = (action: string) => ({ action, resource: '*', effect: 'deny' });
  return {
    update: 'disable', automations: false, policies: [deny('integration.connect'), deny('experimental.server.pair')],
    ...(process.env.WRAPT_MCP_URL ? { mcp: { servers: { wrapt: { type: 'remote', url } } } } : {}),
    ...(hosted.length ? { providers: { ollama: { models: Object.fromEntries(hosted.map(id => [id, { disabled: true }])) } } } : {}),
  };
}

const LIST_MS = 5000;

/** OpenCode's models. It finds Ollama's a moment after it starts, so the thread's own model is waited for. */
async function list(server: OpenCodeServer, model: string): Promise<ModelInfo[]> {
  for (const end = Date.now() + LIST_MS; ;) {
    const models = await server.data<ModelInfo[]>('GET', '/api/model');
    if (models.some(m => `${m.providerID}/${m.id}` === model) || Date.now() > end) return models;
    await new Promise(resolve => setTimeout(resolve, 200));
  }
}

async function start(command: StartCommand): Promise<{ server: OpenCodeServer; models: ModelInfo[] }> {
  const open = async (hosted: string[]) => {
    const server = await startServer(command.cwd, openCodeEnvironment(command.model, process.env, configuration(hosted)));
    try { return { server, models: await list(server, command.model) }; }
    catch (error) { await server.close(); throw error; }
  };
  const first = await open([]);
  if (!LOCAL_PROVIDERS.includes(modelVendor(command.model))) return first;
  // Ollama's own servers are not this computer (ADR-0118, restricted data): off also for a subagent that names one.
  const hosted = first.models.filter(m => HOSTED.test(m.id)).map(m => m.id);
  if (hosted.length === 0) return first;
  await first.server.close();
  return open(hosted);
}

/**
 * The prompts that wait for the agent when it stops. The terminal is closing, so they are taken back and named.
 * `record` writes the notices down first: after that OpenCode no longer has the prompts.
 */
async function takeBack(server: OpenCodeServer, session: string, record: (unsent: NewEvent[]) => void): Promise<NewEvent[]> {
  const waiting = await server.data<{ id: string; type: string; time: { created: number }; payload?: { text?: string } }[]>('GET', `/api/session/${session}/inbox`);
  const events = waiting.filter(item => item.type === 'user').map(item => new ConsoleHistory({ session, cwd: '/' })
    .note(item.id, item.time.created, 'console.unsent', `Not sent, because the console closed first: ${item.payload?.text ?? ''}`));
  if (events.length > 0) record(events);
  for (const item of waiting) await server.call('DELETE', `/api/session/${session}/inbox/${item.id}`);
  return events;
}

// ---- recovery -------------------------------------------------------------------------------------

/**
 * The consoles whose events may not have reached the core: the driver or threadd ended before. Their messages are
 * read again and emitted; the core drops what it has. It never keeps the agent from starting.
 */
export async function recoverConsoles(command: StartCommand, emit: Emit): Promise<void> {
  const held = command.consoles?.held ?? [];
  const delivered = command.consoles?.delivered ?? [];
  const open: { id: string; opening: Opening }[] = [];
  for (const id of records()) {
    if (held.includes(id)) continue;
    const opening = delivered.includes(id) ? undefined : load(id);
    if (opening) open.push({ id, opening }); else rmSync(file(id), { force: true });
  }
  if (open.length === 0) return;
  open.sort((a, b) => a.opening.after.at - b.opening.after.at);
  let server: OpenCodeServer | undefined;
  let failure: unknown;
  try { ({ server } = await start(command)); } catch (error) { failure = error; }
  try {
    for (const { id, opening } of open) {
      const write = (more: Partial<Opening>) => save(id, Object.assign(opening, more));
      const history = new ConsoleHistory({ session: opening.session, cwd: command.cwd });
      const say = (event: NewEvent) => emit({ t: 'event', event, console: id });
      try {
        if (!server) throw failure;
        const messages = cut(await readSince(server.messages(opening.session), opening.after), opening.until);
        const events = joined(opening.kept ?? [], history.read(messages, true));
        // The model in the thread's settings stays: the person may have changed it there since.
        for (const event of [...events, ...history.ends(events)]) if (!isModelChange(event)) say(event);
        if (!opening.until) {
          await takeBack(server, opening.session, events => write({ unsent: joined(opening.unsent ?? [], events) }));
          await reset(server, opening.session);
          write({ until: last(messages) ?? opening.after });
        }
        for (const event of opening.unsent ?? []) say(event);
      } catch (error) {
        say(history.note(id, opening.after.at, 'console.unrecovered', UNRECOVERED));
        if (!(error instanceof ServerError && error.status === 404)) {
          // Tried again at the next start, without what the chat adds from here on.
          if (!opening.until) write({ until: { at: Date.now() } });
          continue;
        }
      }
      emit({ t: 'console_closed', console: id });
    }
  } finally { await server?.close(); }
}

const isModelChange = (event: NewEvent): boolean => event.kind === 'system' && event.data.code === 'model.changed';

function cut(messages: Message[], until?: Point): Message[] {
  if (!until) return messages;
  const index = messages.findIndex(m => m.id === until.id);
  return index === -1 ? messages.filter(m => m.time.created <= until.at) : messages.slice(0, index + 1);
}

const last = (messages: Message[]): Point | undefined => {
  const message = messages.at(-1);
  return message && { id: message.id, at: message.time.created };
};

/** Back to OpenCode's normal agent: the chat has no switch for *plan*, and would stay in it. */
async function reset(server: OpenCodeServer, session: string): Promise<void> {
  const { agent } = await server.data<Session>('GET', `/api/session/${session}`);
  if (agent && agent !== 'build') await server.call('POST', `/api/session/${session}/agent`, { agent: 'build' });
}

// ---- the console ----------------------------------------------------------------------------------

/** Starts the server, opens the conversation and says how the terminal is started. */
export async function createOpenCodeConsole(command: StartCommand, emit: Emit): Promise<Adapter> {
  const adapter = new OpenCodeConsole(command, emit);
  try { await adapter.open(); }
  catch (error) {
    await adapter.discard();
    // The reason, for the person: threadd shows it in the thread and the chat keeps the agent.
    if (!(error instanceof AgentUnavailableError)) emit({ t: 'error', code: 'console_failed', message: safeMessage(errorMessage(error)) });
    throw error;
  }
  return adapter;
}

// Live events that come in crowds and change nothing in the message list yet.
const QUIET = /\.(delta|progress)$|^(server|provider|model|plugin|integration|agent|command|skill|reference|websearch|project|artifact)\./;
const READ_EVERY_MS = 150;
const LOOK_EVERY_MS = 5000;
const INTERRUPT_MS = 3000;

class OpenCodeConsole implements Adapter {
  readonly terminalFailure: Promise<void>;
  private fail!: () => void;
  private command: StartCommand;
  private emit: Emit;
  private id: string;
  private server!: OpenCodeServer;
  private guard!: Guard;
  private history!: ConsoleHistory;
  private session = '';
  private opening!: Opening;
  private busy = false;
  private stopped = false;
  private dirty = false;
  private reading: Promise<void> | undefined;
  private turn: Promise<unknown> = Promise.resolve();
  private look: NodeJS.Timeout | undefined;

  constructor(command: StartCommand, emit: Emit) {
    if (command.resume && !command.session) throw new Error('OpenCode resume requires a session');
    this.command = command;
    this.emit = emit;
    this.id = command.console!;
    this.terminalFailure = new Promise(resolve => { this.fail = resolve; });
  }

  async open(): Promise<void> {
    const { server, models } = await start(this.command);
    this.server = server;
    const session = await this.conversation();
    this.session = session.id;
    this.emit({ t: 'session', session_id: this.session });
    const limits = new Map(models.map(m => [`${m.providerID}/${m.id}`, m.limit?.context]));
    this.history = new ConsoleHistory({ session: this.session, cwd: this.command.cwd, window: model => limits.get(model) });
    await this.prepare(session);
    await reset(server, this.session);
    // From here on the conversation belongs to this opening; what the driver set above does not.
    const { data } = await server.messages(this.session)();
    this.opening = { v: 1, session: this.session, after: { ...(data[0] ? { id: data[0].id } : {}), at: Date.now() } };
    save(this.id, this.opening);
    const cwd = terminalFolder();
    this.guard = new Guard({ server, session: this.session, model: this.command.model, terminal: cwd, workspace: this.command.cwd, beforeUndo: () => this.keep() });
    await this.guard.open();
    void server.follow(({ type, data: event }) => {
      if (type === 'permission.asked') void this.allow(event);
      if (!QUIET.test(type)) this.changed();
    });
    void server.closed.then(reason => {
      if (this.stopped) return;
      this.stopped = true;
      clearInterval(this.look);
      this.guard.close();
      this.emit({ t: 'error', code: 'agent_exited', message: `OpenCode ended (${reason})` });
      this.fail();
    });
    this.look = setInterval(() => this.changed(), LOOK_EVERY_MS);
    this.emit({ t: 'console', cwd, argv: [openCodeBinary(), '--server', this.guard.url, '--session', this.session], env: {
      // The same switches as the server.
      ...OPENCODE_ENV, OPENCODE_SERVER_PASSWORD: this.guard.password,
      OPENCODE_CLI_CONFIG_CONTENT: JSON.stringify({ tabs: { mode: 'off' }, attention: { notifications: false, sound: false }, terminal: { title: false },
        // Its "Getting started" box offers free models and other providers, which a thread does not have.
        plugins: ['-opencode.sidebar.footer'] }),
    } });
  }

  /** Ends a console that never opened. */
  async discard(): Promise<void> {
    this.stopped = true;
    clearInterval(this.look);
    this.guard?.close();
    await this.server?.close();
  }

  private event<K extends EventKind>(kind: K, data: EventData[K]): void {
    this.add(consoleEvent(randomUUID(), Date.now(), null, kind, data));
  }

  private add(event: NewEvent): void { this.emit({ t: 'event', event, console: this.id }); }

  private async conversation(): Promise<Session> {
    let restarted = false;
    if (this.command.resume) {
      try { return await this.server.data<Session>('GET', `/api/session/${this.command.session}`); }
      catch (error) {
        if (!(error instanceof ServerError && error.status === 404)) throw error;
        restarted = true;
      }
    }
    const session = await this.server.data<Session>('POST', '/api/session', { location: { directory: this.command.cwd } });
    this.event('system', { code: 'session.started', session_id: session.id, text: 'OpenCode session started' });
    if (restarted) this.event('system', { code: 'session.restarted', text: SESSION_RESTARTED });
    return session;
  }

  /** The thread's model and effort, before the terminal shows another one. */
  private async prepare(session: Session): Promise<void> {
    const { model, effort } = this.command;
    const vendor = modelVendor(model);
    const was = session.model;
    if (was && modelName(was) === model && modelEffort(was) === effort) return;
    try {
      await this.server.call('POST', `/api/session/${session.id}/model`,
        { model: { providerID: vendor, id: model.slice(vendor.length + 1), variant: effort ?? 'default' } });
    } catch (error) {
      // The terminal may open only on a model the thread may use.
      if (!was || refusedModel(model, was)) throw new Error(`OpenCode did not take ${model}: ${errorMessage(error)}`);
      const on = modelName(was);
      const at = modelEffort(was);
      this.event('system', { code: 'model.refused', model: on, ...(at ? { effort: at } : {}), fast: false,
        text: `OpenCode did not take ${model}${effort ? ` at effort ${effort}` : ''}: ${errorMessage(error)}; ${on} stays on.` });
    }
  }

  // Full access, as in the chat: every question of OpenCode's rules is answered with "once".
  private async allow(event: Record<string, unknown>): Promise<void> {
    const { id, sessionID } = event;
    if (typeof id !== 'string' || typeof sessionID !== 'string') return;
    try { await this.server.call('POST', `/api/session/${sessionID}/permission/${id}/reply`, { decision: 'once' }); }
    catch { /* answered in the terminal, or gone */ }
  }

  // ---- what happened ------------------------------------------------------------------------------

  /** Something changed: read, at most every 150 ms, and once more when a change came while reading. */
  private changed(): void {
    this.dirty = true;
    if (this.reading || this.stopped) return;
    this.reading = (async () => {
      while (this.dirty && !this.stopped) {
        this.dirty = false;
        try { await this.read(); } catch { /* the next change, or the look every 5 s, reads again */ }
        await new Promise(resolve => setTimeout(resolve, READ_EVERY_MS));
      }
    })().finally(() => { this.reading = undefined; if (this.dirty) this.changed(); });
  }

  /** One reading after the other: an older list must not be read after a newer one. */
  private inTurn(work: () => Promise<void>): Promise<void> {
    const next = this.turn.then(work);
    this.turn = next.catch(() => {});
    return next;
  }

  private read(final = false): Promise<void> { return this.inTurn(() => this.readNow(final)); }

  // The running sessions first: when none runs, the list read after it is complete.
  private async readNow(final: boolean): Promise<void> {
    const running = await this.running();
    const messages = await readSince(this.server.messages(this.session), this.history.settled ?? this.opening.after);
    this.tell(messages, final);
    const busy = !final && (running || this.history.shells.length > 0);
    if (busy !== this.busy) {
      this.busy = busy;
      this.emit({ t: 'state', busy });
    }
  }

  private tell(messages: Message[], final = false): void {
    for (const event of this.history.read(messages, final)) this.add(event);
    if (this.history.limited) this.emit({ t: 'limit', signal: 'limit_hit' });
  }

  // The session's own times are no sign: they stay "busy" when a server was killed.
  private async running(): Promise<boolean> {
    return Object.keys(await this.server.data<object>('GET', '/api/session/active')).length > 0;
  }

  /**
   * Before an undo, which may remove the messages: what was not read yet is told, and the events are written down,
   * for this opening and for the ones before it that may not have reached the core.
   */
  private keep(): Promise<void> {
    return this.inTurn(async () => {
      const messages = await readSince(this.server.messages(this.session), this.opening.after);
      this.tell(messages);
      this.opening = { ...this.opening, kept: joined(this.opening.kept ?? [], this.again().read(messages)) };
      save(this.id, this.opening);
      for (const id of records()) {
        const before = id === this.id ? undefined : load(id);
        if (before?.session !== this.session) continue;
        const its = cut(await readSince(this.server.messages(this.session), before.after), before.until ?? this.opening.after);
        save(id, { ...before, kept: joined(before.kept ?? [], this.again().read(its, true)) });
      }
    });
  }

  private again(): ConsoleHistory { return new ConsoleHistory({ session: this.session, cwd: this.command.cwd }); }

  // ---- commands -------------------------------------------------------------------------------------

  async interrupt(): Promise<void> {
    if (this.stopped) return;
    await this.server.call('POST', `/api/session/${this.session}/interrupt`);
    for (const shell of this.history.shells) await this.server.call('DELETE', `/api/shell/${shell}`).catch(() => {});
    this.changed();
  }

  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    clearInterval(this.look);
    this.guard.close();
    await this.reading;
    try {
      await this.server.call('POST', `/api/session/${this.session}/interrupt`);
      for (const end = Date.now() + INTERRUPT_MS; await this.running() && Date.now() < end;) await new Promise(resolve => setTimeout(resolve, 50));
      const unsent = await takeBack(this.server, this.session, events => {
        this.opening = { ...this.opening, unsent: events };
        save(this.id, this.opening);
      });
      await this.read(true);
      for (const event of unsent) this.add(event);
      await reset(this.server, this.session);
      const { data } = await this.server.messages(this.session)();
      save(this.id, { ...this.opening, until: last(data.slice(0, 1)) ?? this.opening.after });
      this.emit({ t: 'console_closed', console: this.id });
    } catch { /* not closed: the next start reads it again */ }
    await this.server.close();
    this.emit({ t: 'stopped' });
  }

  private refuse(): void { this.emit({ t: 'error', code: 'unsupported', message: 'The console has the agent' }); }
  async send(_command: SendCommand): Promise<void> { this.refuse(); }
  async approve(_command: ApproveCommand): Promise<void> { this.refuse(); }
  async setModel(_command: SetModelCommand): Promise<void> { this.refuse(); }
  async setPermissionMode(): Promise<void> { /* full access only */ }
}
