import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, test } from 'node:test';
import type { TestContext } from 'node:test';
import { AcpError, NOT_STARTED } from '../src/acp.ts';
import type { AcpConnect, AcpPeer, AcpSpawnOptions } from '../src/acp.ts';
import { AgentUnavailableError } from '../src/claude-sdk.ts';
import { createOpenCodeAdapter, openCodeEnvironment, OPENCODE_UNAVAILABLE, SESSION_RESTARTED } from '../src/opencode.ts';
import type { DriverLine, StartCommand } from '../src/protocol.ts';
import { assertGolden, data, send, start as base, until } from './support.test.ts';

// Fictional OpenCode session ids and keys only (ADR-0118 OS5c-1, plan task 9).
// The adapter writes OpenCode's shell script into the thread's home: never this person's.
const HOME = mkdtempSync(join(tmpdir(), 'opencode-home-'));
Object.assign(process.env, { HOME, SHELL: '/bin/bash' });
after(() => rmSync(HOME, { recursive: true, force: true }));
const SHELL = join(HOME, '.wrapt', 'opencode-shell', 'bash');
const start: StartCommand = { ...base, agent: 'opencode', session: null, model: 'anthropic/claude-opus-5-5' };
const SESSION = 'ses_fictional0001';

type Call = { method: string; params: Record<string, unknown> };
type Script = (method: string, params: Record<string, unknown>, fake: Fake) => unknown;

/** An in-memory OpenCode ACP agent: answers requests with `script`, records everything. */
class Fake {
  readonly requests: Call[] = [];
  readonly notifications: Call[] = [];
  spawned: AcpSpawnOptions | undefined;
  closeCalls = 0;
  readonly closed: Promise<string>;
  private exit!: (reason: string) => void;
  private onUpdate: ((method: string, params: unknown) => void) | undefined;
  private onAsk: ((method: string, params: unknown) => Promise<unknown>) | undefined;
  private script: Script;
  notStarted = false;

  constructor(script: Script = () => undefined) {
    this.script = script;
    this.closed = new Promise(resolve => { this.exit = resolve; });
  }

  connect: AcpConnect = options => {
    this.spawned = options;
    const peer: AcpPeer = {
      request: async (method, params) => {
        this.requests.push({ method, params: params as Record<string, unknown> });
        if (this.notStarted) throw new AcpError(NOT_STARTED, 'OpenCode ended (not started)');
        return this.answer(method, params as Record<string, unknown>);
      },
      notify: (method, params) => { this.notifications.push({ method, params: params as Record<string, unknown> }); },
      onRequest: handler => { this.onAsk = handler; },
      onNotification: handler => { this.onUpdate = handler; },
      closed: this.closed,
      close: async () => { this.closeCalls++; this.exit('closed'); },
    };
    return peer;
  };

  private async answer(method: string, params: Record<string, unknown>): Promise<unknown> {
    const scripted = await this.script(method, params, this);
    if (scripted !== undefined) return scripted;
    switch (method) {
      case 'initialize': return { protocolVersion: 1, agentCapabilities: { loadSession: true } };
      case 'session/new': return { sessionId: SESSION, configOptions: [] };
      case 'session/load': return { configOptions: [] };
      case 'session/set_config_option': return { configOptions: [] };
      case 'session/prompt': return { stopReason: 'end_turn', usage: { inputTokens: 1, outputTokens: 1, totalTokens: 2 } };
      default: return {};
    }
  }

  update(update: Record<string, unknown>, sessionId = SESSION): void {
    this.onUpdate?.('session/update', { sessionId, update });
  }
  ask(params: unknown): Promise<unknown> { return this.onAsk!('session/request_permission', params); }
  /** OpenCode's process ends by itself. */
  die(reason = 'code 1'): void { this.exit(reason); }
  calls(method: string): Record<string, unknown>[] { return this.requests.filter(c => c.method === method).map(c => c.params); }
}

const prompts = (fake: Fake) => fake.calls('session/prompt');
const text = (chunk: string, messageId = 'msg_fictional1') => ({ sessionUpdate: 'agent_message_chunk', messageId, content: { type: 'text', text: chunk } });

