import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { TestContext } from 'node:test';
import { spawn } from 'node:child_process';
import type { SpawnOptions } from 'node:child_process';
import { chmod, mkdtemp, readdir, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { AgentUnavailableError } from '../src/claude-sdk.ts';
import {
  boundListing, encodeCatalogLine, listCatalog, mapClaude, mapCodex, mapOpenCode, openCodeEfforts, openCodeModels,
  safeMessage, MAX_MODELS, OPENCODE_CATALOG_CONFIG, PLACEHOLDER_KEY,
} from '../src/catalog.ts';
import type { CatalogDeps, CatalogLine, CatalogListing, CatalogSdk } from '../src/catalog.ts';

// Plan OS5b-1 D1 and task 1. The fixtures are the pinned agents' own answers, recorded in throwaway
// containers with no login and no real key (Codex 0.163.0, Claude Agent SDK 0.3.304 with Claude Code
// 2.1.304, OpenCode 2.4.6). The fake agents below are small node scripts; every key is fictional.

const json = async <T>(name: string): Promise<T> =>
  JSON.parse(await readFile(new URL(`fixtures/catalog/${name}`, import.meta.url), 'utf8')) as T;
type CodexPage = { data: Record<string, unknown>[]; nextCursor: string | null };
type OpenCodeCapture = { initialize: Record<string, unknown>; session_new: { configOptions: unknown[] };
  efforts: Record<string, string[] | null> };
const ALL = ['low', 'medium', 'high', 'xhigh', 'max'];

// A credential of every kind the parent might hold; none may reach a listing agent.
const CREDENTIALS: Record<string, string> = {
  CLAUDE_CODE_OAUTH_TOKEN: 'fictional-oauth-token', ANTHROPIC_API_KEY: 'fictional-anthropic-key',
  ANTHROPIC_AUTH_TOKEN: 'fictional-auth-token', ANTHROPIC_BASE_URL: 'https://llm.example',
  OPENAI_API_KEY: 'fictional-openai-key', CODEX_API_KEY: 'fictional-codex-key',
  OPENROUTER_API_KEY: 'fictional-openrouter-key', WRAPT_TOKEN: 'fictional-wrapt-token',
};

async function scratch(t: TestContext): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), 'wrapt-catalog-test-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

/** An executable node script (CommonJS) that stands in for an agent binary. */
async function fakeBinary(dir: string, name: string, body: string): Promise<string> {
  const path = join(dir, name);
  await writeFile(path, `#!${process.execPath}\n'use strict';\n${body}`);
  await chmod(path, 0o755);
  return path;
}

/** The parent environment of a listing: the test's PATH, the binaries, and credentials that must not pass. */
function parentEnv(extra: Record<string, string> = {}): Record<string, string> {
  return { PATH: process.env.PATH ?? '', LANG: 'C.UTF-8', HOME: '/home/fictional', ...CREDENTIALS, ...extra };
}

const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

// ---- mapping ----------------------------------------------------------------------------------------

test('Codex model/list maps to the catalog: hidden dropped, ultra dropped, default, efforts, no fast', async () => {
  const page = await json<CodexPage>('codex-model-list.json');
  assert.equal(page.data.length, 11);
  const mapped = mapCodex(page.data);
  assert.deepEqual(mapped.models.map(model => model.id), ['gpt-6.1-sol', 'gpt-6-astra', 'gpt-6-sol', 'gpt-6-luna',
    'gpt-5.6-sol', 'gpt-5.6-terra', 'gpt-5.6-luna', 'gpt-5.5']);
  assert.equal(mapped.default_model, 'gpt-6.1-sol');
  assert.deepEqual(mapped.models[0], { id: 'gpt-6.1-sol', label: 'GPT-6.1-Sol', efforts: ALL, default_effort: 'low', fast: false });
  assert.deepEqual(mapped.models.at(-1), { id: 'gpt-5.5', label: 'GPT-5.5', efforts: ['low', 'medium', 'high', 'xhigh'],
    default_effort: 'medium', fast: false });
  assert.ok(mapped.models.every(model => !model.efforts.includes('ultra' as never) && model.fast === false));
});

test('Codex default effort outside the set, or not offered by the model, is null', () => {
  const mapped = mapCodex([
    { model: 'gpt-fictional-a', displayName: 'A', supportedReasoningEfforts: [{ reasoningEffort: 'ultra' }, { reasoningEffort: 'high' }],
      defaultReasoningEffort: 'ultra', isDefault: false },
    { model: 'gpt-fictional-b', displayName: 'B', supportedReasoningEfforts: [{ reasoningEffort: 'high' }],
      defaultReasoningEffort: 'low' },
    { model: 'gpt-fictional-c', displayName: 'C', supportedReasoningEfforts: [{ reasoningEffort: 'minimal' }, { reasoningEffort: 'none' }] },
  ]);
  assert.deepEqual(mapped.models.map(model => [model.efforts, model.default_effort]), [[['high'], null], [['high'], null], [[], null]]);
  assert.equal(mapped.default_model, null);
});

