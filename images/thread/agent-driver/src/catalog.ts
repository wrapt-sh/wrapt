import { spawn } from 'node:child_process';
import type { ChildProcess, SpawnOptions } from 'node:child_process';
import { chmod, mkdir, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir as systemTmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import type { Options, SDKUserMessage } from '@anthropic-ai/claude-agent-sdk';
import { AcpError, ENDED, NOT_STARTED, spawnAcp } from './acp.ts';
import type { AcpConnect } from './acp.ts';
import { AgentUnavailableError, loadClaudeSdk } from './claude-sdk.ts';
import type { Effort } from './events.ts';
import { errorMessage } from './log.ts';
import { OPENCODE_ENV } from './opencode.ts';
import { InputQueue } from './queue.ts';

// The catalog mode (plan OS5b-1 D1): `node src/main.ts --catalog <claude|codex|opencode>` runs the agent's
// own model listing WITHOUT any account credential and prints one normalised JSON line. Why no credential:
// Codex with a ChatGPT login can rotate the account's single-use refresh token while listing; none of the
// three listings can tell a bad sign-in; the account's own list is follow-up F1. Each agent runs with a
// minimal environment, a fresh private home that is removed afterwards, and a 45-second limit.

export const CATALOG_AGENTS = ['claude', 'codex', 'opencode'] as const;
export type CatalogAgent = typeof CATALOG_AGENTS[number];
export type CatalogModel = { id: string; label: string; efforts: Effort[]; default_effort: Effort | null; fast: boolean };
export type CatalogListing = { v: 1; agent: CatalogAgent; version: string | null; default_model: string | null; models: CatalogModel[] };
export type CatalogErrorCode = 'cli_not_found' | 'failed';
export type CatalogFailure = { v: 1; agent: CatalogAgent; error: { code: CatalogErrorCode; message: string } };
export type CatalogLine = CatalogListing | CatalogFailure;
/** What an agent listed, normalised but not yet bounded. */
export type Mapped = { default_model: string | null; models: CatalogModel[] };
export type RawListing = Mapped & { version: unknown };

/** The part of the SDK's `Query` the listing uses; tests pass a fake. */
export type CatalogQuery = AsyncIterable<unknown> & {
  supportedModels(): Promise<unknown[]>;
  initializationResult(): Promise<{ claude_code_version?: unknown }>;
  close(): void;
};
export type CatalogSdk = { query(params: { prompt: AsyncIterable<SDKUserMessage>; options: Options }): CatalogQuery };
export type SpawnProcess = (command: string, args: string[], options: SpawnOptions) => ChildProcess;
export type CatalogDeps = {
  /** The parent environment the minimal child environments are copied from (default `process.env`). */
  env?: Record<string, string | undefined>;
  /** Where the fresh homes are made (default the system's temporary directory). */
  tmpdir?: string;
  timeoutMs?: number;
  /** OpenCode: also the models of a model server on this computer (`--local`). */
  local?: boolean;
  /** Ends the listing early (the command line's SIGTERM). */
  signal?: AbortSignal;
  spawnProcess?: SpawnProcess;
  connectAcp?: AcpConnect;
  loadClaude?: () => Promise<CatalogSdk>;
};

export const EFFORTS: readonly Effort[] = ['low', 'medium', 'high', 'xhigh', 'max'];
export const MAX_MODELS = 300;
export const MAX_LINE_BYTES = 256 * 1024;
export const MAX_LABEL_CHARS = 80;
export const MAX_MESSAGE_CHARS = 300;
export const TIMEOUT_MS = 45_000;
const MODEL_ID = /^[A-Za-z0-9._/:-]{1,200}$/;
const VERSION = /^[0-9A-Za-z][0-9A-Za-z.+_-]{0,63}$/;
const MAX_PAGES = 50;
const MAX_LINE_CHARS = 16 * 1024 * 1024;
const CLIENT = { name: 'wrapt-agent-catalog', version: '0.0.0' };

/** OpenCode lists a vendor only when its key is present; it never checks the key while listing. */
export const PLACEHOLDER_KEY = 'wrapt-catalog-placeholder';
/** No sharing, and only Wrapt's two vendors even when the parent has another provider's variable. */
export const OPENCODE_CATALOG_CONFIG = '{"share":"disabled","enabled_providers":["anthropic","openai"]}';
const OPENCODE_VENDORS = new Set(['anthropic', 'openai']);
/**
 * The model servers on this computer that OpenCode finds by itself and that need no account (OS5d-1
 * D1). Listed with `--local` only: the thread image's catalog must not name this computer's models.
 * The server has the same list (`LOCAL_PROVIDERS` in `crates/modules/threads/impl/src/pool/mod.rs`).
 */
export const LOCAL_PROVIDERS: readonly string[] = ['ollama'];
/** OpenCode as a thread on a local model runs it (`openCodeEnvironment`): only the local providers, and no key. */
const OPENCODE_LOCAL_CONFIG = JSON.stringify({ share: 'disabled', enabled_providers: LOCAL_PROVIDERS });
/** Ollama runs a model with this ending on its own servers, so it is not on this computer. */
export const HOSTED = /[:-]cloud$/;

export const isCatalogAgent = (value: unknown): value is CatalogAgent =>
  typeof value === 'string' && (CATALOG_AGENTS as readonly string[]).includes(value);

class CatalogError extends Error {
  readonly code: CatalogErrorCode;
  constructor(code: CatalogErrorCode, message: string) {
    super(message);
    this.name = 'CatalogError';
    this.code = code;
  }
}

const notInstalled = (agent: CatalogAgent) => new CatalogError('cli_not_found', `${agent} is not installed on this computer`);

type Json = Record<string, unknown>;
const record = (value: unknown): Json => value !== null && typeof value === 'object' && !Array.isArray(value) ? value as Json : {};
const text = (value: unknown): string | undefined => typeof value === 'string' && value.length > 0 ? value : undefined;
const isEffort = (value: unknown): value is Effort => typeof value === 'string' && (EFFORTS as readonly string[]).includes(value);
/** Wrapt's efforts among `values`, lowest first; others (`ultra`, `none`, `minimal`, `default`) are dropped. */
const efforts = (values: unknown): Effort[] =>
  Array.isArray(values) ? EFFORTS.filter(effort => values.includes(effort)) : [];

// ---- mapping (plan D1) ----------------------------------------------------------------------------

/** Codex `model/list` rows: id `model`, label `displayName`, `defaultReasoningEffort`, `isDefault`; no fast mode yet. */
export function mapCodex(rows: unknown[]): Mapped {
  const models: CatalogModel[] = [];
  let defaultModel: string | null = null;
  for (const value of rows) {
    const row = record(value);
    const id = text(row.model);
    if (row.hidden === true || !id) continue;
    const list = efforts(Array.isArray(row.supportedReasoningEfforts)
      ? row.supportedReasoningEfforts.map(entry => record(entry).reasoningEffort) : []);
    const fallback = row.defaultReasoningEffort;
    models.push({ id, label: text(row.displayName) ?? id, efforts: list,
      default_effort: isEffort(fallback) && list.includes(fallback) ? fallback : null, fast: false });
    if (row.isDefault === true && defaultModel === null) defaultModel = id;
  }
  return { default_model: defaultModel, models };
}

/** "Opus 5.5 · Best for…" with display name "Opus" is "Opus 5.5"; otherwise the display name. */
function claudeLabel(row: Json): string | undefined {
  const name = text(row.displayName);
  const description = text(row.description);
  if (name && description?.startsWith(name)) return description.split(' · ')[0];
  return name;
}

/** Claude `supportedModels()` rows: an alias row is the model it resolves to; the `default` row only marks the default. */
export function mapClaude(rows: unknown[]): Mapped {
  const models = new Map<string, CatalogModel>();
  let defaultModel: string | null = null;
  for (const value of rows) {
    const row = record(value);
    const alias = text(row.value);
    if (alias === 'default') {
      defaultModel ??= text(row.resolvedModel) ?? null;
      continue;
    }
    const id = text(row.resolvedModel) ?? alias;
    if (!id) continue;
    const listed = efforts(row.supportedEffortLevels);
    const known = models.get(id);
    if (known) {
      known.efforts = EFFORTS.filter(effort => known.efforts.includes(effort) || listed.includes(effort));
      known.fast ||= row.supportsFastMode === true;
    } else {
      models.set(id, { id, label: claudeLabel(row) ?? id, efforts: listed, default_effort: null, fast: row.supportsFastMode === true });
    }
  }
  return { default_model: defaultModel !== null && models.has(defaultModel) ? defaultModel : null, models: [...models.values()] };
}

/** A select option's choices, ungrouped or grouped (ACP `SessionConfigSelectGroup`). */
function choices(configOptions: unknown, id: string): Json[] {
  const option = (Array.isArray(configOptions) ? configOptions : []).map(record).find(entry => entry.id === id);
  const list = Array.isArray(option?.options) ? option.options.map(record) : [];
  return list.flatMap(entry => Array.isArray(entry.options) ? entry.options.map(record) : [entry]);
}

/** Whether a `vendor/id` value is one Wrapt lists: its two vendors', and with `local` this computer's own. */
function listable(value: string, slash: number, local: boolean): boolean {
  const vendor = value.slice(0, slash);
  return OPENCODE_VENDORS.has(vendor) || (local && LOCAL_PROVIDERS.includes(vendor) && !HOSTED.test(value));
}

/** OpenCode's `model` option: `vendor/id` values of Wrapt's two vendors (and, with `local`, of this computer), with their names. */
export function openCodeModels(configOptions: unknown, local = false): { value: string; name: string }[] {
  return choices(configOptions, 'model').flatMap(entry => {
    const value = text(entry.value);
    const slash = value?.indexOf('/') ?? -1;
    if (!value || slash <= 0 || slash === value.length - 1 || !listable(value, slash, local)) return [];
    return [{ value, name: text(entry.name) ?? value }];
  });
}

/** The values of OpenCode's `effort` option (the current model's variants), none when it has none. */
export const openCodeEfforts = (configOptions: unknown): unknown[] => choices(configOptions, 'effort').map(entry => entry.value);

/** OpenCode models: the label is the name without its "Vendor / " prefix; no default effort, no fast mode. */
export function mapOpenCode(entries: { value: string; name: string; efforts: unknown[] }[]): Mapped {
  return { default_model: null, models: entries.map(entry => {
    const cut = entry.name.indexOf(' / ');
    return { id: entry.value, label: cut === -1 ? entry.name : entry.name.slice(cut + 3), efforts: efforts(entry.efforts),
      default_effort: null, fast: false };
  }) };
}

// ---- bounds (checked again by the server) -----------------------------------------------------------

function label(value: string, id: string): string {
  const clean = Array.from(value.replace(/[\u0000-\u001f\u007f]+/g, ' ').trim());
  return (clean.length > 0 ? clean : Array.from(id)).slice(0, MAX_LABEL_CHARS).join('').trimEnd();
}

/** Applies the bounds: valid unique ids, labels of 1 to 80 characters, at most 300 models, at least one. */
export function boundListing(agent: CatalogAgent, raw: RawListing): CatalogListing {
  const seen = new Set<string>();
  const models: CatalogModel[] = [];
  for (const model of raw.models) {
    if (!MODEL_ID.test(model.id) || seen.has(model.id)) continue;
    seen.add(model.id);
    const list = efforts(model.efforts);
    models.push({ id: model.id, label: label(model.label, model.id), efforts: list,
      default_effort: model.default_effort !== null && list.includes(model.default_effort) ? model.default_effort : null,
      fast: model.fast === true });
  }
  if (models.length > MAX_MODELS) throw new CatalogError('failed', `${agent} listed more than ${MAX_MODELS} models`);
  if (models.length === 0) throw new CatalogError('failed', `${agent} listed no models`);
  const version = typeof raw.version === 'string' && VERSION.test(raw.version.trim()) ? raw.version.trim() : null;
  const defaultModel = raw.default_model !== null && seen.has(raw.default_model) ? raw.default_model : null;
  return { v: 1, agent, version, default_model: defaultModel, models };
}

/** The line to print (no newline); a listing over 256 KiB becomes a failure. */
export function encodeCatalogLine(line: CatalogLine, maxBytes: number = MAX_LINE_BYTES): string {
  const encoded = JSON.stringify(line);
  if (Buffer.byteLength(encoded) <= maxBytes) return encoded;
  return JSON.stringify(failure(line.agent, new CatalogError('failed', `${line.agent} listed more than 256 KiB of models`)));
}

/**
 * A token, a key or a digest: a part of 16 characters or more (between `-`, `/` and `.`) with a digit or with both
 * cases. Model ids (`anthropic/claude-haiku-4-5-20251001`) and setting names have only short or one-case parts.
 */
const keyLike = (run: string) =>
  run.split(/[-/.]/).some(part => part.length >= 16 && (/\d/.test(part) || (/[a-z]/.test(part) && /[A-Z]/.test(part))));

/** One line of at most 300 characters, with no path and nothing that looks like a key. */
export function safeMessage(value: string): string {
  const line = value.split(/\r?\n/).find(part => part.trim()) ?? '';
  const cleaned = line
    .replace(/[\u0000-\u001f\u007f]+/g, ' ')
    .replace(/(^|[\s'"`(\[=:,])(?:~|\.{1,2})?\/[^\s'"`()\[\],;]*/g, '$1<path>')
    .replace(/\b(bearer|basic)\s+\S+/gi, '$1 <redacted>')
    .replace(/\b(api[_-]?key|access[_-]?token|refresh[_-]?token|token|secret|password|authorization)(\s*[:=]\s*)\S+/gi, '$1$2<redacted>')
    .replace(/\b(?:sk|pk|rk|ak)-[A-Za-z0-9_-]{6,}/g, '<redacted>')
    .replace(/[A-Za-z0-9+/=_.-]{16,}/g, run => keyLike(run) ? '<redacted>' : run)
    .replace(/\s+/g, ' ')
    .trim();
  return Array.from(cleaned).slice(0, MAX_MESSAGE_CHARS).join('').trimEnd();
}

function failure(agent: CatalogAgent, error: unknown): CatalogFailure {
  if (error instanceof CatalogError) return { v: 1, agent, error: { code: error.code, message: safeMessage(error.message) } };
  const detail = safeMessage(errorMessage(error));
  return { v: 1, agent, error: { code: 'failed', message: safeMessage(`${agent} could not list its models${detail ? `: ${detail}` : ''}`) } };
}

// ---- the listing --------------------------------------------------------------------------------

/** Cleanups run once, last first; one registered after the scope closed runs at once. */
class Scope {
  closed = false;
  private cleanups: (() => unknown)[] = [];

  defer(cleanup: () => unknown): void {
    if (this.closed) void Promise.resolve().then(cleanup).catch(() => {});
    else this.cleanups.push(cleanup);
  }

  /** A fresh private directory (0700), removed when the scope closes. */
  async tempDir(base: string): Promise<string> {
    const dir = await mkdtemp(join(base, 'wrapt-catalog-'));
    this.defer(() => rm(dir, { recursive: true, force: true }));
    await chmod(dir, 0o700);
    if (this.closed) throw new CatalogError('failed', 'the listing ended');
    return dir;
  }

  async close(): Promise<void> {
    this.closed = true;
    for (let cleanup = this.cleanups.pop(); cleanup; cleanup = this.cleanups.pop()) {
      try { await cleanup(); } catch { /* best effort */ }
    }
  }
}

type Context = { scope: Scope; env: Record<string, string | undefined>; base: string; deps: CatalogDeps };

/** Only these variables of the parent, when set: never a credential. */
function minimal(env: Record<string, string | undefined>, keys: string[]): Record<string, string> {
  const picked: Record<string, string> = {};
  for (const key of keys) {
    const value = env[key];
    if (value) picked[key] = value;
  }
  return picked;
}

const delay = (ms: number) => new Promise<void>(resolve => { setTimeout(resolve, ms).unref(); });

/** Runs one agent's listing; never throws. Temporary directories and child processes are always cleaned up. */
export async function listCatalog(agent: CatalogAgent, deps: CatalogDeps = {}): Promise<CatalogLine> {
  const scope = new Scope();
  const context: Context = { scope, env: deps.env ?? process.env, base: deps.tmpdir ?? systemTmpdir(), deps };
  const timeoutMs = deps.timeoutMs ?? TIMEOUT_MS;
  let timer: NodeJS.Timeout | undefined;
  let onAbort: (() => void) | undefined;
  try {
    const work = LISTERS[agent](context);
    work.catch(() => {});
    const limits = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new CatalogError('failed', `${agent} timed out listing its models`)), timeoutMs);
      onAbort = () => reject(new CatalogError('failed', `${agent} listing was stopped`));
      if (deps.signal?.aborted) onAbort();
      else deps.signal?.addEventListener('abort', onAbort, { once: true });
    });
    return boundListing(agent, await Promise.race([work, limits]));
  } catch (error) {
    return failure(agent, error);
  } finally {
    clearTimeout(timer);
    if (onAbort) deps.signal?.removeEventListener('abort', onAbort);
    await scope.close();
  }
}