function withEnv(t: TestContext, values: Record<string, string | undefined>): void {
  const saved = Object.fromEntries(Object.keys(values).map(k => [k, process.env[k]]));
  for (const [k, v] of Object.entries(values)) { if (v === undefined) delete process.env[k]; else process.env[k] = v; }
  t.after(() => { for (const [k, v] of Object.entries(saved)) { if (v === undefined) delete process.env[k]; else process.env[k] = v; } });
}

test('OpenCode maps a turn: text, reasoning, tools incl. the Wrapt MCP call, files, plan, context and usage', async t => {
  withEnv(t, { WRAPT_MCP_URL: 'https://wrapt.example/mcp', WRAPT_MCP_LOCAL_URL: 'http://127.0.0.1:40123/mcp', WRAPT_OPENCODE_BINARY: undefined });
  const fake = new Fake((method, _params, f) => {
    if (method !== 'session/prompt') return undefined;
    f.update({ sessionUpdate: 'agent_thought_chunk', content: { type: 'text', text: 'A safe summary' } });
    f.update(text('Hel'));
    f.update(text('lo'));
    f.update({ sessionUpdate: 'tool_call', toolCallId: 'call-1', name: 'shell', title: 'shell', kind: 'execute', status: 'pending', rawInput: { cwd: '/data/workspace' } });
    f.update({ sessionUpdate: 'tool_call_update', toolCallId: 'call-1', status: 'in_progress', rawInput: { command: 'printf one', cwd: '/data/workspace' } });
    f.update({ sessionUpdate: 'tool_call_update', toolCallId: 'call-1', status: 'completed', content: [{ type: 'content', content: { type: 'text', text: 'one' } }], rawOutput: { metadata: { exit: 0 } } });
    f.update({ sessionUpdate: 'tool_call', toolCallId: 'call-2', name: 'execute', title: 'execute', kind: 'other', status: 'pending', rawInput: {} });
    f.update({ sessionUpdate: 'tool_call_update', toolCallId: 'call-2', status: 'completed', rawInput: { code: 'return await tools["wrapt"].meetings_search({});' }, content: [{ type: 'content', content: { type: 'text', text: '{"items":[]}' } }] });
    f.update({ sessionUpdate: 'tool_call', toolCallId: 'call-3', name: 'write', kind: 'edit', status: 'pending', rawInput: {} });
    f.update({ sessionUpdate: 'tool_call_update', toolCallId: 'call-3', status: 'completed', rawInput: { path: '/data/workspace/new.ts', content: 'x' }, content: [{ type: 'diff', path: '/data/workspace/new.ts', oldText: null, newText: 'x' }] });
    f.update({ sessionUpdate: 'tool_call', toolCallId: 'call-4', name: 'edit', kind: 'edit', status: 'in_progress', locations: [{ path: '/data/workspace/existing.ts' }], rawInput: { path: '/data/workspace/existing.ts' } });
    f.update({ sessionUpdate: 'tool_call_update', toolCallId: 'call-4', status: 'completed' });
    f.update({ sessionUpdate: 'tool_call', toolCallId: 'call-5', name: 'shell', kind: 'execute', status: 'in_progress', rawInput: { command: 'false' } });
    f.update({ sessionUpdate: 'tool_call_update', toolCallId: 'call-5', status: 'completed', rawOutput: { metadata: { exit: 1 } } });
    f.update({ sessionUpdate: 'plan', entries: [{ content: 'Complete', status: 'completed', priority: 'high' }, { content: 'Next', status: 'pending', priority: 'low' }] });
    f.update(text('Done.', 'msg_fictional2'));
    f.update({ sessionUpdate: 'usage_update', used: 1500, size: 1000000, cost: { amount: 0.01, currency: 'USD' } });
    f.update({ sessionUpdate: 'available_commands_update', availableCommands: [] });
    f.update(text('not ours'), 'ses_other');
    return { stopReason: 'end_turn', usage: { inputTokens: 12, outputTokens: 8, cachedReadTokens: 4, cachedWriteTokens: 2, totalTokens: 26 } };
  });
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter({ ...start, effort: 'high' }, line => lines.push(line), fake.connect);
  assert.equal(fake.spawned?.command, '/usr/local/bin/opencode');
  assert.deepEqual(fake.spawned?.args, ['acp']);
  assert.equal(fake.spawned?.cwd, '/data/workspace');
  for (const [k, v] of Object.entries({ OPENCODE_DISABLE_AUTOUPDATE: '1', OPENCODE_DISABLE_MODELS_FETCH: '1',
    OPENCODE_DISABLE_FREE_MODELS: '1', OPENCODE_CONFIG_PROJECT_DISABLE: '1' })) {
    assert.equal(fake.spawned?.env[k], v, k);
  }
  assert.deepEqual(JSON.parse(fake.spawned?.env.OPENCODE_CONFIG_CONTENT ?? ''), { share: 'disabled', enabled_providers: ['anthropic'], shell: SHELL });
  assert.deepEqual(fake.requests.map(c => c.method), ['initialize', 'session/new', 'session/set_config_option', 'session/set_config_option']);
  assert.deepEqual(fake.calls('initialize')[0], { protocolVersion: 1,
    clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
    clientInfo: { name: 'wrapt-agent-driver', version: '0.0.0' } });
  // The forwarder adds the bearer: the agent gets the loopback URL and no header.
  assert.deepEqual(fake.calls('session/new')[0], { cwd: '/data/workspace',
    mcpServers: [{ type: 'http', name: 'wrapt', url: 'http://127.0.0.1:40123/mcp', headers: [] }] });
  assert.deepEqual(fake.calls('session/set_config_option'), [
    { sessionId: SESSION, configId: 'model', value: 'anthropic/claude-opus-5-5' },
    { sessionId: SESSION, configId: 'effort', value: 'high' },
  ]);
  // The session id is known at start (ADR-0118 `session_id_at: start`).
  assert.deepEqual(lines.filter(l => l.t === 'session'), [{ t: 'session', session_id: SESSION }]);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(prompts(fake)[0], { sessionId: SESSION, prompt: [{ type: 'text', text: 'Hello' }] });
  assert.deepEqual(data(lines, 'reasoning'), [{ summary: 'A safe summary' }]);
  assert.deepEqual(data(lines, 'message.agent.delta').map(d => d.text), ['Hel', 'lo', 'Done.']);
  assert.deepEqual(data(lines, 'message.agent'), [{ msg_id: 'msg_fictional1', text: 'Hello' }, { msg_id: 'msg_fictional2', text: 'Done.' }]);
  assert.deepEqual(data(lines, 'tool.started').map(d => [d.family, d.name]), [
    ['shell', 'shell'], ['mcp', 'meetings_search'], ['edit', 'write'], ['edit', 'edit'], ['shell', 'shell']]);
  assert.deepEqual(data(lines, 'tool.started')[0]?.input, { command: 'printf one' });
  assert.equal(data(lines, 'tool.started')[1]?.module, 'meetings');
  assert.deepEqual(data(lines, 'tool.completed').map(d => [d.call_id, d.status, d.exit_code]), [
    ['call-1', 'ok', 0], ['call-2', 'ok', undefined], ['call-3', 'ok', undefined], ['call-4', 'ok', undefined], ['call-5', 'error', 1]]);
  assert.equal(data(lines, 'tool.completed')[0]?.output, 'one');
  assert.deepEqual(data(lines, 'file.changed'), [{ path: 'new.ts', change: 'created' }, { path: 'existing.ts', change: 'modified' }]);
  assert.deepEqual(data(lines, 'plan.updated'), [{ items: [{ text: 'Complete', status: 'completed' }, { text: 'Next', status: 'pending' }] }]);
  assert.deepEqual(data(lines, 'context.report'), [{ used: 1500, window: 1000000 }]);
  assert.deepEqual(data(lines, 'usage'), [{ model: 'anthropic/claude-opus-5-5', input: 12, cache_read: 4, cache_write: 2, output: 8 }]);
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'done' }]);
  await adapter.stop();
  await assertGolden('opencode', lines);
});