test('Claude supportedModels maps to the catalog: aliases merged into resolvedModel, the default row, labels, fast', async () => {
  const rows = await json<Record<string, unknown>[]>('claude-supported-models.json');
  assert.equal(rows.length, 5);
  const mapped = mapClaude(rows);
  assert.equal(mapped.default_model, 'claude-opus-5-5');
  assert.deepEqual(mapped.models, [
    { id: 'claude-opus-5-5', label: 'Opus 5.5', efforts: ALL, default_effort: null, fast: true },
    { id: 'claude-fable-5-1', label: 'Fable 5.1', efforts: ALL, default_effort: null, fast: false },
    { id: 'claude-sonnet-5-5', label: 'Sonnet 5.5', efforts: ALL, default_effort: null, fast: false },
    { id: 'claude-haiku-5-5', label: 'Haiku 5.5', efforts: ALL, default_effort: null, fast: false },
  ]);
});

test('Claude rows: an alias and its explicit id merge in first order; no resolvedModel uses value; label falls back', () => {
  const mapped = mapClaude([
    { value: 'claude-sonnet-5-5', displayName: 'Sonnet 5.5', description: 'Explicit row', supportedEffortLevels: ['low'] },
    { value: 'default', resolvedModel: 'claude-sonnet-5-5', displayName: 'Default (recommended)', description: 'Use the default model' },
    { value: 'opus', resolvedModel: 'claude-opus-5-5', displayName: 'Opus', description: 'Opus 5.5 · Best', supportedEffortLevels: ['high'] },
    { value: 'sonnet', resolvedModel: 'claude-sonnet-5-5', displayName: 'Sonnet', description: 'Sonnet 5.5 · Efficient',
      supportedEffortLevels: ['max', 'high'], supportsFastMode: true },
    { value: 'claude-opus-5-5', displayName: 'Opus (pinned)', description: 'Opus 5.5 pinned', supportedEffortLevels: ['low'] },
  ]);
  assert.equal(mapped.default_model, 'claude-sonnet-5-5');
  assert.deepEqual(mapped.models, [
    { id: 'claude-sonnet-5-5', label: 'Sonnet 5.5', efforts: ['low', 'high', 'max'], default_effort: null, fast: true },
    { id: 'claude-opus-5-5', label: 'Opus 5.5', efforts: ['low', 'high'], default_effort: null, fast: false },
  ]);
});

test('Claude default row that resolves to no listed model marks no default', () => {
  const mapped = mapClaude([
    { value: 'default', resolvedModel: 'claude-fictional-9', displayName: 'Default', description: 'x' },
    { value: 'haiku', resolvedModel: 'claude-haiku-5-5', displayName: 'Haiku', description: 'Haiku 5.5 · Fastest' },
  ]);
  assert.equal(mapped.default_model, null);
  assert.deepEqual(mapped.models.map(model => model.id), ['claude-haiku-5-5']);
});

test('OpenCode configOptions map to the catalog: vendor filter, label prefix, per-model efforts, none dropped', async () => {
  const capture = await json<OpenCodeCapture>('opencode-acp.json');
  const listed = openCodeModels([...capture.session_new.configOptions, { id: 'unrelated', options: [] }]);
  assert.equal(listed.length, 90);
  const entries = listed.map(option => ({ ...option, efforts: capture.efforts[option.value] ?? [] }));
  const mapped = mapOpenCode(entries);
  assert.equal(mapped.default_model, null);
  const ids = mapped.models.map(model => model.id);
  assert.equal(ids.filter(id => id.startsWith('anthropic/')).length, 17);
  assert.equal(ids.filter(id => id.startsWith('openai/')).length, 73);
  for (const id of ['anthropic/claude-opus-5-5', 'anthropic/claude-sonnet-5-5', 'openai/gpt-6.1-sol']) assert.ok(ids.includes(id), id);
  assert.deepEqual(mapped.models.find(model => model.id === 'anthropic/claude-opus-5-5'),
    { id: 'anthropic/claude-opus-5-5', label: 'Claude Opus 5.5', efforts: ALL, default_effort: null, fast: false });
  // `none` and `default` are not Wrapt efforts; a model without an effort option has none.
  assert.deepEqual(mapped.models.find(model => model.id === 'anthropic/claude-haiku-4-5')!.efforts, ['high', 'max']);
  const withoutEffort = Object.entries(capture.efforts).filter(([, values]) => values === null).map(([id]) => id);
  assert.equal(withoutEffort.length, 3);
  for (const id of withoutEffort) assert.deepEqual(mapped.models.find(model => model.id === id)!.efforts, []);
  assert.ok(mapped.models.every(model => !model.label.includes(' / ')));
});

test('OpenCode vendors other than anthropic and openai are not listed; grouped options are read too', () => {
  const listed = openCodeModels([{ id: 'model', type: 'select', currentValue: 'openrouter/x', options: [
    { value: 'openrouter/fictional-model', name: 'OpenRouter / Fictional' },
    { group: 'anthropic', name: 'Anthropic', options: [{ value: 'anthropic/claude-opus-5-5', name: 'Anthropic / Claude Opus 5.5' }] },
    { value: 'openai/gpt-6.1-sol', name: 'OpenAI / GPT-6.1 Sol' },
    { value: 'anthropic', name: 'no model part' },
  ] }]);
  assert.deepEqual(listed, [
    { value: 'anthropic/claude-opus-5-5', name: 'Anthropic / Claude Opus 5.5' },
    { value: 'openai/gpt-6.1-sol', name: 'OpenAI / GPT-6.1 Sol' },
  ]);
  assert.deepEqual(openCodeEfforts([{ id: 'effort', options: [{ value: 'none' }, { value: 'xhigh' }, { value: 'low' }, { value: 'default' }] }]),
    ['none', 'xhigh', 'low', 'default']);
  assert.deepEqual(openCodeEfforts([{ id: 'mode', options: [] }]), []);
});

