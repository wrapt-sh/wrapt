import { createHash } from 'node:crypto';
import { consoleEvent, workspacePath } from './events.ts';
import type { EventData, EventKind, NewEvent, TurnStatus } from './events.ts';
import { LIMIT, modelChangedText, openCodeTool } from './opencode-tools.ts';

// What happens in OpenCode's terminal, read from its message list (OS5c-2 D4). The list is the
// source: the events of a list are computed from it, each with an id made from the message it came
// from. So a list may be read any number of times, by any process, and the core, which drops an
// event id it has, still stores everything once.

type Json = Record<string, unknown>;
type Tokens = { input: number; output: number; reasoning: number; cache: { read: number; write: number } };
export type ModelRef = { id: string; providerID: string; variant?: string };
type Failure = { type?: string; message?: string };
type Time = { created: number; streamed?: number; completed?: number };
type Part = { type: string; text?: string; id?: string; name?: string; state?: ToolState; time?: { created: number; ran?: number; completed?: number } };
type ToolState = { status: string; input?: unknown; content?: unknown[]; metadata?: Json; error?: Failure };
/** `GET /api/session/{id}/message` of OpenCode 2.4.6; only what is used here. */
export type Message = {
  id: string; type: string; time: Time; text?: string; files?: { name?: string }[];
  model?: ModelRef; content?: Part[]; tokens?: Tokens; finish?: string; error?: Failure;
  outcome?: string; shellID?: string; command?: string; status?: string; exit?: unknown; output?: { output?: string };
};
/** A place in the list: a message, and a time for when an undo removed that message. */
export type Point = { id?: string; at: number };
/** One page, newest first, as OpenCode gives it. */
export type Page = (cursor?: string) => Promise<{ data: Message[]; next?: string }>;

/**
 * The messages after `point`, oldest first (all of them without one). Read from the newest back: OpenCode
 * answers a cursor whose message was removed with an empty page, so no cursor is built from a stored id.
 */
export async function readSince(page: Page, point?: Point): Promise<Message[]> {
  const messages: Message[] = [];
  for (let cursor: string | undefined; ;) {
    const { data, next } = await page(cursor);
    for (const message of data) {
      if (point && (message.id === point.id || message.time.created < point.at)) return messages.reverse();
      messages.push(message);
    }
    if (!next || data.length === 0) return messages.reverse();
    cursor = next;
  }
}

export const modelName = (model: ModelRef): string => `${model.providerID}/${model.id}`;
/** OpenCode's `default` variant is Wrapt's "no effort chosen". */
export const modelEffort = (model: ModelRef): string | undefined =>
  model.variant && model.variant !== 'default' ? model.variant : undefined;