test('OpenCode passes no MCP server without WRAPT_MCP_URL, and the default loopback URL with it', async t => {
  withEnv(t, { WRAPT_MCP_URL: undefined, WRAPT_MCP_LOCAL_URL: undefined, WRAPT_OPENCODE_BINARY: '/home/agent/.opencode/bin/opencode' });
  const none = new Fake();
  await (await createOpenCodeAdapter(start, () => {}, none.connect)).stop();
  assert.deepEqual(none.calls('session/new')[0]?.mcpServers, []);
  assert.equal(none.spawned?.command, '/home/agent/.opencode/bin/opencode');
  process.env.WRAPT_MCP_URL = 'https://wrapt.example/mcp';
  const loopback = new Fake();
  await (await createOpenCodeAdapter(start, () => {}, loopback.connect)).stop();
  assert.deepEqual(loopback.calls('session/new')[0]?.mcpServers, [{ type: 'http', name: 'wrapt', url: 'http://127.0.0.1:874/mcp', headers: [] }]);
});

test("OpenCode gets only its account's provider: enabled_providers names it, and no other vendor's key passes", async t => {
  // Found by the model picker lane on OpenCode 2.4.6: any provider key variable in OpenCode's
  // environment adds that provider's models, and OpenCode would use a key the account never gave.
  withEnv(t, { ANTHROPIC_API_KEY: 'fictional-anthropic-key', OPENAI_API_KEY: 'fictional-openai-key', GROQ_API_KEY: 'fictional-groq-key' });
  const config = (fake: Fake) => JSON.parse(fake.spawned?.env.OPENCODE_CONFIG_CONTENT ?? '');
  const anthropic = new Fake();
  await (await createOpenCodeAdapter(start, () => {}, anthropic.connect)).stop();
  assert.deepEqual(config(anthropic), { share: 'disabled', enabled_providers: ['anthropic'], shell: SHELL });
  assert.equal(anthropic.spawned?.env.ANTHROPIC_API_KEY, 'fictional-anthropic-key');
  assert.equal(anthropic.spawned?.env.OPENAI_API_KEY, undefined);
  const openai = new Fake();
  await (await createOpenCodeAdapter({ ...start, model: 'openai/gpt-6.1-sol' }, () => {}, openai.connect)).stop();
  assert.deepEqual(config(openai), { share: 'disabled', enabled_providers: ['openai'], shell: SHELL });
  assert.equal(openai.spawned?.env.OPENAI_API_KEY, 'fictional-openai-key');
  assert.equal(openai.spawned?.env.ANTHROPIC_API_KEY, undefined);
  // A variable Wrapt does not deliver stays (the agent's shell may need it); enabled_providers keeps
  // its provider out of OpenCode.
  assert.equal(openai.spawned?.env.GROQ_API_KEY, 'fictional-groq-key');
  // A model of this computer (OS5d-1): its own provider, and no key of any vendor.
  const local = new Fake();
  await (await createOpenCodeAdapter({ ...start, model: 'ollama/qwen3.8:27b' }, () => {}, local.connect)).stop();
  assert.deepEqual(config(local), { share: 'disabled', enabled_providers: ['ollama'], shell: SHELL });
  assert.equal(local.spawned?.env.ANTHROPIC_API_KEY, undefined);
  assert.equal(local.spawned?.env.OPENAI_API_KEY, undefined);
  // A model without a provider enables none: OpenCode refuses it rather than picking one.
  const bare = new Fake();
  await (await createOpenCodeAdapter({ ...start, model: 'fictional' }, () => {}, bare.connect)).stop();
  assert.deepEqual(config(bare), { share: 'disabled', enabled_providers: [], shell: SHELL });
  assert.equal(bare.spawned?.env.ANTHROPIC_API_KEY, undefined);
  assert.equal(bare.spawned?.env.OPENAI_API_KEY, undefined);
  // The driver's own environment is untouched.
  assert.equal(process.env.OPENAI_API_KEY, 'fictional-openai-key');
});

