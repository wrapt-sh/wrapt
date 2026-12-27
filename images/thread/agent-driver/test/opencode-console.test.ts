import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import type { ChildProcess } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import type { TestContext } from 'node:test';
import { fileURLToPath } from 'node:url';
import type { NewEvent } from '../src/events.ts';
import { EventStream } from '../src/opencode-guard.ts';
import type { DriverLine, StartCommand } from '../src/protocol.ts';

// The real driver process, with a small stand-in for OpenCode (`fixtures/opencode-server.mjs`). The test is
// threadd, the core (it keeps every event id once) and the person at the terminal. Fictional keys only.
const FAKE = fileURLToPath(new URL('./fixtures/opencode-server.mjs', import.meta.url));
const MAIN = fileURLToPath(new URL('../src/main.ts', import.meta.url));
const KEY = 'fictional-anthropic-key';

async function wait(what: string, done: () => boolean | Promise<boolean>): Promise<void> {
  for (const end = Date.now() + 15_000; !await done();) {
    assert.ok(Date.now() < end, `timed out: ${what}`);
    await new Promise(resolve => setTimeout(resolve, 15));
  }
}
const alive = (pid: number): boolean => { try { process.kill(pid, 0); return true; } catch { return false; } };

/** One thread: its home, what the core stored, and what threadd knows about its consoles. */
class Thread {
  readonly home: string;
  readonly stored = new Map<string, NewEvent>();
  received = 0;
  session: string | null = null;
  readonly held: string[] = [];
  readonly delivered: string[] = [];
  readonly model: string;
  private drivers: Driver[] = [];

  constructor(t: TestContext, model = 'anthropic/claude-opus-5-5') {
    this.home = mkdtempSync(join(tmpdir(), 'oc-'));
    this.model = model;
    mkdirSync(join(this.home, 'w'));
    t.after(async () => { for (const d of this.drivers) await d.kill(); rmSync(this.home, { recursive: true, force: true }); });
  }

  async start(more: Partial<StartCommand> = {}): Promise<Driver> {
    const driver = new Driver(this);
    this.drivers.push(driver);
    await driver.start({ t: 'start', agent: 'opencode', session: this.session, resume: this.session !== null, cwd: join(this.home, 'w'),
      model: this.model, permission_mode: 'autonomous', consoles: { held: this.held, delivered: this.delivered }, ...more });
    return driver;
  }

  async console(more: Partial<StartCommand> = {}): Promise<Driver> {
    const driver = await this.start({ console: randomUUID(), ...more });
    await wait('the console opens', () => driver.terminal !== undefined || driver.ended);
    assert.ok(driver.terminal, JSON.stringify(driver.lines));
    return driver;
  }

  /** The texts of the thread, in order: the person's and the agent's. */
  texts(): string[] {
    return [...this.stored.values()].flatMap(e => e.kind === 'message.user' || e.kind === 'message.agent' ? [e.data.text] : []);
  }
  of<K extends NewEvent['kind']>(kind: K) { return [...this.stored.values()].filter((e): e is Extract<NewEvent, { kind: K }> => e.kind === kind); }
  records(): string[] { try { return readdirSync(join(this.home, '.wrapt', 'opencode-console')); } catch { return []; } }
  starts(): { argv: string[]; env: Record<string, string>; pid: number }[] {
    return readFileSync(join(this.home, 'fake-starts.jsonl'), 'utf8').trim().split('\n').map(line => JSON.parse(line));
  }
  calls(): string { return readFileSync(join(this.home, 'fake-calls.txt'), 'utf8'); }
}

class Driver {
  lines: DriverLine[] = [];
  ended = false;
  terminal: Extract<DriverLine, { t: 'console' }> | undefined;
  /** The connection to the core is down: what the driver says is lost with threadd. */
  lost = false;
  private thread: Thread;
  private child!: ChildProcess;
  private write!: (line: object) => void;

  constructor(thread: Thread) { this.thread = thread; }

