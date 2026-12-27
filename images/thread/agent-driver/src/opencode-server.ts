import { randomBytes } from 'node:crypto';
import { spawn } from 'node:child_process';
import type { ChildProcess } from 'node:child_process';
import { createInterface } from 'node:readline';
import type { Message, Page } from './opencode-history.ts';
import { openCodeBinary, OPENCODE_UNAVAILABLE } from './opencode.ts';
import { AgentUnavailableError } from './claude-sdk.ts';

// `opencode serve --stdio`: a server of the driver's own, on loopback with a random port and password. It ends
// when its stdin closes, so also when the driver is killed (OS5c-2 plan, way B).

export type ServerEvent = { type: string; data: Record<string, unknown> };
export class ServerError extends Error {
  readonly status: number;
  constructor(status: number, message: string) { super(message); this.name = 'ServerError'; this.status = status; }
}

const START_MS = 60_000;
const CALL_MS = 30_000;
const PAGE = 200;

export async function startServer(cwd: string, env: NodeJS.ProcessEnv): Promise<OpenCodeServer> {
  const password = randomBytes(32).toString('hex');
  const child = spawn(openCodeBinary(), ['serve', '--stdio', '--port', '0'], {
    cwd, env: { ...env, OPENCODE_SERVER_PASSWORD: password }, stdio: ['pipe', 'pipe', 'ignore'],
  });
  child.stdin!.on('error', () => {});
  let spawned = false;
  child.once('spawn', () => { spawned = true; });
  const closed = new Promise<string>(resolve => {
    child.on('error', () => { if (!spawned) resolve('not started'); });
    child.on('exit', (code, signal) => resolve(signal ? `signal ${signal}` : `code ${code}`));
  });
  let timer: NodeJS.Timeout | undefined;
  try {
    const url = await Promise.race([
      address(child),
      closed.then(reason => {
        if (!spawned) throw new AgentUnavailableError(OPENCODE_UNAVAILABLE);
        throw new Error(`OpenCode ended before it was ready (${reason})`);
      }),
      new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error('OpenCode did not start in time')), START_MS); }),
    ]);
    return new OpenCodeServer(child, closed, url, `Basic ${Buffer.from(`opencode:${password}`).toString('base64')}`);
  } catch (error) {
    child.kill('SIGKILL');
    throw error;
  } finally { clearTimeout(timer); }
}

/** The first line it prints: `{"url":"http://127.0.0.1:PORT",...}`. Later output is read and dropped. */
function address(child: ChildProcess): Promise<string> {
  return new Promise(resolve => {
    createInterface({ input: child.stdout!, crlfDelay: Infinity }).on('line', line => {
      try {
        const url: unknown = JSON.parse(line).url;
        if (typeof url === 'string') resolve(url.replace(/\/$/, ''));
      } catch { /* not the address */ }
    });
  });
}

export class OpenCodeServer {
  /** Resolves when the process ended, with a short reason (never its output). */
  readonly closed: Promise<string>;
  readonly url: string;
  readonly authorization: string;
  private child: ChildProcess;
  private ended = false;
  private abort = new AbortController();

  constructor(child: ChildProcess, closed: Promise<string>, url: string, authorization: string) {
    this.child = child;
    this.closed = closed;
    this.url = url;
    this.authorization = authorization;
    void closed.then(() => { this.ended = true; this.abort.abort(); });
  }

  async call(method: string, path: string, body?: unknown): Promise<unknown> {
    const response = await fetch(this.url + path, { method, signal: AbortSignal.any([this.abort.signal, AbortSignal.timeout(CALL_MS)]),
      headers: { authorization: this.authorization, ...(body === undefined ? {} : { 'content-type': 'application/json' }) },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
    const text = await response.text();
    let value: unknown;
    try { value = text ? JSON.parse(text) : undefined; } catch { value = undefined; }
    if (!response.ok) {
      const message = (value as { message?: unknown } | undefined)?.message;
      throw new ServerError(response.status, typeof message === 'string' && message ? message : `OpenCode answered ${response.status}`);
    }
    return value;
  }

  /** The `data` of an answer. */
  async data<T>(method: string, path: string, body?: unknown): Promise<T> {
    return (await this.call(method, path, body) as { data: T }).data;
  }

  messages(session: string): Page {
    return async cursor => {
      const answer = await this.call('GET', `/api/session/${session}/message?limit=${PAGE}&${cursor ? `cursor=${encodeURIComponent(cursor)}` : 'order=desc'}`) as
        { data: Message[]; cursor?: { next?: string | null } };
      return { data: answer.data, ...(answer.cursor?.next ? { next: answer.cursor.next } : {}) };
    };
  }

  /** Follows the live events until the server ends; a dropped stream is opened again. `handler` also hears each (re)connection. */
  async follow(handler: (event: ServerEvent) => void): Promise<void> {
    while (!this.ended) {
      try {
        const response = await fetch(`${this.url}/api/event`, { headers: { authorization: this.authorization }, signal: this.abort.signal });
        if (response.ok && response.body) await read(response.body, handler);
      } catch { /* opened again below */ }
      if (!this.ended) await new Promise(resolve => setTimeout(resolve, 250));
    }
  }

  /** Ends the process: its stdin, then SIGTERM, then SIGKILL. */
  async close(): Promise<void> {
    if (this.ended) return;
    this.child.stdin?.end();
    const term = setTimeout(() => this.child.kill('SIGTERM'), 1000);
    const kill = setTimeout(() => this.child.kill('SIGKILL'), 3000);
    await this.closed;
    clearTimeout(term);
    clearTimeout(kill);
  }
}

async function read(body: ReadableStream<Uint8Array>, handler: (event: ServerEvent) => void): Promise<void> {
  const decoder = new TextDecoder();
  let rest = '';
  for await (const chunk of body) {
    const lines = (rest + decoder.decode(chunk, { stream: true })).split('\n');
    rest = lines.pop()!;
    for (const line of lines) {
      if (!line.startsWith('data:')) continue;
      let event: { type?: unknown; data?: unknown };
      try { event = JSON.parse(line.slice(5)); } catch { continue; }
      if (typeof event.type === 'string') handler({ type: event.type, data: (event.data ?? {}) as Record<string, unknown> });
    }
  }
}
