import { randomBytes, timingSafeEqual } from 'node:crypto';
import { createServer, request } from 'node:http';
import type { IncomingMessage, Server, ServerResponse } from 'node:http';
import { Transform } from 'node:stream';
import { EFFORTS, HOSTED, LOCAL_PROVIDERS } from './catalog.ts';
import type { ModelRef } from './opencode-history.ts';
import type { OpenCodeServer } from './opencode-server.ts';
import { modelVendor } from './opencode.ts';

// Between OpenCode's terminal and its server (OS5c-2 D2): what the terminal of a Wrapt thread may ask for. It
// keeps a person from doing by accident, or through a menu, what a thread does not allow; it is no wall
// against the person who owns the machine. Everything that is not named here is refused.

export const NOT_HERE = 'Not available in a Wrapt thread.';
export const ONE_CONVERSATION = 'A Wrapt thread is one conversation. Start a new thread in Wrapt.';
const WHERE = 'location[directory]';
/** OpenCode's terminal leaves the conversation for an empty page first, and goes back there when it is refused. */
const AFTER_REFUSAL_MS = 400;
const MAX_BODY = 64 * 1024 * 1024;

const VENDOR_NAMES: Readonly<Record<string, string>> = { anthropic: 'Anthropic', openai: 'OpenAI', ollama: 'Ollama' };

/** Why the thread may not run on `ref`, in words for the person; undefined when it may. `model` is the thread's. */
export function refusedModel(model: string, ref: Partial<ModelRef>): string | undefined {
  const vendor = modelVendor(model);
  if (ref.providerID !== vendor) {
    return `This thread runs on ${VENDOR_NAMES[vendor] ?? vendor} models. Start a new thread to use another vendor.`;
  }
  if (typeof ref.id !== 'string' || ref.id === '') return NOT_HERE;
  if (LOCAL_PROVIDERS.includes(vendor) && HOSTED.test(ref.id)) {
    return 'This model runs on Ollama\'s servers, not on this computer. Wrapt does not offer it.';
  }
  if (ref.variant && ref.variant !== 'default' && !(EFFORTS as readonly string[]).includes(ref.variant)) {
    return `Wrapt has no effort "${ref.variant}". Choose one of: ${EFFORTS.join(', ')}.`;
  }
  return undefined;
}

// Reading that a thread's terminal has no use for: OpenCode's own terminals (they start a process that
// outlives the server), other machines, credentials, pairing.
const HIDDEN = /^\/auth\/|^\/api\/(pair|credential|debug)(\/|$)|\/(pty|terminal)(\/|$)|^\/api\/experimental\/(machine|client-mcp|browser|push)(\/|$)|\/connect\//;
const SESSION = /^\/api\/(?:experimental\/)?session\/(ses_[^/]+)(?:\/(.*))?$/;
// On the thread's own conversation, and (the second) also on its subagents'.
const OWN = /^(prompt|command|shell|skill|interrupt|wait|view|compact|background|agent|model|revert|revert\/(stage|commit)|inbox\/[^/]+|form\/[^/]+|form\/[^/]+\/reply|permission\/[^/]+\/reply)$/;
const CHILD = /^(interrupt|wait|view|background|form\/[^/]+|form\/[^/]+\/reply|permission\/[^/]+\/reply)$/;
// Elsewhere: stop a command or a background job, and a question of OpenCode's built-in "goal".
const ELSEWHERE = /^DELETE \/api\/shell\/[^/]+$|^POST \/api\/experimental\/job\/[^/]+\/cancel$|^POST \/api\/rpc\/opencode\.goal\/get$/;

export type GuardOptions = {
  server: OpenCodeServer;
  session: string;
  model: string;
  /** The folder the terminal's process starts in, and the one the thread works in. */
  terminal: string;
  workspace: string;
  /** Before an undo, which lets OpenCode remove messages for good. */
  beforeUndo(): Promise<void>;
};

export class Guard {
  readonly password = randomBytes(32).toString('hex');
  url = '';
  private options: GuardOptions;
  private http: Server;
  private family = new Set<string>();
  private streams = new Set<EventStream>();
  private expected: Buffer;

  constructor(options: GuardOptions) {
    this.options = options;
    this.expected = Buffer.from(`Basic ${Buffer.from(`opencode:${this.password}`).toString('base64')}`);
    this.http = createServer((incoming, answer) => {
      this.handle(incoming, answer).catch(() => { if (answer.headersSent) answer.destroy(); else refuse(answer, 'OpenCode did not answer.', 502); });
    });
    this.http.on('upgrade', (_request, socket) => socket.destroy());
  }