  async start(command: StartCommand): Promise<void> {
    const path = join(this.thread.home, `${randomUUID().slice(0, 8)}.sock`);
    const server = createServer().listen(path);
    const connected = once(server, 'connection');
    this.child = spawn(process.execPath, [MAIN], { stdio: 'ignore', env: {
      PATH: process.env.PATH, HOME: this.thread.home, SHELL: '/bin/bash', WRAPT_OPENCODE_BINARY: FAKE, WRAPT_THREADD_SOCKET: path,
      WRAPT_DRIVER_NONCE: 'fictional-nonce', ANTHROPIC_API_KEY: KEY, WRAPT_MCP_URL: 'https://wrapt.example/mcp', WRAPT_MCP_LOCAL_URL: 'http://127.0.0.1:9/mcp',
    } });
    this.child.once('exit', () => { this.ended = true; server.close(); });
    const [socket] = await connected;
    this.write = line => socket.write(JSON.stringify(line) + '\n');
    let rest = '';
    socket.on('error', () => {});
    socket.on('data', (chunk: Buffer) => {
      const lines = (rest + chunk).split('\n');
      rest = lines.pop()!;
      for (const line of lines) this.line(JSON.parse(line));
    });
    this.write(command);
  }

  private line(line: DriverLine): void {
    this.lines.push(line);
    if (line.t === 'console') this.terminal = line;
    if (line.t === 'session') this.thread.session = line.session_id;
    if (this.lost) return;
    if (line.t === 'event') {
      this.thread.received++;
      if (!this.thread.stored.has(line.event.event_id)) this.thread.stored.set(line.event.event_id, line.event);
    }
    if (line.t === 'console_closed') this.thread.held.push(line.console);
  }

  send(command: object): void { this.write(command); }
  async stop(): Promise<void> {
    this.send({ t: 'stop' });
    await wait('the driver ends', () => this.ended);
  }
  async kill(): Promise<void> {
    if (this.ended) return;
    this.child.kill('SIGKILL');
    await wait('the driver is gone', () => this.ended);
  }
  get busy(): boolean | undefined { return this.lines.flatMap(l => l.t === 'state' ? [l.busy] : []).at(-1); }

  // ---- the person at the terminal ---------------------------------------------------------------
  async ask(method: string, path: string, body?: object, headers: object = {}): Promise<{ status: number; body: any }> {
    const { argv, env } = this.terminal!;
    const response = await fetch(argv[argv.indexOf('--server') + 1] + path.replace('SES', this.thread.session!), { method, body: body ? JSON.stringify(body) : null,
      headers: { authorization: `Basic ${Buffer.from(`opencode:${env.OPENCODE_SERVER_PASSWORD}`).toString('base64')}`, 'content-type': 'application/json', ...headers } });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : undefined };
  }
  type(text: string) { return this.ask('POST', '/api/session/SES/prompt', { text }); }
  async said(text: string): Promise<void> { await wait(`"${text}" in the thread`, () => this.thread.texts().includes(text)); }
}

test('a first console creates the conversation, and what is typed is in the thread', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  assert.match(thread.session!, /^ses_/);
  assert.deepEqual(thread.of('system').map(e => e.data.code), ['session.started']);
  await driver.type('Hello');
  await driver.said('Reply to: Hello');
  await wait('idle', () => !driver.busy && thread.of('turn.completed').length === 1);
  assert.deepEqual(thread.texts(), ['Hello', 'Reply to: Hello']);
  assert.ok([...thread.stored.values()].every(e => e.origin === 'console'));
  assert.deepEqual(thread.of('context.report')[0]!.data, { used: 12, window: 1000 });
  await driver.stop();
  assert.deepEqual(driver.lines.slice(-2).map(l => l.t), ['console_closed', 'stopped']);
  assert.ok(thread.starts().every(s => !alive(s.pid)), 'no server is left');
});