const LISTERS: Record<CatalogAgent, (context: Context) => Promise<RawListing>> = {
  codex: listCodex, claude: listClaude, opencode: listOpenCode,
};

// ---- Codex: `codex app-server`, JSON lines (no `jsonrpc` field) -------------------------------------

/** Ends a child: its input first, then SIGTERM, then SIGKILL; waits a bounded time for it to exit. */
async function endChild(child: ChildProcess, exited: Promise<void>): Promise<void> {
  if (child.pid === undefined || child.exitCode !== null || child.signalCode !== null) return;
  child.stdin?.end();
  child.kill('SIGTERM');
  const kill = setTimeout(() => child.kill('SIGKILL'), 2000);
  await Promise.race([exited, delay(5000)]);
  clearTimeout(kill);
}

class JsonLines {
  private next = 0;
  private pending = new Map<number, { resolve: (value: unknown) => void; reject: (error: Error) => void }>();
  private ended: string | undefined;
  private child: ChildProcess;

  constructor(child: ChildProcess, exited: Promise<string>) {
    this.child = child;
    createInterface({ input: child.stdout!, crlfDelay: Infinity }).on('line', line => this.line(line));
    child.stdin!.on('error', () => {});
    void exited.then(reason => {
      this.ended = reason;
      for (const { reject } of this.pending.values()) reject(new Error(`codex ended (${reason})`));
      this.pending.clear();
    });
  }

