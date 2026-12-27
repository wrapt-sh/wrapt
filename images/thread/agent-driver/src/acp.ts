import { spawn } from 'node:child_process';
import type { ChildProcess } from 'node:child_process';
import { createInterface } from 'node:readline';

// A minimal Agent Client Protocol client (agentclientprotocol.com): JSON-RPC 2.0, one JSON object
// per line over the agent's stdio. Only what the OpenCode adapter uses (ADR-0118 OS5c-1): it offers
// the agent no `fs`, `terminal` or elicitation methods, so the agent never asks for them.

export type AcpRequestHandler = (method: string, params: unknown) => Promise<unknown>;
export type AcpNotificationHandler = (method: string, params: unknown) => void;

/** The connection the adapter talks through; tests pass an in-memory fake. */
export interface AcpPeer {
  request(method: string, params: unknown): Promise<unknown>;
  notify(method: string, params: unknown): void;
  /** Requests from the agent (`session/request_permission`); an unknown method is refused. */
  onRequest(handler: AcpRequestHandler): void;
  /** Notifications from the agent (`session/update`). */
  onNotification(handler: AcpNotificationHandler): void;
  /** Resolves when the agent's process ended, with a short reason (never its output). */
  readonly closed: Promise<string>;
  close(): Promise<void>;
}

export type AcpSpawnOptions = { command: string; args: string[]; cwd: string; env: NodeJS.ProcessEnv };
export type AcpConnect = (options: AcpSpawnOptions) => AcpPeer;

/** A JSON-RPC error from the agent, or one of the local codes below. */
export class AcpError extends Error {
  readonly code: number;
  readonly data: unknown;
  constructor(code: number, message: string, data?: unknown) {
    super(message);
    this.name = 'AcpError';
    this.code = code;
    this.data = data;
  }
}

/** The agent's process could not be started at all (no such binary, not executable). */
export const NOT_STARTED = -32098;
/** The agent's process ended while a request was waiting. */
export const ENDED = -32099;
const METHOD_NOT_FOUND = -32601;

// A line longer than this is dropped unread (the replayed history of a long session stays below it).
const MAX_LINE_CHARS = 16 * 1024 * 1024;

/** Spawns the agent and speaks ACP over its stdio; its stderr is not read (it may carry content). */
export const spawnAcp: AcpConnect = ({ command, args, cwd, env }) => new ChildPeer(spawn(command, args, {
  cwd, env, stdio: ['pipe', 'pipe', 'ignore'],
}));

class ChildPeer implements AcpPeer {
  readonly closed: Promise<string>;
  private child: ChildProcess;
  private next = 0;
  private spawned = false;
  private pending = new Map<number, { resolve: (value: unknown) => void; reject: (error: Error) => void }>();
  private requests: AcpRequestHandler = async method => { throw new AcpError(METHOD_NOT_FOUND, `Method not found: ${method}`); };
  private notifications: AcpNotificationHandler = () => {};
  private ended = false;

  constructor(child: ChildProcess) {
    this.child = child;
    child.once('spawn', () => { this.spawned = true; });
    this.closed = new Promise(resolve => {
      const done = (code: number, reason: string) => {
        if (this.ended) return;
        this.ended = true;
        for (const { reject } of this.pending.values()) reject(new AcpError(code, `OpenCode ended (${reason})`));
        this.pending.clear();
        resolve(reason);
      };
      // An `error` before `spawn` is a binary that could not run; the error text names only the path.
      child.on('error', () => done(this.spawned ? ENDED : NOT_STARTED, this.spawned ? 'process error' : 'not started'));
      child.on('exit', (code, signal) => done(ENDED, signal ? `signal ${signal}` : `code ${code}`));
    });
    createInterface({ input: child.stdout!, crlfDelay: Infinity }).on('line', line => this.line(line));
    child.stdin!.on('error', () => {});
  }

  onRequest(handler: AcpRequestHandler): void { this.requests = handler; }
  onNotification(handler: AcpNotificationHandler): void { this.notifications = handler; }

  request(method: string, params: unknown): Promise<unknown> {
    if (this.ended) return Promise.reject(new AcpError(ENDED, 'OpenCode is not running'));
    const id = ++this.next;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.write({ jsonrpc: '2.0', id, method, params });
    });
  }

  notify(method: string, params: unknown): void {
    if (!this.ended) this.write({ jsonrpc: '2.0', method, params });
  }

  async close(): Promise<void> {
    if (this.ended) return;
    this.child.stdin?.end();
    this.child.kill('SIGTERM');
    const timer = setTimeout(() => this.child.kill('SIGKILL'), 5000);
    await this.closed;
    clearTimeout(timer);
  }

  private write(message: unknown): void {
    if (this.child.stdin?.writable) this.child.stdin.write(JSON.stringify(message) + '\n');
  }

  private line(line: string): void {
    if (line.length === 0 || line.length > MAX_LINE_CHARS) return;
    let message: { id?: number | string | null; method?: unknown; params?: unknown; result?: unknown;
      error?: { code?: unknown; message?: unknown; data?: unknown } };
    try { message = JSON.parse(line); } catch { return; }
    if (message === null || typeof message !== 'object') return;
    if (typeof message.method === 'string') {
      const method = message.method;
      if (message.id === undefined || message.id === null) {
        this.notifications(method, message.params);
        return;
      }
      const id = message.id;
      this.requests(method, message.params).then(
        result => this.write({ jsonrpc: '2.0', id, result: result ?? null }),
        error => this.write({ jsonrpc: '2.0', id, error: error instanceof AcpError
          ? { code: error.code, message: error.message } : { code: -32603, message: 'Internal error' } }),
      );
      return;
    }
    if (typeof message.id !== 'number') return;
    const waiting = this.pending.get(message.id);
    if (!waiting) return;
    this.pending.delete(message.id);
    if (message.error) {
      const code = typeof message.error.code === 'number' ? message.error.code : -32603;
      const text = typeof message.error.message === 'string' ? message.error.message : 'OpenCode request failed';
      waiting.reject(new AcpError(code, text, message.error.data));
    } else waiting.resolve(message.result);
  }
}