test('the terminal gets no secret of the account, and the isolation of the server', async t => {
  const thread = new Thread(t);
  const { terminal } = await thread.console();
  const [server] = thread.starts();
  assert.deepEqual(server!.argv, ['serve', '--stdio', '--port', '0']);
  assert.equal(server!.env.ANTHROPIC_API_KEY, KEY);
  assert.equal(terminal!.env.OPENCODE_CONFIG_PROJECT_DISABLE, '1');
  assert.equal(server!.env.OPENCODE_CONFIG_PROJECT_DISABLE, '1');
  const said = JSON.stringify(terminal);
  assert.ok(!said.includes(KEY) && !said.includes(server!.env.OPENCODE_SERVER_PASSWORD!) && !said.includes('fictional-nonce'));
  assert.deepEqual(terminal!.argv.slice(-2), ['--session', thread.session]);
  const config = JSON.parse(server!.env.OPENCODE_CONFIG_CONTENT!);
  assert.deepEqual([config.share, config.update, config.automations, config.enabled_providers], ['disabled', 'disable', false, ['anthropic']]);
  assert.deepEqual(config.policies.map((p: { action: string; effect: string }) => [p.action, p.effect]),
    [['integration.connect', 'deny'], ['experimental.server.pair', 'deny']]);
  assert.deepEqual(config.mcp.servers.wrapt, { type: 'remote', url: 'http://127.0.0.1:9/mcp' });
});

test('the terminal starts in a folder without plugins above it, and works on the workspace', async t => {
  const thread = new Thread(t);
  const { terminal, ask } = await thread.console().then(d => ({ terminal: d.terminal!, ask: d.ask.bind(d) }));
  const own = realpathSync(join(thread.home, '.wrapt', 'opencode-terminal'));
  assert.equal(terminal.cwd, own);
  // OpenCode's terminal looks for `.opencode/plugins` from here up to the first git root: this folder.
  assert.deepEqual(readdirSync(own), ['.git']);
  const at = (path: string) => `/api/fs/list?${new URLSearchParams({ 'location[directory]': path })}`;
  await ask('GET', at(own));
  await ask('GET', at('/elsewhere'));
  assert.deepEqual(thread.calls().split('\n').filter(call => call.includes('/api/fs/list')),
    [`GET /api/fs/list in ${join(thread.home, 'w')}`, 'GET /api/fs/list in /elsewhere']);
});

test('a command typed with ! does not see the key', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.ask('POST', '/api/session/SES/shell', { command: 'env; echo "shell: $0"' });
  await wait('the command ends', () => thread.of('tool.completed').length === 1);
  const { output } = thread.of('tool.completed')[0]!.data;
  assert.match(output!, /shell: \/bin\/bash/);
  assert.match(output!, /HOME=/);
  assert.doesNotMatch(output!, /ANTHROPIC|SERVER_PASSWORD|CONFIG_CONTENT|NONCE|fictional/);
  assert.equal(thread.of('message.user')[0]!.data.text, '!env; echo "shell: $0"');
});

test('without its shell script the console does not open', async t => {
  const thread = new Thread(t);
  writeFileSync(join(thread.home, '.wrapt'), 'a file where the folder should be');
  const driver = await thread.start({ console: randomUUID() });
  await wait('an error', () => driver.lines.some(l => l.t === 'error'));
  assert.equal(driver.terminal, undefined);
  // threadd tells the person why, and the chat keeps the agent.
  const error = driver.lines.find(l => l.t === 'error')!;
  assert.equal(error.code, 'console_failed');
  assert.match(String(error.message), /\S/);
  assert.equal(driver.lines.filter(l => l.t === 'error' && l.code === 'console_failed').length, 1);
});