  request(method: string, params: unknown): Promise<unknown> {
    if (this.ended) return Promise.reject(new Error(`codex ended (${this.ended})`));
    const id = ++this.next;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.child.stdin!.write(JSON.stringify({ id, method, params }) + '\n');
    });
  }

  notify(method: string): void {
    if (!this.ended) this.child.stdin!.write(JSON.stringify({ method }) + '\n');
  }

  // Notifications and requests from the server are ignored: the listing needs neither.
  private line(line: string): void {
    if (line.length === 0 || line.length > MAX_LINE_CHARS) return;
    let message: Json;
    try { message = record(JSON.parse(line)); } catch { return; }
    if (message.method !== undefined || typeof message.id !== 'number') return;
    const waiting = this.pending.get(message.id);
    if (!waiting) return;
    this.pending.delete(message.id);
    if (message.error !== undefined) waiting.reject(new Error(text(record(message.error).message) ?? 'request failed'));
    else waiting.resolve(message.result);
  }
}

async function listCodex({ scope, env, base, deps }: Context): Promise<RawListing> {
  const root = await scope.tempDir(base);
  const home = join(root, 'codex-home');
  await mkdir(home, { mode: 0o700 });
  // A fresh CODEX_HOME holds no auth.json, and Codex keys its keyring entry by this path, so no
  // sign-in is found: the CLI's bundled catalog, never the account's (and never a token refresh).
  const child = (deps.spawnProcess ?? spawn)(env.WRAPT_CODEX_BINARY || '/usr/local/bin/codex', ['app-server'], {
    cwd: root, env: { ...minimal(env, ['PATH', 'HOME', 'TMPDIR', 'LANG']), CODEX_HOME: home }, stdio: ['pipe', 'pipe', 'ignore'],
  });
  const exited = new Promise<string>(resolve => child.once('exit', (code, signal) => resolve(signal ? `signal ${signal}` : `code ${code}`)));
  scope.defer(() => endChild(child, exited.then(() => {})));
  await new Promise<void>((resolve, reject) => {
    child.once('spawn', resolve);
    // An error before `spawn` is a binary that is missing or cannot start; its text names the path.
    child.once('error', () => reject(notInstalled('codex')));
  });
  child.on('error', () => {});
  const rpc = new JsonLines(child, exited);
  const init = record(await rpc.request('initialize', { clientInfo: CLIENT }));
  rpc.notify('initialized');
  const rows: unknown[] = [];
  let cursor: string | undefined;
  for (let page = 0; ; page++) {
    // Visible models only: no `includeHidden`.
    const result = record(await rpc.request('model/list', cursor ? { cursor } : {}));
    if (!Array.isArray(result.data)) throw new CatalogError('failed', 'codex answered model/list without models');
    rows.push(...result.data);
    if (rows.length > MAX_MODELS) throw new CatalogError('failed', `codex listed more than ${MAX_MODELS} models`);
    cursor = text(result.nextCursor);
    if (!cursor) break;
    if (page + 1 >= MAX_PAGES) throw new CatalogError('failed', 'codex listed too many pages of models');
  }
  // The user agent starts with `<client name>/<codex version>`.
  const version = /^[^/\s]+\/(\S+)/.exec(text(init.userAgent) ?? '')?.[1];
  return { version, ...mapCodex(rows) };
}