// ---- bounds -------------------------------------------------------------------------------------------

const model = (id: string, label = id) => ({ id, label, efforts: ['low' as const], default_effort: null, fast: false });

test('bounds: bad ids dropped, duplicates dropped, labels trimmed to 80 (empty is the id), default kept only when listed', () => {
  const long = 'x'.repeat(201);
  const listing = boundListing('codex', { version: '0.163.0', default_model: 'bad id', models: [
    model('ok/id:1.2-a_b', `  ${'L'.repeat(100)}  `), model('bad id'), model(long), model('ok/id:1.2-a_b', 'again'),
    model('emoji-label', '\u0007 '), model('é-not-ascii'),
  ] });
  assert.deepEqual(listing.models.map(entry => [entry.id, entry.label]), [['ok/id:1.2-a_b', 'L'.repeat(80)], ['emoji-label', 'emoji-label']]);
  assert.equal(listing.default_model, null);
  assert.equal(listing.version, '0.163.0');
  assert.equal(boundListing('codex', { version: 'not a version; rm -rf', default_model: null, models: [model('a')] }).version, null);
});

test('bounds: more than 300 models, or none, is a failure', () => {
  const many = Array.from({ length: MAX_MODELS + 1 }, (_, i) => model(`m-${i}`));
  assert.throws(() => boundListing('opencode', { version: '2.4.6', default_model: null, models: many }),
    (error: Error & { code?: string }) => error.code === 'failed' && /more than 300 models/.test(error.message));
  assert.equal(boundListing('opencode', { version: '2.4.6', default_model: null, models: many.slice(1) }).models.length, 300);
  assert.throws(() => boundListing('claude', { version: '2.1.304', default_model: null, models: [model('bad id')] }),
    (error: Error & { code?: string }) => error.code === 'failed' && /no models/.test(error.message));
});

test('bounds: a line over 256 KiB becomes a failure line', () => {
  const listing: CatalogListing = { v: 1, agent: 'codex', version: '0.163.0', default_model: null, models: [model('a', 'A')] };
  assert.deepEqual(JSON.parse(encodeCatalogLine(listing)), listing);
  const encoded = encodeCatalogLine(listing, 64);
  assert.deepEqual(JSON.parse(encoded), { v: 1, agent: 'codex', error: { code: 'failed', message: 'codex listed more than 256 KiB of models' } });
  assert.equal(encoded.includes('\n'), false);
});

test('a failure message is one line, names no path and redacts anything that looks like a key', () => {
  // Built from parts so the repository's secret scan sees no key-shaped literal (all values are fictional).
  const assignment = ['api', '_key=', 'fictional123456'].join('');
  const message = safeMessage('Claude Code native binary not found at /opt/secret/claude.\nsecond line ' +
    `with sk-ant-api03-FICTIONALFICTIONALFICTIONAL and Bearer fictional.token.value and ${assignment} ` +
    `${'and a long tail '.repeat(40)}`);
  assert.equal(message.includes('\n'), false);
  assert.ok(!message.includes('/opt/secret'), message);
  assert.ok(message.length <= 300, String(message.length));
  const other = safeMessage('failed: token sk-ant-api03-FICTIONALFICTIONALFICTIONAL, Bearer fictional.token.value, ' +
    `${assignment}, eyJfictionalfictionalfictionalfictional`);
  for (const secret of ['sk-ant-api03', 'fictional.token.value', 'fictional123456', 'eyJfictional']) assert.ok(!other.includes(secret), other);
  assert.equal(safeMessage('model not found: anthropic/claude-x'), 'model not found: anthropic/claude-x');
  // Long model ids and setting names are not keys.
  assert.equal(safeMessage('model not found: anthropic/claude-haiku-4-5-20251001 (OPENCODE_DISABLE_MODELS_FETCH)'),
    'model not found: anthropic/claude-haiku-4-5-20251001 (OPENCODE_DISABLE_MODELS_FETCH)');
  assert.equal(safeMessage('digest 3f9a2c41d0e8b7a6c5d4e3f2a1b0c9d8e7f6 refused'), 'digest <redacted> refused');
});

// ---- Codex round trip -----------------------------------------------------------------------------