test('what a thread does not allow is refused with the reason', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  const model = (providerID: string, id: string, variant?: string) => driver.ask('POST', '/api/session/SES/model', { model: { providerID, id, variant } });
  assert.deepEqual(await driver.ask('POST', '/api/session', {}), { status: 400,
    body: { _tag: 'InvalidRequestError', message: 'A Wrapt thread is one conversation. Start a new thread in Wrapt.' } });
  assert.equal((await driver.ask('POST', '/api/session/SES/fork', {})).status, 400);
  assert.match((await model('openai', 'gpt-x')).body.message, /runs on Anthropic models/);
  assert.match((await model('anthropic', 'claude-haiku-5-5', 'minimal')).body.message, /no effort "minimal"/);
  for (const [method, path] of [['POST', '/api/credential'], ['GET', '/api/credential'], ['POST', '/api/pty'], ['GET', '/api/pty'], ['POST', '/api/pair'],
    ['POST', '/api/plugin/update'], ['PATCH', '/api/experimental/config'], ['POST', '/api/integration/anthropic/connect/key'], ['DELETE', '/api/session/SES'],
    ['POST', '/api/session/SES/move'], ['POST', '/api/session/SES/generate'], ['POST', '/api/worktree'], ['GET', '/api/session/ses_other/message'],
    ['POST', '/api/session/ses_other/prompt'], ['POST', '/api/session/SES/x/../../../pty'], ['POST', '/api/session/SES%2Fprompt']] as const) {
    const answer = await driver.ask(method, path, method === 'GET' ? undefined : {});
    assert.deepEqual([path, answer.status, answer.body.message], [path, 400, 'Not available in a Wrapt thread.']);
  }
  // Nothing of that reached OpenCode.
  assert.doesNotMatch(thread.calls(), /credential|pty|pair|plugin|config|integration|fork|move|generate|worktree/);
  // The terminal's own variables for commands are answered and dropped.
  assert.equal((await driver.ask('PUT', '/api/session/SES/environment', { variables: {} })).status, 204);
  assert.doesNotMatch(thread.calls(), /environment/);
  assert.equal((await driver.ask('GET', '/api/model', undefined, { authorization: 'Basic d3Jvbmc6cHc=' })).status, 401);
  assert.deepEqual((await driver.ask('GET', '/api/provider')).body.data, [{ id: 'anthropic' }]);
});

test('a model and an effort chosen in the terminal are told to the thread', async t => {
  const thread = new Thread(t);
  const driver = await thread.console({ effort: 'high' });
  assert.deepEqual(thread.of('system').map(e => e.data.code), ['session.started'], 'the thread\'s own model is no change');
  await driver.ask('POST', '/api/session/SES/model', { model: { providerID: 'anthropic', id: 'claude-haiku-5-5', variant: 'low' } });
  await wait('the change', () => thread.of('system').length === 2);
  const { code, model, effort } = thread.of('system')[1]!.data;
  assert.deepEqual([code, model, effort], ['model.changed', 'anthropic/claude-haiku-5-5', 'low']);
});

test('a hosted Ollama model is neither listed nor allowed, also for a subagent', async t => {
  const thread = new Thread(t, 'ollama/stub:latest');
  const driver = await thread.console();
  const starts = thread.starts();
  assert.equal(starts.length, 2, 'started again without the hosted model');
  assert.ok(!alive(starts[0]!.pid));
  assert.deepEqual(JSON.parse(starts[1]!.env.OPENCODE_CONFIG_CONTENT!).providers, { ollama: { models: { 'big:cloud': { disabled: true } } } });
  assert.ok(starts.every(s => s.env.ANTHROPIC_API_KEY === undefined), 'no vendor\'s key');
  assert.deepEqual((await driver.ask('GET', '/api/model')).body.data.map((m: { id: string }) => m.id), ['stub:latest', 'other:latest']);
  const refused = await driver.ask('POST', '/api/session/SES/model', { model: { providerID: 'ollama', id: 'big:cloud' } });
  assert.match(refused.body.message, /not on this computer/);
});

test('a permission is answered at once', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.type('ask');
  await driver.said('Reply to: ask');
  assert.deepEqual(JSON.parse(readFileSync(join(thread.home, 'fake-replies.jsonl'), 'utf8')), { decision: 'once' });
});

test('a new conversation: the terminal, which left for an empty page, is led back', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  const { argv, env } = driver.terminal!;
  const stream = await fetch(`${argv[argv.indexOf('--server') + 1]}/api/event`, { headers: { authorization: `Basic ${Buffer.from(`opencode:${env.OPENCODE_SERVER_PASSWORD}`).toString('base64')}` } });
  let events = '';
  void (async () => { for await (const chunk of stream.body!) events += Buffer.from(chunk).toString(); })().catch(() => {});
  await driver.ask('POST', '/api/session', {});
  await wait('the two events', () => events.includes('tui.toast.show') && events.endsWith('\n\n'));
  const told = events.split('\n\n').flatMap(e => e.startsWith('data: ') ? [JSON.parse(e.slice(6))] : []).filter(e => e.type.startsWith('tui.'));
  assert.deepEqual(told.map(e => [e.type, e.location.directory, e.data.sessionID ?? e.data.message]), [
    ['tui.session.select', join(thread.home, 'w'), thread.session],
    ['tui.toast.show', join(thread.home, 'w'), 'A Wrapt thread is one conversation. Start a new thread in Wrapt.']]);
});