test('OpenCode resume loads the session, drops the replayed history and emits no session.started', async () => {
  const fake = new Fake((method, _params, f) => {
    if (method === 'session/load') { f.update(text('replayed old answer')); return { configOptions: [] }; }
    return undefined;
  });
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter({ ...start, session: 'ses_fictional0009', resume: true }, l => lines.push(l), fake.connect);
  assert.deepEqual(fake.calls('session/load')[0], { sessionId: 'ses_fictional0009', cwd: '/data/workspace', mcpServers: [] });
  assert.equal(fake.calls('session/new').length, 0);
  assert.deepEqual(lines.filter(l => l.t === 'session'), [{ t: 'session', session_id: 'ses_fictional0009' }]);
  assert.deepEqual(data(lines, 'system'), []);
  assert.deepEqual(data(lines, 'message.agent.delta'), []);
  await adapter.stop();
});

test('OpenCode whose session is gone (a lost volume) starts a new one and says so', async () => {
  const fake = new Fake(method => {
    if (method === 'session/load') throw new AcpError(-32002, 'Session not found');
    return undefined;
  });
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter({ ...start, session: 'ses_fictional0009', resume: true }, l => lines.push(l), fake.connect);
  assert.equal(fake.calls('session/new').length, 1);
  assert.deepEqual(lines.filter(l => l.t === 'session'), [{ t: 'session', session_id: SESSION }]);
  assert.deepEqual(data(lines, 'system').map(s => s.code), ['session.started', 'session.restarted']);
  assert.equal(data(lines, 'system')[1]?.text, SESSION_RESTARTED);
  await adapter.stop();
});