/** A fake `codex app-server`: JSON lines without `jsonrpc`; it records what it saw and its environment. */
async function fakeCodexServer(dir: string, pages: unknown[][], options: { hangOn?: string } = {}): Promise<{ binary: string; report: string }> {
  const report = join(dir, 'codex-report');
  const init = await json<unknown>('codex-initialize.json');
  const binary = await fakeBinary(dir, 'codex', `
const fs = require('node:fs');
const report = ${JSON.stringify(report)};
const pages = ${JSON.stringify(pages)};
const home = process.env.CODEX_HOME;
fs.writeFileSync(report + '.start', JSON.stringify({ pid: process.pid, argv: process.argv.slice(2), cwd: process.cwd(),
  env: process.env, homeMode: home ? fs.statSync(home).mode & 0o777 : null }));
const seen = [];
const out = message => process.stdout.write(JSON.stringify(message) + '\\n');
require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
  const message = JSON.parse(line);
  seen.push(message);
  fs.writeFileSync(report + '.seen', JSON.stringify(seen));
  if (message.method === ${JSON.stringify(options.hangOn ?? '')}) return;
  if (message.method === 'initialize') {
    out({ method: 'configWarning', params: { summary: 'Fictional warning' } });
    out({ id: message.id, result: ${JSON.stringify(init)} });
  } else if (message.method === 'model/list') {
    const page = Number((message.params && message.params.cursor) || 0);
    out({ method: 'remoteControl/status/changed', params: { status: 'disabled' } });
    out({ id: 'not-ours', result: {} });
    out({ id: message.id, result: { data: pages[page], nextCursor: page + 1 < pages.length ? String(page + 1) : null } });
  }
});
`);
  return { binary, report };
}

test('Codex round trip: initialize, initialized, model/list with paging, a fresh private CODEX_HOME, no credential', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const visible = (await json<CodexPage>('codex-model-list.json')).data.filter(row => row.hidden !== true);
  const { binary, report } = await fakeCodexServer(dir, [visible.slice(0, 5), visible.slice(5)]);
  const line = await listCatalog('codex', { env: parentEnv({ WRAPT_CODEX_BINARY: binary, TMPDIR: base }), tmpdir: base });
  assert.ok('models' in line, JSON.stringify(line));
  assert.equal(line.v, 1);
  assert.equal(line.agent, 'codex');
  assert.equal(line.version, '0.163.0');
  assert.equal(line.default_model, 'gpt-6.1-sol');
  assert.equal(line.models.length, 8);
  const seen = JSON.parse(await readFile(`${report}.seen`, 'utf8')) as Record<string, unknown>[];
  assert.deepEqual(seen.map(message => message.method), ['initialize', 'initialized', 'model/list', 'model/list']);
  assert.ok(seen.every(message => !('jsonrpc' in message)));
  assert.deepEqual(seen[0], { id: 1, method: 'initialize', params: { clientInfo: { name: 'wrapt-agent-catalog', version: '0.0.0' } } });
  assert.deepEqual(seen[1], { method: 'initialized' });
  assert.deepEqual(seen[2]!.params, {});
  assert.deepEqual(seen[3]!.params, { cursor: '1' });
  const started = JSON.parse(await readFile(`${report}.start`, 'utf8')) as { pid: number; argv: string[]; env: Record<string, string>; homeMode: number };
  assert.deepEqual(started.argv, ['app-server']);
  assert.deepEqual(Object.keys(started.env).filter(key => !key.startsWith('__CF')).sort(), ['CODEX_HOME', 'HOME', 'LANG', 'PATH', 'TMPDIR']);
  for (const key of Object.keys(CREDENTIALS)) assert.equal(started.env[key], undefined, key);
  assert.equal(started.homeMode, 0o700);
  assert.ok(started.env.CODEX_HOME!.startsWith(base));
  assert.equal(existsSync(started.env.CODEX_HOME!), false, 'CODEX_HOME is removed');
  assert.deepEqual(await readdir(base), []);
  assert.equal(alive(started.pid), false, 'the app-server is ended');
});

test('Codex: a missing binary is cli_not_found and names no path', async t => {
  const base = await scratch(t);
  const line = await listCatalog('codex', { env: parentEnv({ WRAPT_CODEX_BINARY: join(base, 'no-such-dir', 'codex') }), tmpdir: base });
  assert.deepEqual(line, { v: 1, agent: 'codex', error: { code: 'cli_not_found', message: 'codex is not installed on this computer' } });
  assert.deepEqual(await readdir(base), []);
});

test('Codex: a listing that does not answer in time fails as timed out; the process and its home are gone', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary, report } = await fakeCodexServer(dir, [[]], { hangOn: 'model/list' });
  // Long enough for the fake process to start on a busy machine.
  const line = await listCatalog('codex', { env: parentEnv({ WRAPT_CODEX_BINARY: binary }), tmpdir: base, timeoutMs: 2000 });
  assert.equal('error' in line && line.error.code, 'failed');
  assert.match('error' in line ? line.error.message : '', /timed out/);
  const started = JSON.parse(await readFile(`${report}.start`, 'utf8')) as { pid: number };
  assert.equal(alive(started.pid), false);
  assert.deepEqual(await readdir(base), []);
});

test('Codex: more than 300 models fails; an error answer fails with its one-line message', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const many = Array.from({ length: 301 }, (_, i) => ({ model: `gpt-fictional-${i}`, displayName: `M${i}`, supportedReasoningEfforts: [] }));
  const { binary } = await fakeCodexServer(dir, [many]);
  const line = await listCatalog('codex', { env: parentEnv({ WRAPT_CODEX_BINARY: binary }), tmpdir: base });
  assert.deepEqual(line, { v: 1, agent: 'codex', error: { code: 'failed', message: 'codex listed more than 300 models' } });
  const failing = await fakeBinary(dir, 'codex-failing', `
require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
  const message = JSON.parse(line);
  if (message.id !== undefined) process.stdout.write(JSON.stringify({ id: message.id, error: { code: -32600, message: 'Not initialized at /home/fictional/.codex' } }) + '\\n');
});`);
  const failed = await listCatalog('codex', { env: parentEnv({ WRAPT_CODEX_BINARY: failing }), tmpdir: base });
  assert.equal('error' in failed && failed.error.code, 'failed');
  assert.ok('error' in failed && !failed.error.message.includes('/home/fictional'), JSON.stringify(failed));
  assert.match('error' in failed ? failed.error.message : '', /^codex could not list its models: Not initialized at/);
  assert.deepEqual(await readdir(base), []);
});