// ---- Claude Code: the SDK's `supportedModels()`, no prompt ------------------------------------------

function claudeFailure(error: unknown): unknown {
  const failed = record(error);
  if (failed.errorClass === 'executable_not_found' || (failed.errorClass === 'executable_launch_failed' && failed.code === 'ENOENT')) {
    return notInstalled('claude');
  }
  return error;
}

async function listClaude({ scope, env, base, deps }: Context): Promise<RawListing> {
  let sdk: CatalogSdk;
  try { sdk = await (deps.loadClaude ?? loadClaudeSdk)(); }
  catch (error) {
    if (error instanceof AgentUnavailableError) throw notInstalled('claude');
    throw error;
  }
  const root = await scope.tempDir(base);
  const home = join(root, 'home');
  const cwd = join(root, 'work');
  await mkdir(home, { mode: 0o700 });
  await mkdir(cwd, { mode: 0o700 });
  // The SDK sends the CLI's `initialize` at construction and `supportedModels()` reads its answer: the
  // input never yields, so no prompt and no Messages API call. The environment replaces the CLI's
  // whole environment (the SDK does not merge it): no OAuth token, API key, auth token or base URL.
  const input = new InputQueue<SDKUserMessage>();
  let query: CatalogQuery;
  try {
    query = sdk.query({ prompt: input, options: {
      cwd, pathToClaudeCodeExecutable: env.WRAPT_CLAUDE_BINARY || '/usr/local/bin/claude',
      env: { ...minimal(env, ['PATH', 'LANG', 'TMPDIR']), HOME: home, DISABLE_AUTOUPDATER: '1' },
      permissionMode: 'default', settingSources: [],
    } });
  } catch (error) {
    input.close();
    throw claudeFailure(error);
  }
  // Nothing arrives without a prompt; reading lets the stream end when the CLI exits.
  const drained = (async () => { try { for await (const _message of query) { /* none */ } } catch { /* reported below */ } })();
  scope.defer(async () => {
    query.close();
    await Promise.race([drained, delay(3000)]);
  });
  scope.defer(() => input.close());
  try {
    const rows = await query.supportedModels();
    const init = await query.initializationResult();
    return { version: init.claude_code_version, ...mapClaude(Array.isArray(rows) ? rows : []) };
  } catch (error) {
    throw claudeFailure(error);
  }
}