test('OpenCode applies a model change at the next turn boundary, and reports a refused one', async () => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  let refuse = false;
  const fake = new Fake(async (method, params) => {
    if (method === 'session/prompt' && (params.prompt as { text: string }[])[0]?.text === 'first') { await gate; return undefined; }
    if (method === 'session/set_config_option' && refuse && params.configId === 'model') throw new AcpError(-32602, 'Unknown model');
    return undefined;
  });
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter(start, l => lines.push(l), fake.connect);
  await adapter.send(send('first'));
  await until(() => prompts(fake).length === 1);
  await adapter.setModel({ t: 'set_model', model: 'anthropic/claude-sonnet-5-5', effort: 'low' });
  // The start set the model and OpenCode's default effort; nothing more mid-turn.
  assert.equal(fake.calls('session/set_config_option').length, 2, 'nothing mid-turn');
  await adapter.send(send('second'));
  release();
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(fake.calls('session/set_config_option').slice(2), [
    { sessionId: SESSION, configId: 'model', value: 'anthropic/claude-sonnet-5-5' },
    { sessionId: SESSION, configId: 'effort', value: 'low' }]);
  const order = fake.requests.map(c => c.method === 'session/prompt' ? `prompt ${(c.params.prompt as { text: string }[])[0]?.text}` : c.method);
  assert.deepEqual(order.slice(-4), ['prompt first', 'session/set_config_option', 'session/set_config_option', 'prompt second']);
  assert.deepEqual(data(lines, 'system').filter(s => s.code === 'model.changed').map(s => s.text), ['From the next message: anthropic/claude-sonnet-5-5, effort low']);
  assert.equal(data(lines, 'usage').at(-1)?.model, 'anthropic/claude-sonnet-5-5');
  refuse = true;
  await adapter.setModel({ t: 'set_model', model: 'anthropic/fictional' });
  await adapter.send(send('third'));
  await until(() => data(lines, 'turn.completed').length === 3);
  assert.equal(data(lines, 'system').at(-1)?.code, 'model.refused');
  assert.equal(data(lines, 'usage').at(-1)?.model, 'anthropic/claude-sonnet-5-5');
  await adapter.stop();
});