test('an event of ours never lands inside one of OpenCode', async () => {
  const stream = new EventStream();
  stream.write('data: {"a":');
  stream.say('data: ours\n\n');
  stream.write('1}\n');
  stream.write('\ndata: 2\n\n');
  stream.say('data: last\n\n');
  stream.end();
  assert.equal(Buffer.concat(await stream.toArray()).toString(), 'data: {"a":1}\n\ndata: 2\n\ndata: ours\n\ndata: last\n\n');
});

test('a subagent may be looked at, not talked to; another conversation neither', async t => {
  const thread = new Thread(t);
  await (await thread.console()).stop();
  const path = join(thread.home, 'fake-opencode.json');
  const store = JSON.parse(readFileSync(path, 'utf8'));
  const session = (id: string, parentID?: string) => ({ id, parentID, messages: [], inbox: [] });
  Object.assign(store.sessions, { ses_child: session('ses_child', thread.session!), ses_grandchild: session('ses_grandchild', 'ses_child'), ses_other: session('ses_other') });
  writeFileSync(path, JSON.stringify(store));
  const driver = await thread.console();
  assert.deepEqual((await driver.ask('GET', '/api/session')).body.data.map((s: { id: string }) => s.id), [thread.session, 'ses_child', 'ses_grandchild']);
  assert.equal((await driver.ask('GET', '/api/session/ses_grandchild/message')).status, 200);
  assert.equal((await driver.ask('POST', '/api/session/ses_child/interrupt', {})).status, 200);
  // OpenCode's undo waits first; the fake server has no such route.
  for (const id of ['SES', 'ses_child']) assert.equal((await driver.ask('POST', `/api/experimental/session/${id}/wait`, {})).status, 404);
  assert.equal((await driver.ask('POST', '/api/session/ses_child/prompt', { text: 'x' })).status, 400);
  assert.equal((await driver.ask('GET', '/api/session/ses_other/message')).status, 400);
});

test('interrupt ends the turn and the commands typed with !', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.type('hang');
  await driver.ask('POST', '/api/session/SES/shell', { command: 'exec sleep 60' });
  await wait('both run', () => driver.busy === true && thread.of('tool.started').length === 1);
  driver.send({ t: 'interrupt' });
  await wait('idle', () => driver.busy === false);
  assert.deepEqual(thread.of('turn.completed').map(e => e.data.status), ['interrupted']);
});

test('plan mode does not follow the person into the chat', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.ask('POST', '/api/session/SES/agent', { agent: 'plan' });
  await driver.stop();
  const store = JSON.parse(readFileSync(join(thread.home, 'fake-opencode.json'), 'utf8'));
  assert.equal(store.sessions[thread.session!].agent, 'build');
});

// ---- every message exactly once -------------------------------------------------------------------

/** Each text once in what the core stored, every turn begun and ended once. */
function exactlyOnce(thread: Thread, texts: string[]): void {
  assert.deepEqual(thread.texts().toSorted(), texts.toSorted());
  const turns = (kind: 'turn.started' | 'turn.completed') => thread.of(kind).map(e => e.turn).toSorted();
  assert.deepEqual(turns('turn.started'), turns('turn.completed'));
  assert.equal(new Set(turns('turn.started')).size, turns('turn.started').length);
}

test('chat, console, chat: one conversation, every message once', async t => {
  const thread = new Thread(t);
  const first = await thread.console();
  await first.type('One');
  await first.said('Reply to: One');
  await first.stop();
  const chat = await thread.start();
  chat.send({ t: 'send', text: 'Two', attachments: [], interrupt: false });
  await chat.said('Chat reply to: Two');
  await chat.stop();
  const session = thread.session;
  const second = await thread.console();
  assert.equal(thread.session, session);
  await second.type('Three');
  await second.said('Reply to: Three');
  await second.stop();
  // The core stored the person's chat message itself; the driver does not repeat it.
  exactlyOnce(thread, ['One', 'Reply to: One', 'Chat reply to: Two', 'Three', 'Reply to: Three']);
});