// ---- OpenCode: `opencode acp`, its session's config options ---------------------------------------

type OpenCodeEntry = { value: string; name: string; efforts: unknown[] };

/**
 * OpenCode's models: Wrapt's two vendors', and with `--local` this computer's own (OS5d-1 D1). Those
 * come from a session of their own, with no key and only the local providers, as a thread on one runs
 * OpenCode: with the vendors' keys set, OpenCode 2.4.6 often builds its first session before it has
 * found Ollama, and that session lists the vendors only. A failed local
 * session fails the listing, so the server keeps the list it has.
 */
async function listOpenCode(context: Context): Promise<RawListing> {
  const vendors = await openCodeSession(context, false);
  if (context.deps.local !== true) return { version: vendors.version, ...mapOpenCode(vendors.entries) };
  const local = await openCodeSession(context, true);
  return { version: vendors.version, ...mapOpenCode([...vendors.entries, ...local.entries]) };
}

/** One `opencode acp` session's models with their efforts: the vendors' (placeholder keys), or with `local` this computer's (no key). */
async function openCodeSession({ scope, env, base, deps }: Context, local: boolean): Promise<{ version: unknown; entries: OpenCodeEntry[] }> {
  const root = await scope.tempDir(base);
  const home = join(root, 'home');
  const cwd = join(root, 'work');
  await mkdir(home, { mode: 0o700 });
  await mkdir(cwd, { mode: 0o700 });
  const peer = (deps.connectAcp ?? spawnAcp)({
    command: env.WRAPT_OPENCODE_BINARY || '/usr/local/bin/opencode', args: ['acp'], cwd,
    env: {
      ...minimal(env, ['PATH', 'TMPDIR', 'LANG']), ...OPENCODE_ENV, OPENCODE_CONFIG_CONTENT: local ? OPENCODE_LOCAL_CONFIG : OPENCODE_CATALOG_CONFIG,
      ...(local ? {} : { ANTHROPIC_API_KEY: PLACEHOLDER_KEY, OPENAI_API_KEY: PLACEHOLDER_KEY }),
      HOME: home, XDG_CONFIG_HOME: join(home, '.config'), XDG_DATA_HOME: join(home, '.local', 'share'),
      XDG_CACHE_HOME: join(home, '.cache'), XDG_STATE_HOME: join(home, '.local', 'state'),
    },
  });
  scope.defer(() => peer.close());
  try {
    const init = record(await peer.request('initialize', {
      protocolVersion: 1,
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
      clientInfo: CLIENT,
    }));
    const session = record(await peer.request('session/new', { cwd, mcpServers: [] }));
    const sessionId = text(session.sessionId);
    if (!sessionId) throw new CatalogError('failed', 'opencode did not name its session');
    const offered = openCodeModels(session.configOptions, local);
    const listed = local ? offered.filter(option => !OPENCODE_VENDORS.has(option.value.slice(0, option.value.indexOf('/')))) : offered;
    if (listed.length > MAX_MODELS) throw new CatalogError('failed', `opencode listed more than ${MAX_MODELS} models`);
    const entries: OpenCodeEntry[] = [];
    for (const option of listed) {
      // OpenCode 2.4.6 answers `session/set_config_option` with the session's whole `configOptions`
      // (packages/cli/src/acp/service.ts, and checked against the pinned binary on 2026-12-10: all 90
      // answers carried them); its `effort` option then lists the selected model's variants, and is
      // absent for a model without any.
      let answer: Json;
      try {
        answer = record(await peer.request('session/set_config_option', { sessionId, configId: 'model', value: option.value }));
      } catch (error) {
        if (error instanceof AcpError && (error.code === NOT_STARTED || error.code === ENDED)) throw error;
        continue; // A model OpenCode will not select is not offered.
      }
      entries.push({ ...option, efforts: openCodeEfforts(answer.configOptions) });
    }
    await peer.close(); // One OpenCode at a time: the local session starts after this one ends.
    return { version: record(init.agentInfo).version, entries };
  } catch (error) {
    if (error instanceof AcpError && error.code === NOT_STARTED) throw notInstalled('opencode');
    throw error;
  }
}