  async open(): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      this.http.once('error', reject);
      this.http.listen(0, '127.0.0.1', resolve);
    });
    this.url = `http://127.0.0.1:${(this.http.address() as { port: number }).port}`;
  }

  /** No further request gets through, and the open ones end. */
  close(): void {
    this.http.close();
    this.http.closeAllConnections();
  }

  /** The thread's conversation, or a subagent of it. */
  async related(session: string): Promise<boolean> {
    if (session === this.options.session || this.family.has(session)) return true;
    let parent: unknown;
    try { parent = (await this.options.server.data<{ parentID?: string }>('GET', `/api/session/${session}`)).parentID; } catch { return false; }
    if (typeof parent !== 'string' || !await this.related(parent)) return false;
    this.family.add(session);
    return true;
  }

  private authorized(incoming: IncomingMessage): boolean {
    const given = Buffer.from(incoming.headers.authorization ?? '');
    return given.length === this.expected.length && timingSafeEqual(given, this.expected);
  }

  private async handle(incoming: IncomingMessage, answer: ServerResponse): Promise<void> {
    if (!this.authorized(incoming)) return refuse(answer, 'Unauthorized', 401, 'UnauthorizedError');
    const { pathname, searchParams } = new URL(incoming.url!, 'http://guard');
    // The terminal starts in a folder of its own (`terminalFolder`); everything it asks is about the workspace.
    if (searchParams.get(WHERE) === this.options.terminal) searchParams.set(WHERE, this.options.workspace);
    const search = searchParams.size ? `?${searchParams}` : '';
    // OpenCode gets the path that is checked here, in one spelling.
    incoming.url = pathname + search;
    if (/%|\/\/|\\/.test(pathname) && !pathname.startsWith('/api/fs/')) return refuse(answer, NOT_HERE);
    const [, session, action = ''] = SESSION.exec(pathname) ?? [];
    if (HIDDEN.test(pathname) || session && !await this.related(session)) return refuse(answer, NOT_HERE);
    if (incoming.method === 'GET' || incoming.method === 'HEAD') return this.read(pathname, incoming, answer);
    const body = await collect(incoming);
    if (!body) return refuse(answer, 'The message is too large.');
    const call = `${incoming.method} ${pathname}`;
    if (incoming.method === 'PUT' && session && action === 'environment') {
      // The terminal's variables for shell commands. They get the driver's, which lack the key.
      answer.writeHead(204).end();
      return;
    }
    if (call === 'POST /api/session' || action === 'fork') {
      refuse(answer, ONE_CONVERSATION);
      setTimeout(() => this.back(), AFTER_REFUSAL_MS);
      return;
    }
    const allowed = session ? (session === this.options.session ? OWN : CHILD).test(action) : ELSEWHERE.test(call);
    if (!allowed) return refuse(answer, NOT_HERE);
    if (action === 'model') {
      const reason = refusedModel(this.options.model, parsed(body).model as ModelRef ?? {});
      if (reason) return refuse(answer, reason);
    }
    if (action === 'revert/stage' || action === 'revert/commit') await this.options.beforeUndo();
    this.pass(incoming, answer, body);
  }

  private async read(pathname: string, incoming: IncomingMessage, answer: ServerResponse): Promise<void> {
    if (pathname !== '/api/model' && pathname !== '/api/provider' && pathname !== '/api/session') return this.pass(incoming, answer);
    const value = await this.options.server.call('GET', incoming.url!) as { data?: unknown[] };
    const keep: unknown[] = [];
    for (const row of value.data ?? []) {
      const entry = row as { id: string; providerID: string };
      if (pathname === '/api/model' ? refusedModel(this.options.model, { id: entry.id, providerID: entry.providerID }) === undefined
        : pathname === '/api/provider' ? entry.id === modelVendor(this.options.model) : await this.related(entry.id)) keep.push(row);
    }
    answer.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ ...value, data: keep }));
  }

  /** Leads the terminal back to the thread's conversation, and says why. */
  private back(): void {
    const tell = (type: string, data: object) => `data: ${JSON.stringify({ id: `evt_${randomBytes(12).toString('hex')}`, created: Date.now(), type, location: { directory: this.options.workspace }, data })}\n\n`;
    const events = tell('tui.session.select', { sessionID: this.options.session })
      + tell('tui.toast.show', { message: ONE_CONVERSATION, variant: 'warning', duration: 8000 });
    for (const stream of this.streams) stream.say(events);
  }

  private pass(incoming: IncomingMessage, answer: ServerResponse, body?: Buffer): void {
    const { server } = this.options;
    const headers = { ...incoming.headers, host: new URL(server.url).host, authorization: server.authorization };
    const upstream = request(server.url + incoming.url, { method: incoming.method, headers }, response => {
      answer.writeHead(response.statusCode!, response.headers);
      answer.flushHeaders();
      response.on('error', () => answer.destroy());
      if (new URL(incoming.url!, 'http://guard').pathname !== '/api/event') { response.pipe(answer); return; }
      const stream = new EventStream();
      this.streams.add(stream);
      answer.on('close', () => this.streams.delete(stream));
      response.pipe(stream).pipe(answer);
    });
    answer.on('close', () => upstream.destroy());
    upstream.on('error', () => { if (answer.headersSent) answer.destroy(); else refuse(answer, 'OpenCode did not answer.', 502); });
    upstream.end(body);
  }
}

/** OpenCode's events on their way to the terminal, with room for one of ours between two of them. */
export class EventStream extends Transform {
  private tail = '\n\n';
  private waiting = '';

  override _transform(chunk: Buffer, _encoding: string, done: () => void): void {
    this.push(chunk);
    this.tail = (this.tail + chunk.subarray(-2).toString('latin1')).slice(-2);
    this.say('');
    done();
  }

  say(event: string): void {
    this.waiting += event;
    if (this.tail !== '\n\n' || this.waiting === '') return;
    this.push(this.waiting);
    this.waiting = '';
  }
}

// OpenCode's terminal shows the message of this error in a notice.
function refuse(answer: ServerResponse, message: string, status = 400, tag = 'InvalidRequestError'): void {
  answer.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify({ _tag: tag, message }));
}

async function collect(incoming: IncomingMessage): Promise<Buffer | undefined> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of incoming as AsyncIterable<Buffer>) {
    size += chunk.length;
    if (size > MAX_BODY) return undefined;
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

function parsed(body: Buffer): Record<string, unknown> {
  try {
    const value: unknown = JSON.parse(body.toString('utf8'));
    return value !== null && typeof value === 'object' ? value as Record<string, unknown> : {};
  } catch { return {}; }
}