function uuid(name: string): string {
  const hash = createHash('sha1').update(`wrapt:opencode-console:${name}`).digest();
  hash[6] = (hash[6]! & 0x0f) | 0x50;
  hash[8] = (hash[8]! & 0x3f) | 0x80;
  const hex = hash.toString('hex');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20, 32)}`;
}

type Options = { session: string; cwd: string; window?: (model: string) => number | undefined };
type Turn = {
  id: string; agent: boolean; shells: Message[]; status: TurnStatus; error?: string; ended: number;
  usage: Map<string, Tokens>; context?: { used: number; window?: number }; refused: boolean;
};
type Computed = { events: NewEvent[]; open?: Turn; settled?: Point };

export class ConsoleHistory {
  /** A turn is open: the agent works, or a command typed with `!` runs. */
  busy = false;
  /** Everything up to here is finished and read; a later reading may start from it. */
  settled: Point | undefined;
  /** A turn of the last reading failed at a limit of the account. */
  limited = false;
  private options: Options;
  private seen = new Set<string>();
  private open: string | undefined;

  constructor(options: Options) { this.options = options; }

  /**
   * The events not returned before. `messages` starts at `settled` or earlier. `last`: nothing more will
   * come, so what is unfinished is taken as it is and an open turn ends as interrupted.
   */
  read(messages: Message[], last = false): NewEvent[] {
    const { events, open, settled } = this.compute(messages, last);
    if (this.open !== undefined && !events.some(e => e.turn === this.open)) {
      // An undo removed this turn's messages before its end was read.
      events.unshift(this.event(this.open, 'end', Date.now(), this.open, 'turn.completed', { status: 'interrupted' }));
    }
    const fresh = events.filter(e => !this.seen.has(e.event_id));
    for (const e of fresh) this.seen.add(e.event_id);
    this.open = open?.id;
    this.busy = open !== undefined;
    this.shells = (open?.shells ?? []).flatMap(m => m.shellID ?? []);
    this.settled = settled ?? this.settled;
    this.limited = fresh.some(e => e.kind === 'turn.completed' && e.data.status === 'failed' && LIMIT.test(e.data.error ?? ''));
    return fresh;
  }

  /** The commands typed with `!` that still run. */
  shells: string[] = [];

  /** Ends for the turns that `events` began and did not end: an undo removed their messages. */
  ends(events: NewEvent[]): NewEvent[] {
    const open = new Map<string, NewEvent>();
    for (const e of events) {
      if (e.turn && e.kind === 'turn.started') open.set(e.turn, e);
      if (e.turn && e.kind === 'turn.completed') open.delete(e.turn);
    }
    return [...open].map(([turn, e]) => this.event(turn, 'end', Date.parse(e.at), turn, 'turn.completed', { status: 'interrupted' }));
  }

  /** A line of Wrapt's own in the history, once per `source`. */
  note(source: string, at: number, code: string, text: string): NewEvent {
    return this.event(source, code, at, null, 'system', { code, text });
  }

  private event<K extends EventKind>(source: string, part: string, at: number, turn: string | null, kind: K, data: EventData[K]): NewEvent {
    return consoleEvent(uuid(`${this.options.session}:${source}:${part}:${kind}`), at, turn, kind, data);
  }

  private compute(messages: Message[], last: boolean): Computed {
    const events: NewEvent[] = [];
    let turn: Turn | undefined;
    let model: string | undefined;
    let settled: Point | undefined;

    const add = <K extends EventKind>(source: Message, part: string, at: number, kind: K, data: EventData[K]) => {
      events.push(this.event(source.id, part, at, turn?.id ?? null, kind, data));
    };
    const begin = (message: Message): Turn => ({ id: `tu_${uuid(`${this.options.session}:${message.id}:turn`)}`, agent: false, shells: [],
      status: 'done', ended: message.time.created, usage: new Map(), refused: false });
    const started = (message: Message) => add(message, 'turn', message.time.created, 'turn.started', {});
    const shellEnded = (message: Message) => {
      const exit = typeof message.exit === 'number' ? message.exit : undefined;
      add(message, 'shell', message.time.completed!, 'tool.completed', { call_id: message.shellID ?? message.id,
        status: exit === 0 ? 'ok' : 'error', family: 'shell', name: 'shell',
        ...(message.output?.output ? { output: message.output.output } : {}), ...(exit === undefined ? {} : { exit_code: exit }) });
    };
    // Commands that had ended by `time`, then the turn if nothing in it runs any more.
    const settle = (time: number) => {
      if (!turn) return;
      for (const message of turn.shells.filter(m => m.time.completed !== undefined && m.time.completed <= time)) {
        turn.shells.splice(turn.shells.indexOf(message), 1);
        shellEnded(message);
        turn.ended = Math.max(turn.ended, message.time.completed!);
      }
      if (!turn.agent && turn.shells.length === 0) finish();
    };
    const finish = () => {
      const ending = turn!;
      const end = <K extends EventKind>(part: string, kind: K, data: EventData[K]) =>
        events.push(this.event(ending.id, part, ending.ended, ending.id, kind, data));
      if (ending.context) end('context', 'context.report', ending.context);
      for (const [name, t] of ending.usage) end(`usage:${name}`, 'usage', usage(name, t));
      const status = ending.refused && ending.status === 'done' ? 'failed' : ending.status;
      const error = ending.refused && ending.status === 'done' ? 'The model refused the request' : ending.error;
      end('end', 'turn.completed', { status, ...(error === undefined ? {} : { error }) });
      turn = undefined;
    };

    for (const [index, message] of messages.entries()) {
      const at = message.time.created;
      settle(at);
      switch (message.type) {
        case 'user': {
          const opens = !turn;
          turn ??= begin(message);
          turn.agent = true;
          add(message, 'text', at, 'message.user', { text: message.text ?? '',
            attachments: (message.files ?? []).map(file => ({ name: file.name ?? 'file' })) });
          if (opens) started(message);
          break;
        }
        case 'assistant': {
          if (!turn) { turn = begin(message); started(message); }
          turn.agent = true;
          const over = last || message.time.completed !== undefined || message.error !== undefined ||
            messages.slice(index + 1).some(m => m.type === 'assistant' || m.type === 'idle' || m.type === 'user');
          if (message.model) model = modelName(message.model);
          this.assistant(message, over, add);
          if (message.finish) turn.refused = message.finish === 'content-filter';
          if (message.tokens && model) {
            sum(turn.usage, model, message.tokens);
            const window = this.options.window?.(model);
            turn.context = { used: total(message.tokens), ...(window ? { window } : {}) };
          }
          break;
        }
        case 'shell': {
          const opens = !turn;
          turn ??= begin(message);
          turn.shells.push(message);
          add(message, 'text', at, 'message.user', { text: `!${message.command ?? ''}`, attachments: [] });
          if (opens) started(message);
          add(message, 'shell', at, 'tool.started', { call_id: message.shellID ?? message.id, family: 'shell', name: 'shell',
            input: { command: message.command ?? '' } });
          break;
        }
        case 'model-switched': {
          if (!message.model) break;
          model = modelName(message.model);
          const effort = modelEffort(message.model);
          add(message, 'model', at, 'system', { code: 'model.changed', model, ...(effort ? { effort } : {}), text: modelChangedText(model, effort) });
          break;
        }
        case 'compaction': {
          const name = message.model ? modelName(message.model) : model;
          if (!message.tokens || !name) break;
          if (turn) sum(turn.usage, name, message.tokens);
          else add(message, 'usage', at, 'usage', usage(name, message.tokens));
          break;
        }
        case 'idle':
          if (!turn) break;
          turn.agent = false;
          turn.ended = Math.max(turn.ended, at);
          turn.status = message.outcome === 'failed' ? 'failed' : message.outcome === 'interrupted' ? 'interrupted' : 'done';
          turn.error = turn.status === 'failed' ? message.error?.message || 'OpenCode failed' : undefined;
          settle(at);
          break;
      }
      if (!turn) settled = { id: message.id, at };
    }
    settle(Infinity);
    if (!turn && messages.length > 0) settled = { id: messages.at(-1)!.id, at: messages.at(-1)!.time.created };
    if (last && turn) {
      turn.status = 'interrupted';
      turn.ended = Math.max(turn.ended, messages.at(-1)!.time.created);
      finish();
    }
    return { events, ...(turn ? { open: turn } : {}), ...(settled ? { settled } : {}) };
  }

  // The parts in their order: one that is not finished holds back what follows it.
  private assistant(message: Message, over: boolean,
    add: <K extends EventKind>(source: Message, part: string, at: number, kind: K, data: EventData[K]) => void): void {
    const written = over || message.time.streamed !== undefined;
    const time = message.time.streamed ?? message.time.completed ?? message.time.created;
    for (const [index, part] of (message.content ?? []).entries()) {
      if (part.type === 'text' || part.type === 'reasoning') {
        if (!written) return;
        if (!part.text?.trim()) continue;
        if (part.type === 'reasoning') add(message, `${index}`, time, 'reasoning', { summary: part.text });
        else add(message, `${index}`, time, 'message.agent', { msg_id: message.id, text: part.text });
      } else if (part.type === 'tool') {
        const state = part.state;
        if (!state || state.status === 'streaming') return;
        this.tool(message, index, part, state, add);
      }
    }
  }

  private tool(message: Message, index: number, part: Part, state: ToolState,
    add: <K extends EventKind>(source: Message, part: string, at: number, kind: K, data: EventData[K]) => void): void {
    const input = object(state.input);
    const info = openCodeTool(part.name ?? 'tool', input);
    const call_id = part.id ?? `${message.id}:${index}`;
    add(message, `${index}`, part.time?.ran ?? part.time?.created ?? message.time.created, 'tool.started', { call_id, ...info, input });
    if (state.status !== 'completed' && state.status !== 'error') return;
    const at = part.time?.completed ?? message.time.created;
    const metadata = object(state.metadata);
    const exit = typeof metadata.exit === 'number' ? metadata.exit : undefined;
    const failed = state.status === 'error' || exit !== undefined && exit !== 0;
    const output = (state.content ?? []).map(c => object(c).text).filter(t => typeof t === 'string').join('\n') || state.error?.message;
    add(message, `${index}`, at, 'tool.completed', { call_id, status: failed ? 'error' : 'ok', family: info.family, name: info.name,
      ...(output ? { output } : {}), ...(exit === undefined ? {} : { exit_code: exit }) });
    if (failed || info.family !== 'edit') return;
    const files = Array.isArray(metadata.files) ? metadata.files.map(object) : [];
    const path = input.path ?? input.filePath;
    if (files.length === 0 && typeof path === 'string') files.push({ file: path, status: output?.startsWith('Created') ? 'added' : 'modified' });
    for (const [n, file] of files.entries()) {
      if (typeof file.file !== 'string') continue;
      const change = file.status === 'added' || file.status === 'created' ? 'created' : file.status === 'deleted' ? 'deleted' : 'modified';
      add(message, `${index}:${n}`, at, 'file.changed', { path: workspacePath(this.options.cwd, file.file), change,
        ...(typeof file.additions === 'number' ? { additions: file.additions } : {}),
        ...(typeof file.deletions === 'number' ? { deletions: file.deletions } : {}),
        ...(typeof file.patch === 'string' ? { diff: file.patch } : {}) });
    }
  }
}

const object = (value: unknown): Json => value !== null && typeof value === 'object' && !Array.isArray(value) ? value as Json : {};
const total = (t: Tokens): number => t.input + t.output + t.reasoning + t.cache.read + t.cache.write;
const usage = (model: string, t: Tokens): EventData['usage'] =>
  ({ model, input: t.input, cache_read: t.cache.read, cache_write: t.cache.write, output: t.output });
function sum(usages: Map<string, Tokens>, model: string, t: Tokens): void {
  const was = usages.get(model);
  usages.set(model, was ? { input: was.input + t.input, output: was.output + t.output, reasoning: was.reasoning + t.reasoning,
    cache: { read: was.cache.read + t.cache.read, write: was.cache.write + t.cache.write } } : t);
}