// ---- OpenCode round trip --------------------------------------------------------------------------

/** A fake `opencode acp` serving the recorded catalog over JSON-RPC 2.0; it records its environment. */
async function fakeOpenCode(dir: string, extra = ''): Promise<{ binary: string; report: string }> {
  const report = join(dir, 'opencode-report');
  const data = join(dir, 'opencode-acp.json');
  await writeFile(data, JSON.stringify(await json<OpenCodeCapture>('opencode-acp.json')));
  const binary = await fakeBinary(dir, 'opencode', `
const fs = require('node:fs');
const report = ${JSON.stringify(report)};
const capture = JSON.parse(fs.readFileSync(${JSON.stringify(data)}, 'utf8'));
fs.writeFileSync(report + '.start', JSON.stringify({ pid: process.pid, argv: process.argv.slice(2), cwd: process.cwd(), env: process.env }));
const seen = [];
const out = message => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\\n');
const models = capture.session_new.configOptions.find(option => option.id === 'model');
const options = value => [{ ...models, currentValue: value },
  ...(capture.efforts[value] ? [{ id: 'effort', type: 'select', currentValue: 'default', options: capture.efforts[value].map(v => ({ value: v, name: v })) }] : []),
  { id: 'mode', type: 'select', currentValue: 'build', options: [{ value: 'build', name: 'Build' }] }];
${extra}
require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
  const message = JSON.parse(line);
  seen.push({ method: message.method, params: message.params });
  fs.writeFileSync(report + '.seen', JSON.stringify(seen));
  if (message.method === 'initialize') out({ id: message.id, result: capture.initialize });
  else if (message.method === 'session/new') {
    out({ method: 'session/update', params: { sessionId: 'ses_fictional0001', update: { sessionUpdate: 'available_commands_update', availableCommands: [] } } });
    out({ id: message.id, result: capture.session_new });
  } else if (message.method === 'session/set_config_option') {
    if (typeof refuse === 'function' && refuse(message.params.value)) out({ id: message.id, error: { code: -32602, message: 'Invalid params: model not found' } });
    else out({ id: message.id, result: { configOptions: options(message.params.value) } });
  }
});
`);
  return { binary, report };
}

test('OpenCode round trip: placeholder keys, Wrapt vendors only, a fresh HOME and XDG dirs, per-model efforts', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary, report } = await fakeOpenCode(dir);
  const line = await listCatalog('opencode', { env: parentEnv({ WRAPT_OPENCODE_BINARY: binary, TMPDIR: base }), tmpdir: base });
  assert.ok('models' in line, JSON.stringify(line));
  assert.equal(line.version, '2.4.6');
  assert.equal(line.default_model, null);
  assert.equal(line.models.length, 90);
  assert.deepEqual(line.models.find(entry => entry.id === 'openai/gpt-6.1-sol')!.label, 'GPT-6.1 Sol');
  const seen = JSON.parse(await readFile(`${report}.seen`, 'utf8')) as { method: string; params: Record<string, unknown> }[];
  assert.deepEqual(seen.slice(0, 2).map(message => message.method), ['initialize', 'session/new']);
  assert.deepEqual(seen[1]!.params.mcpServers, []);
  const switches = seen.slice(2);
  assert.equal(switches.length, 90);
  assert.ok(switches.every(message => message.method === 'session/set_config_option' && message.params.configId === 'model'
    && message.params.sessionId === 'ses_fictional0001'));
  const started = JSON.parse(await readFile(`${report}.start`, 'utf8')) as { pid: number; argv: string[]; cwd: string; env: Record<string, string> };
  assert.deepEqual(started.argv, ['acp']);
  const env = started.env;
  assert.equal(env.ANTHROPIC_API_KEY, PLACEHOLDER_KEY);
  assert.equal(env.OPENAI_API_KEY, PLACEHOLDER_KEY);
  assert.equal(env.OPENCODE_CONFIG_CONTENT, OPENCODE_CATALOG_CONFIG);
  assert.deepEqual(JSON.parse(OPENCODE_CATALOG_CONFIG), { share: 'disabled', enabled_providers: ['anthropic', 'openai'] });
  assert.equal(env.OPENCODE_DISABLE_AUTOUPDATE, '1');
  assert.equal(env.OPENCODE_DISABLE_MODELS_FETCH, '1');
  assert.equal(env.OPENCODE_DISABLE_FREE_MODELS, '1');
  assert.equal(env.OPENCODE_CONFIG_PROJECT_DISABLE, '1');
  for (const key of ['OPENROUTER_API_KEY', 'CLAUDE_CODE_OAUTH_TOKEN', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'CODEX_API_KEY', 'WRAPT_TOKEN']) {
    assert.equal(env[key], undefined, key);
  }
  assert.ok(env.HOME!.startsWith(base) && env.HOME !== '/home/fictional');
  for (const key of ['XDG_DATA_HOME', 'XDG_CONFIG_HOME', 'XDG_CACHE_HOME', 'XDG_STATE_HOME']) assert.ok(env[key]!.startsWith(env.HOME!), key);
  assert.ok(started.cwd.startsWith(await realpath(base)), started.cwd);
  assert.deepEqual(await readdir(base), []);
  assert.equal(alive(started.pid), false);
});