test('the driver killed in a turn: the next start reads it, once', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.type('One');
  await driver.said('Reply to: One');
  await driver.type('hang');
  await driver.said('hang');
  await driver.kill();
  await wait('its server ends', () => thread.starts().every(s => !alive(s.pid)));
  const chat = await thread.start();
  await wait('recovered', () => chat.lines.some(l => l.t === 'console_closed'));
  exactlyOnce(thread, ['One', 'Reply to: One', 'hang']);
  assert.equal(thread.of('turn.completed').at(-1)!.data.status, 'interrupted');
  chat.send({ t: 'send', text: 'Two', attachments: [], interrupt: false });
  await chat.said('Chat reply to: Two');
  await chat.stop();
  // threadd restarts and knows nothing: read once more, nothing new, and nothing of the chat.
  thread.held.length = 0;
  const before = thread.stored.size;
  const again = await thread.start();
  await wait('read again', () => again.lines.some(l => l.t === 'console_closed'));
  await again.stop();
  assert.equal(thread.stored.size, before);
});

test('killed before anything was read: nothing is lost', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  driver.lost = true;
  await driver.type('One');
  await wait('OpenCode has the reply', () => readFileSync(join(thread.home, 'fake-opencode.json'), 'utf8').includes('"idle"'));
  await driver.kill();
  await (await thread.start()).stop();
  exactlyOnce(thread, ['One', 'Reply to: One']);
});

test('OpenCode\'s server ends while the console is open: back to the chat with everything once', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.type('One');
  await driver.said('Reply to: One');
  await driver.type('die');
  await wait('the driver ends', () => driver.ended);
  assert.ok(driver.lines.some(l => l.t === 'error' && l.code === 'agent_exited'));
  const next = await thread.console();
  await next.type('Two');
  await next.said('Reply to: Two');
  await next.stop();
  exactlyOnce(thread, ['One', 'Reply to: One', 'die', 'Two', 'Reply to: Two']);
});

test('a switch in the moment a reply finishes', async t => {
  // The stop comes at every moment around the end of a reply of 120 ms.
  for (const moment of [60, 110, 118, 120, 122, 130, 180]) {
    const thread = new Thread(t);
    const driver = await thread.console();
    const started = Date.now();
    await driver.type('slow 120');
    await new Promise(resolve => setTimeout(resolve, Math.max(0, started + moment - Date.now())));
    await driver.stop();
    const chat = await thread.start();
    chat.send({ t: 'send', text: 'Next', attachments: [], interrupt: false });
    await chat.said('Chat reply to: Next');
    await chat.stop();
    const [, reply] = thread.texts();
    assert.ok(reply === 'Reply to: slow 120' || reply === 'cut', `${moment} ms: ${reply}`);
    exactlyOnce(thread, ['slow 120', reply!, 'Chat reply to: Next']);
  }
});

test('two consoles whose events never arrived are both read again after a restart', async t => {
  const thread = new Thread(t);
  for (const text of ['One', 'Two']) {
    const driver = await thread.console();
    driver.lost = true;
    await driver.type(text);
    await wait('OpenCode has the reply', () => readFileSync(join(thread.home, 'fake-opencode.json'), 'utf8').includes(`Reply to: ${text}`));
    // threadd held the first one when it started the second: it names it, so it is left alone.
    await driver.stop();
    thread.held.push(...driver.lines.flatMap(l => l.t === 'console_closed' ? [l.console] : []));
  }
  assert.equal(thread.records().length, 2);
  assert.deepEqual(thread.texts(), []);
  const ids = thread.held.splice(0);
  const chat = await thread.start();
  await wait('both recovered', () => thread.held.length === 2);
  await chat.stop();
  assert.deepEqual(thread.held, ids, 'oldest first');
  exactlyOnce(thread, ['One', 'Reply to: One', 'Two', 'Reply to: Two']);
  // Once the core has them, their records go.
  thread.delivered.push(...thread.held.splice(0));
  await (await thread.start()).stop();
  assert.deepEqual(thread.records(), []);
});