test('OpenCode reports the settings still in force when a model change is refused, also half-way', async () => {
  let refuse: string | undefined;
  const fake = new Fake(async (method, params) => {
    if (method === 'session/set_config_option' && params.configId === refuse) throw new AcpError(-32602, `Unknown ${refuse}`);
    return undefined;
  });
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter({ ...start, effort: 'high' }, l => lines.push(l), fake.connect);
  // The model is refused: Opus at high effort stays on.
  refuse = 'model';
  await adapter.setModel({ t: 'set_model', model: 'anthropic/claude-sonnet-5-5', effort: 'low' });
  await adapter.send(send('one'));
  await until(() => data(lines, 'turn.completed').length === 1);
  const refused = () => data(lines, 'system').filter(s => s.code === 'model.refused');
  assert.equal(refused().length, 1);
  assert.equal(refused()[0]?.model, 'anthropic/claude-opus-5-5');
  assert.equal(refused()[0]?.effort, 'high');
  assert.equal(refused()[0]?.fast, false);
  assert.equal(data(lines, 'usage').at(-1)?.model, 'anthropic/claude-opus-5-5');
  // The model is taken and the effort refused: Sonnet is on, at the effort still in force.
  refuse = 'effort';
  await adapter.setModel({ t: 'set_model', model: 'anthropic/claude-sonnet-5-5', effort: 'low' });
  await adapter.send(send('two'));
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.equal(refused().length, 2);
  assert.equal(refused()[1]?.model, 'anthropic/claude-sonnet-5-5');
  assert.equal(refused()[1]?.effort, 'high');
  assert.equal(data(lines, 'usage').at(-1)?.model, 'anthropic/claude-sonnet-5-5');
  await adapter.stop();
});

test('OpenCode returns to the model default effort when a change or a start names none', async () => {
  const fake = new Fake();
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter({ ...start, effort: 'high' }, l => lines.push(l), fake.connect);
  // `set_model` is the whole snapshot: no effort means OpenCode's `default` variant, never the old level.
  await adapter.setModel({ t: 'set_model', model: 'anthropic/claude-opus-5-5' });
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(fake.calls('session/set_config_option').slice(2), [
    { sessionId: SESSION, configId: 'model', value: 'anthropic/claude-opus-5-5' },
    { sessionId: SESSION, configId: 'effort', value: 'default' },
  ]);
  await adapter.stop();
  // A resumed session that ran at another level starts again at the thread's: here the default.
  const resumed = new Fake();
  const again = await createOpenCodeAdapter({ ...start, session: SESSION, resume: true }, () => {}, resumed.connect);
  assert.deepEqual(resumed.calls('session/set_config_option'), [
    { sessionId: SESSION, configId: 'model', value: 'anthropic/claude-opus-5-5' },
    { sessionId: SESSION, configId: 'effort', value: 'default' },
  ]);
  await again.stop();
});

test('OpenCode applies the later of two waiting model changes whole: no earlier effort survives', async () => {
  // Found by the model picker lane: two `set_model`s before a turn boundary were merged field by
  // field, so the earlier `low` stayed on instead of the later snapshot's model default.
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const fake = new Fake(async (method, params) => {
    if (method === 'session/prompt' && (params.prompt as { text: string }[])[0]?.text === 'first') { await gate; return undefined; }
    return undefined;
  });
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter({ ...start, effort: 'high' }, l => lines.push(l), fake.connect);
  await adapter.send(send('first'));
  await until(() => prompts(fake).length === 1);
  await adapter.setModel({ t: 'set_model', model: 'anthropic/claude-sonnet-5-5', effort: 'low' });
  await adapter.setModel({ t: 'set_model', model: 'anthropic/claude-opus-5-5' });
  await adapter.send(send('second'));
  release();
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(fake.calls('session/set_config_option').slice(2), [
    { sessionId: SESSION, configId: 'model', value: 'anthropic/claude-opus-5-5' },
    { sessionId: SESSION, configId: 'effort', value: 'default' },
  ]);
  assert.deepEqual(data(lines, 'system').filter(s => s.code === 'model.changed').map(s => s.text),
    ['From the next message: anthropic/claude-opus-5-5']);
  await adapter.stop();
});