test('OpenCode: a model it will not select is left out; a missing binary is cli_not_found', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary } = await fakeOpenCode(dir, `const refuse = value => value === 'anthropic/claude-opus-5-5';`);
  const line = await listCatalog('opencode', { env: parentEnv({ WRAPT_OPENCODE_BINARY: binary }), tmpdir: base });
  assert.ok('models' in line);
  assert.equal(line.models.length, 89);
  assert.equal(line.models.some(entry => entry.id === 'anthropic/claude-opus-5-5'), false);
  const missing = await listCatalog('opencode', { env: parentEnv({ WRAPT_OPENCODE_BINARY: join(base, 'none', 'opencode') }), tmpdir: base });
  assert.deepEqual(missing, { v: 1, agent: 'opencode', error: { code: 'cli_not_found', message: 'opencode is not installed on this computer' } });
  assert.deepEqual(await readdir(base), []);
});

// The fake's recorded session, with the models a model server on this computer adds (OS5d-1 D1).
const WITH_OLLAMA = `
models.options.push(
  { value: 'ollama/qwen3.8:27b', name: 'Ollama / qwen3.8:27b' },
  { value: 'ollama/fictional-large:480b-cloud', name: 'Ollama / fictional-large:480b-cloud' },
  { value: 'ollama/fictional-hosted:cloud', name: 'Ollama / fictional-hosted:cloud' },
  { value: 'ollama/cloudy:7b', name: 'Ollama / cloudy:7b' },
  { value: 'lmstudio/fictional', name: 'LM Studio / fictional' });`;

test('OpenCode with --local: the models of Ollama on this computer, never the ones Ollama runs on its own servers', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary, report } = await fakeOpenCode(dir, WITH_OLLAMA);
  const env = parentEnv({ WRAPT_OPENCODE_BINARY: binary, TMPDIR: base });
  const line = await listCatalog('opencode', { env, tmpdir: base, local: true });
  assert.ok('models' in line, JSON.stringify(line));
  assert.deepEqual(line.models.filter(entry => !/^(anthropic|openai)\//.test(entry.id)), [
    { id: 'ollama/qwen3.8:27b', label: 'qwen3.8:27b', efforts: [], default_effort: null, fast: false },
    { id: 'ollama/cloudy:7b', label: 'cloudy:7b', efforts: [], default_effort: null, fast: false },
  ]);
  assert.equal(line.models.length, 92);
  // The last OpenCode started is the local one: only the local providers, and no key.
  const started = JSON.parse(await readFile(`${report}.start`, 'utf8')) as { env: Record<string, string> };
  assert.deepEqual(JSON.parse(started.env.OPENCODE_CONFIG_CONTENT!), { share: 'disabled', enabled_providers: ['ollama'] });
  assert.equal(started.env.OPENCODE_DISABLE_FREE_MODELS, '1');
});

// OpenCode 2.4.6 looks for Ollama while it builds its first session. With the vendors' keys set, that
// session often lists the vendors only (seen on a Mac: 2 listings in 8 had no Ollama, and
// a fresh setup showed none); with no key and only Ollama enabled it listed Ollama's models 8 times in 8.
// This fake always loses that race: a session with a vendor's key lists no local model, one without
// keys lists only the local models of the providers it enables.
const LOSES_THE_RACE = `
fs.appendFileSync(report + '.starts', JSON.stringify(process.env) + '\\n');
const keyed = Boolean(process.env.ANTHROPIC_API_KEY || process.env.OPENAI_API_KEY);
const enabled = JSON.parse(process.env.OPENCODE_CONFIG_CONTENT).enabled_providers;
if (!keyed) models.options = enabled.includes('ollama') ? [
  { value: 'ollama/qwen3.8:27b', name: 'Ollama / qwen3.8:27b' },
  { value: 'ollama/fictional-hosted:cloud', name: 'Ollama / fictional-hosted:cloud' }] : [];`;

test('OpenCode with --local lists this computer\'s models in a session of their own, with no key and only the local providers', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary, report } = await fakeOpenCode(dir, LOSES_THE_RACE);
  const line = await listCatalog('opencode', { env: parentEnv({ WRAPT_OPENCODE_BINARY: binary, TMPDIR: base }), tmpdir: base, local: true });
  assert.ok('models' in line, JSON.stringify(line));
  assert.equal(line.models.length, 91);
  assert.deepEqual(line.models.filter(entry => !/^(anthropic|openai)\//.test(entry.id)).map(entry => entry.id), ['ollama/qwen3.8:27b']);
  const starts = (await readFile(`${report}.starts`, 'utf8')).trim().split('\n').map(row => JSON.parse(row) as Record<string, string>);
  assert.equal(starts.length, 2);
  const [vendors, local] = starts as [Record<string, string>, Record<string, string>];
  assert.equal(vendors.OPENCODE_CONFIG_CONTENT, OPENCODE_CATALOG_CONFIG);
  assert.equal(vendors.ANTHROPIC_API_KEY, PLACEHOLDER_KEY);
  assert.deepEqual(JSON.parse(local.OPENCODE_CONFIG_CONTENT!), { share: 'disabled', enabled_providers: ['ollama'] });
  assert.equal(local.ANTHROPIC_API_KEY, undefined);
  assert.equal(local.OPENAI_API_KEY, undefined);
  assert.equal(local.OPENCODE_DISABLE_FREE_MODELS, '1');
  assert.notEqual(local.HOME, vendors.HOME);
  assert.deepEqual(await readdir(base), []);
});