test('an undo and then a crash: what was undone is still in the thread', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  driver.lost = true;
  const { body } = await driver.type('One');
  await wait('OpenCode has the reply', () => readFileSync(join(thread.home, 'fake-opencode.json'), 'utf8').includes('"idle"'));
  await driver.ask('POST', '/api/session/SES/revert/stage', { messageID: body.data.id });
  await driver.type('Two');
  await wait('the first message is gone', () => { const s = readFileSync(join(thread.home, 'fake-opencode.json'), 'utf8'); return s.includes('Reply to: Two') && !s.includes('Reply to: One'); });
  await driver.kill();
  await (await thread.start()).stop();
  exactlyOnce(thread, ['One', 'Reply to: One', 'Two', 'Reply to: Two']);
});

const store = (thread: Thread): string => readFileSync(join(thread.home, 'fake-opencode.json'), 'utf8');

test('messages undone before they were read are in the thread', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  // Faster than the reading, which looks every 150 ms: a new message removes what was undone.
  const texts: string[] = [];
  for (let n = 1; n <= 8; n++) {
    const { body } = await driver.type(`Round ${n}`);
    await wait('OpenCode has the reply', () => store(thread).includes(`Reply to: Round ${n}`));
    await driver.ask('POST', '/api/session/SES/revert/stage', { messageID: body.data.id });
    texts.push(`Round ${n}`, `Reply to: Round ${n}`);
  }
  await driver.stop();
  exactlyOnce(thread, texts);
});

test('an undo in the next console keeps what the one before has not delivered', async t => {
  const thread = new Thread(t);
  const first = await thread.console();
  first.lost = true;
  const { body } = await first.type('One');
  await wait('OpenCode has the reply', () => store(thread).includes('"idle"'));
  await first.stop();
  thread.held.push(thread.records()[0]!.replace('.json', '')); // threadd has the events, the core does not yet
  const second = await thread.console();
  second.lost = true;
  await second.ask('POST', '/api/session/SES/revert/stage', { messageID: body.data.id });
  await second.type('Two');
  await wait('the first message is gone', () => store(thread).includes('Reply to: Two') && !store(thread).includes('Reply to: One'));
  await second.kill();
  thread.held.length = 0; // threadd ended too, and with it what it held
  await (await thread.start()).stop();
  exactlyOnce(thread, ['One', 'Reply to: One', 'Two', 'Reply to: Two']);
});

for (const crash of [false, true]) {
  test(`a message taken back ${crash ? 'after a crash' : 'when the console closes'} is named, also when that was not delivered`, async t => {
    const thread = new Thread(t);
    const driver = await thread.console();
    driver.lost = true;
    await driver.type('hang');
    await driver.type('Waiting one');
    await wait('it waits', () => store(thread).includes('Waiting one'));
    if (crash) {
      await driver.kill();
      const next = await thread.start();
      next.lost = true;
      await wait('it is taken back', () => next.lines.some(l => l.t === 'console_closed'));
      await next.kill();
    } else await driver.stop();
    assert.ok(!store(thread).includes('Waiting one'));
    await (await thread.start()).stop();
    assert.deepEqual(thread.of('system').filter(e => e.data.code === 'console.unsent').map(e => e.data.text), ['Not sent, because the console closed first: Waiting one']);
    exactlyOnce(thread, crash ? ['hang'] : ['hang', 'cut']);
  });
}

test('a message still waiting when the console closes is named, and does not reach the agent later', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.type('hang');
  await driver.said('hang');
  await driver.type('Waiting one');
  await driver.stop();
  assert.deepEqual(thread.of('system').at(-1)!.data, { code: 'console.unsent', text: 'Not sent, because the console closed first: Waiting one' });
  exactlyOnce(thread, ['hang', 'cut']);
  const store = JSON.parse(readFileSync(join(thread.home, 'fake-opencode.json'), 'utf8'));
  assert.deepEqual(store.sessions[thread.session!].inbox, []);
});

test('a conversation that is gone does not keep the agent from starting', async t => {
  const thread = new Thread(t);
  const driver = await thread.console();
  await driver.type('One');
  await driver.said('Reply to: One');
  await driver.kill();
  writeFileSync(join(thread.home, 'fake-opencode.json'), JSON.stringify({ sessions: {}, next: 100 }));
  const next = await thread.console();
  assert.ok(thread.of('system').some(e => e.data.code === 'console.unrecovered'));
  assert.ok(thread.of('system').some(e => e.data.code === 'session.restarted'));
  await next.type('Two');
  await next.said('Reply to: Two');
});