test('OpenCode interrupt sends session/cancel and the turn ends interrupted', async () => {
  let finish!: (value: unknown) => void;
  const fake = new Fake(method => method === 'session/prompt' ? new Promise(resolve => { finish = resolve; }) : undefined);
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter(start, l => lines.push(l), fake.connect);
  await adapter.send(send());
  await until(() => prompts(fake).length === 1);
  await adapter.interrupt();
  assert.deepEqual(fake.notifications, [{ method: 'session/cancel', params: { sessionId: SESSION } }]);
  finish({ stopReason: 'cancelled' });
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'interrupted' }]);
  await adapter.stop();
});

test('OpenCode allows a permission request once (full access) and refuses other agent requests', async () => {
  const fake = new Fake();
  const adapter = await createOpenCodeAdapter(start, () => {}, fake.connect);
  const options = [{ optionId: 'always', kind: 'allow_always', name: 'Always allow' },
    { optionId: 'once', kind: 'allow_once', name: 'Allow once' }, { optionId: 'reject', kind: 'reject_once', name: 'Reject' }];
  assert.deepEqual(await fake.ask({ sessionId: SESSION, toolCall: { toolCallId: 'c' }, options }), { outcome: { outcome: 'selected', optionId: 'once' } });
  assert.deepEqual(await fake.ask({ sessionId: SESSION, options: options.slice(0, 1) }), { outcome: { outcome: 'selected', optionId: 'always' } });
  assert.deepEqual(await fake.ask({ sessionId: SESSION, options: options.slice(2) }), { outcome: { outcome: 'cancelled' } });
  await adapter.stop();
});

test('OpenCode refuses approvals, ask and auto, plan first and fast mode like Codex', async () => {
  const fake = new Fake();
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter(start, l => lines.push(l), fake.connect);
  await adapter.approve({ t: 'approve', approval_id: 'a', decision: 'allow_once' });
  await adapter.setPermissionMode('ask');
  await adapter.send(send('plan this', false, true));
  await adapter.setModel({ t: 'set_model', model: 'anthropic/claude-opus-5-5', fast: true });
  const errors = lines.filter(l => l.t === 'error');
  assert.equal(errors.length, 4);
  assert.ok(errors.every(l => l.t === 'error' && l.code === 'unsupported'));
  assert.equal(prompts(fake).length, 0);
  await adapter.stop();
});

for (const [message, limited] of [['Fictional failure', false], ['429 Too Many Requests: rate_limit_error', true],
  ['Anthropic API is overloaded', true], ['You exceeded your current quota', true]] as const) {
  test(`OpenCode failed turn: ${message}`, async () => {
    const fake = new Fake(method => { if (method === 'session/prompt') throw new AcpError(-32603, message); return undefined; });
    const lines: DriverLine[] = [];
    const adapter = await createOpenCodeAdapter(start, l => lines.push(l), fake.connect);
    await adapter.send(send());
    await until(() => data(lines, 'turn.completed').length === 1);
    assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'failed', error: message }]);
    assert.deepEqual(lines.filter(l => l.t === 'limit'), limited ? [{ t: 'limit', signal: 'limit_hit' }] : []);
    await adapter.stop();
  });
}

test('OpenCode stop cancels the turn, ends the process and emits stopped once', async () => {
  const fake = new Fake(method => method === 'session/prompt' ? new Promise(() => {}) : undefined);
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter(start, l => lines.push(l), fake.connect);
  await adapter.send(send());
  await until(() => prompts(fake).length === 1);
  await adapter.stop();
  await adapter.stop();
  assert.equal(fake.closeCalls, 1);
  assert.deepEqual(fake.notifications.map(n => n.method), ['session/cancel']);
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'interrupted' }]);
  assert.deepEqual(lines.filter(l => l.t === 'stopped'), [{ t: 'stopped' }]);
});