test('OpenCode with --local and no model server running: the vendors\' models only', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary } = await fakeOpenCode(dir, `${LOSES_THE_RACE}\nif (!keyed) models.options = [];`);
  const line = await listCatalog('opencode', { env: parentEnv({ WRAPT_OPENCODE_BINARY: binary }), tmpdir: base, local: true });
  assert.ok('models' in line, JSON.stringify(line));
  assert.equal(line.models.length, 90);
  assert.ok(line.models.every(entry => /^(anthropic|openai)\//.test(entry.id)));
});

test('OpenCode without --local (the image catalog): no local model, even when one is offered', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary } = await fakeOpenCode(dir, WITH_OLLAMA);
  const line = await listCatalog('opencode', { env: parentEnv({ WRAPT_OPENCODE_BINARY: binary }), tmpdir: base });
  assert.ok('models' in line);
  assert.ok(line.models.every(entry => /^(anthropic|openai)\//.test(entry.id)));
});

// ---- Claude (a fake query object; no CLI runs) ----------------------------------------------------

function fakeClaudeSdk(rows: unknown[], failure?: unknown) {
  const seen: { params?: Parameters<CatalogSdk['query']>[0]; closes: number; inputEnded?: boolean; inputValue?: unknown } = { closes: 0 };
  const sdk: CatalogSdk = {
    query(params) {
      seen.params = params;
      // The prompt must yield nothing: its first read only ends when the listing closes it.
      void params.prompt[Symbol.asyncIterator]().next().then(result => { seen.inputEnded = result.done === true; seen.inputValue = result.value; });
      let wake!: () => void;
      const closed = new Promise<void>(resolve => { wake = resolve; });
      return {
        async *[Symbol.asyncIterator]() { await closed; },
        async supportedModels() { if (failure) throw failure; return rows; },
        async initializationResult() { if (failure) throw failure; return { claude_code_version: '2.1.304' }; },
        close() { seen.closes++; wake(); },
      };
    },
  };
  return { sdk, seen };
}

test('Claude listing: supportedModels with no prompt, a fresh HOME and cwd, no credential, then closed', async t => {
  const base = await scratch(t);
  const { sdk, seen } = fakeClaudeSdk(await json<unknown[]>('claude-supported-models.json'));
  const line = await listCatalog('claude', { env: parentEnv({ WRAPT_CLAUDE_BINARY: '/opt/fictional/claude', TMPDIR: base }), tmpdir: base,
    loadClaude: async () => sdk });
  assert.ok('models' in line, JSON.stringify(line));
  assert.equal(line.version, '2.1.304');
  assert.equal(line.default_model, 'claude-opus-5-5');
  assert.deepEqual(line.models.map(entry => entry.id), ['claude-opus-5-5', 'claude-fable-5-1', 'claude-sonnet-5-5', 'claude-haiku-5-5']);
  const options = seen.params!.options;
  assert.equal(options.pathToClaudeCodeExecutable, '/opt/fictional/claude');
  assert.equal(options.permissionMode, 'default');
  assert.deepEqual(options.settingSources, []);
  const env = options.env!;
  for (const key of Object.keys(CREDENTIALS)) assert.equal(env[key], undefined, key);
  assert.deepEqual(Object.keys(env).sort(), ['DISABLE_AUTOUPDATER', 'HOME', 'LANG', 'PATH', 'TMPDIR']);
  assert.ok(env.HOME!.startsWith(base));
  assert.ok(options.cwd!.startsWith(base) && options.cwd !== env.HOME);
  assert.equal(seen.closes, 1);
  assert.equal(seen.inputEnded, true);
  assert.equal(seen.inputValue, undefined);
  assert.deepEqual(await readdir(base), []);
});

for (const [name, failure] of [
  ['an executable_not_found error', Object.assign(new Error('Claude Code native binary not found at /opt/fictional/claude.'),
    { errorClass: 'executable_not_found', code: 'ENOENT' })],
  ['an executable_launch_failed ENOENT error', Object.assign(new Error('Claude Code native binary at /opt/fictional/claude exists but failed to launch.'),
    { errorClass: 'executable_launch_failed', code: 'ENOENT' })],
] as const) {
  test(`Claude: ${name} is cli_not_found`, async t => {
    const base = await scratch(t);
    const { sdk, seen } = fakeClaudeSdk([], failure);
    const line = await listCatalog('claude', { env: parentEnv(), tmpdir: base, loadClaude: async () => sdk });
    assert.deepEqual(line, { v: 1, agent: 'claude', error: { code: 'cli_not_found', message: 'claude is not installed on this computer' } });
    assert.equal(seen.closes, 1);
    assert.deepEqual(await readdir(base), []);
  });
}