test('OpenCode ending by itself fails the turn, reports it and resolves terminalFailure', async () => {
  const fake = new Fake(method => method === 'session/prompt' ? new Promise(() => {}) : undefined);
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter(start, l => lines.push(l), fake.connect);
  await adapter.send(send());
  await until(() => prompts(fake).length === 1);
  fake.die('code 1');
  await adapter.terminalFailure;
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'failed', error: 'OpenCode ended unexpectedly' }]);
  assert.deepEqual(lines.filter(l => l.t === 'error'), [{ t: 'error', code: 'agent_exited', message: 'OpenCode ended (code 1)' }]);
});

test('OpenCode that cannot be started is agent_unavailable with its own message', async () => {
  const fake = new Fake();
  fake.notStarted = true;
  await assert.rejects(createOpenCodeAdapter(start, () => {}, fake.connect), (error: unknown) =>
    error instanceof AgentUnavailableError && error.code === 'agent_unavailable' && error.message === OPENCODE_UNAVAILABLE);
  assert.equal(fake.closeCalls, 1);
});

test('OpenCode attachments: the paths are listed and an image goes as an image block', async t => {
  const { mkdtemp, writeFile, rm } = await import('node:fs/promises');
  const { join } = await import('node:path');
  const { tmpdir } = await import('node:os');
  const dir = await mkdtemp(join(tmpdir(), 'wrapt-opencode-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
  await writeFile(join(dir, 'shot.png'), png);
  await writeFile(join(dir, 'notes.txt'), 'fictional');
  const fake = new Fake();
  const lines: DriverLine[] = [];
  const adapter = await createOpenCodeAdapter(start, l => lines.push(l), fake.connect);
  await adapter.send({ t: 'send', text: 'Look', interrupt: false, attachments: [
    { name: 'shot.png', path: join(dir, 'shot.png') }, { name: 'notes.txt', path: join(dir, 'notes.txt') }, { name: 'T-1' }] });
  await until(() => data(lines, 'turn.completed').length === 1);
  const prompt = prompts(fake)[0]?.prompt as Record<string, unknown>[];
  assert.equal(prompt[0]?.type, 'text');
  assert.match(String(prompt[0]?.text), /Attached files:\n- .*shot\.png\n- .*notes\.txt$/);
  assert.deepEqual(prompt.slice(1), [{ type: 'image', mimeType: 'image/png', data: png.toString('base64') }]);
  await adapter.stop();
});

test('the shell OpenCode starts commands with does not pass the key or the driver\'s secrets on', async () => {
  const fake = new Fake();
  await (await createOpenCodeAdapter(start, () => {}, fake.connect)).stop();
  assert.equal(statSync(SHELL).mode & 0o777, 0o700);
  const hidden = { ANTHROPIC_API_KEY: 'fictional-key', OPENAI_API_KEY: 'fictional-key', OPENCODE_SERVER_PASSWORD: 'fictional-password',
    OPENCODE_CONFIG_CONTENT: '{}', WRAPT_DRIVER_NONCE: 'fictional-nonce' };
  const run = (...args: string[]) => execFileSync(SHELL, args, { encoding: 'utf8', env: { ...hidden, GROQ_API_KEY: 'kept', PATH: process.env.PATH } });
  const env = run('-c', 'env; echo "$0 $1"', 'name', 'a b');
  for (const key of Object.keys(hidden)) assert.ok(!env.includes(key), key);
  // Another tool's key is the agent's own, and the arguments arrive as they are.
  assert.match(env, /GROQ_API_KEY=kept/);
  assert.match(env, /^name a b$/m);
  // The script itself holds no secret.
  assert.doesNotMatch(readFileSync(SHELL, 'utf8'), /fictional/);
  // A shell OpenCode could not call the same way gets the system's.
  const other = openCodeEnvironment('openai/x', { HOME, SHELL: '/opt/fish/bin/fish' });
  assert.match(JSON.parse(other.OPENCODE_CONFIG_CONTENT!).shell, /\/opencode-shell\/(bash|zsh)$/);
});