test('Claude: a missing SDK is cli_not_found; another error fails with a safe message', async t => {
  const base = await scratch(t);
  const missing = await listCatalog('claude', { env: parentEnv(), tmpdir: base, loadClaude: async () => { throw new AgentUnavailableError(); } });
  assert.deepEqual(missing, { v: 1, agent: 'claude', error: { code: 'cli_not_found', message: 'claude is not installed on this computer' } });
  const { sdk } = fakeClaudeSdk([], Object.assign(new Error('Claude Code process exited with code 1 (see /home/fictional/.claude/debug)'),
    { errorClass: 'process_exited' }));
  const failed = await listCatalog('claude', { env: parentEnv(), tmpdir: base, loadClaude: async () => sdk });
  assert.equal('error' in failed && failed.error.code, 'failed');
  assert.ok('error' in failed && !failed.error.message.includes('/home/fictional'), JSON.stringify(failed));
  assert.deepEqual(await readdir(base), []);
});

test('Claude: a listing that never answers times out and is closed', async t => {
  const base = await scratch(t);
  let closes = 0;
  let wake!: () => void;
  const closed = new Promise<void>(resolve => { wake = resolve; });
  const sdk: CatalogSdk = { query: () => ({
    async *[Symbol.asyncIterator]() { await closed; },
    supportedModels: () => new Promise(() => {}), initializationResult: () => new Promise(() => {}),
    close() { closes++; wake(); },
  }) };
  const line = await listCatalog('claude', { env: parentEnv(), tmpdir: base, timeoutMs: 100, loadClaude: async () => sdk });
  assert.deepEqual(line, { v: 1, agent: 'claude', error: { code: 'failed', message: 'claude timed out listing its models' } });
  assert.equal(closes, 1);
  assert.deepEqual(await readdir(base), []);
});

test('a stop signal ends a listing as failed and cleans up', async t => {
  const dir = await scratch(t);
  const base = await scratch(t);
  const { binary, report } = await fakeCodexServer(dir, [[]], { hangOn: 'model/list' });
  const controller = new AbortController();
  const deps: CatalogDeps = { env: parentEnv({ WRAPT_CODEX_BINARY: binary }), tmpdir: base, signal: controller.signal };
  const listing = listCatalog('codex', deps);
  const deadline = Date.now() + 5000;
  while (!existsSync(`${report}.seen`) && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
  controller.abort();
  assert.deepEqual(await listing, { v: 1, agent: 'codex', error: { code: 'failed', message: 'codex listing was stopped' } });
  const started = JSON.parse(await readFile(`${report}.start`, 'utf8')) as { pid: number };
  assert.equal(alive(started.pid), false);
  assert.deepEqual(await readdir(base), []);
});

// ---- the command line -------------------------------------------------------------------------------

function runMain(args: string[], env: Record<string, string>): Promise<{ code: number | null; stdout: string }> {
  const main = fileURLToPath(new URL('../src/main.ts', import.meta.url));
  const options: SpawnOptions = { env, stdio: ['ignore', 'pipe', 'ignore'] };
  const child = spawn(process.execPath, ['--disable-warning=ExperimentalWarning', main, ...args], options);
  let stdout = '';
  child.stdout!.on('data', chunk => { stdout += chunk; });
  return new Promise(resolve => child.on('close', code => resolve({ code, stdout })));
}

test('main --catalog prints exactly one JSON line and exits 0, on success and on failure', { timeout: 20000 }, async t => {
  const dir = await scratch(t);
  const visible = (await json<CodexPage>('codex-model-list.json')).data.filter(row => row.hidden !== true);
  const { binary } = await fakeCodexServer(dir, [visible]);
  const ok = await runMain(['--catalog', 'codex'], parentEnv({ WRAPT_CODEX_BINARY: binary }));
  assert.equal(ok.code, 0);
  assert.equal(ok.stdout.split('\n').length, 2);
  assert.ok(ok.stdout.endsWith('\n'));
  const line = JSON.parse(ok.stdout) as CatalogLine;
  assert.ok('models' in line && line.models.length === 8 && line.default_model === 'gpt-6.1-sol');
  const failed = await runMain(['--catalog', 'codex'], parentEnv({ WRAPT_CODEX_BINARY: join(dir, 'missing', 'codex') }));
  assert.equal(failed.code, 0);
  assert.equal(failed.stdout, '{"v":1,"agent":"codex","error":{"code":"cli_not_found","message":"codex is not installed on this computer"}}\n');
  const opencode = await fakeOpenCode(dir, WITH_OLLAMA);
  const local = await runMain(['--catalog', 'opencode', '--local'], parentEnv({ WRAPT_OPENCODE_BINARY: opencode.binary }));
  assert.ok(local.stdout.includes('"ollama/qwen3.8:27b"'));
  const remote = await runMain(['--catalog', 'opencode'], parentEnv({ WRAPT_OPENCODE_BINARY: opencode.binary }));
  assert.ok(remote.stdout.includes('"openai/gpt-6.1-sol"') && !remote.stdout.includes('ollama/'));
  const unknown = await runMain(['--catalog', 'cursor'], parentEnv());
  assert.equal(unknown.code, 2);
  assert.equal(unknown.stdout, '');
});
