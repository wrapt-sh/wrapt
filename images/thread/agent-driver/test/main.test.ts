import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { TestContext } from 'node:test';
import { createServer } from 'node:net';
import type { Socket } from 'node:net';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { once } from 'node:events';
import { runDriver } from '../src/main.ts';
import { AgentUnavailableError } from '../src/claude-sdk.ts';
import { createClaudeAdapter } from '../src/claude.ts';
import type { QueryFactory } from '../src/claude.ts';
import { createCodexAdapter } from '../src/codex.ts';
import { OPENCODE_UNAVAILABLE } from '../src/opencode.ts';
import type { SDKMessage } from '@anthropic-ai/claude-agent-sdk';
import type { ThreadEvent } from '@openai/codex-sdk';
import type { DriverLine } from '../src/protocol.ts';
import { data, fakeClaude, fakeCodex, fixture, send, start, until } from './support.test.ts';

for (const agent of ['claude', 'codex'] as const) {
  test(`main socket: hello is first, then start/send/stop with the ${agent} adapter`, async t => {
    const directory = await mkdtemp(join(tmpdir(), 'wrapt-driver-'));
    const socketPath = join(directory, 'driver.sock');
    const server = createServer();
    t.after(async () => { server.close(); await rm(directory, { recursive: true, force: true }); });
    server.listen(socketPath);
    await once(server, 'listening');
    const connection = once(server, 'connection');
    const fake = fakeClaude(await fixture<SDKMessage>('claude/stream.jsonl'));
    const codex = fakeCodex(await fixture<ThreadEvent>('codex/stream.jsonl'));
    const driver = runDriver({ socketPath, nonce: 'FICTIONAL_NONCE', createAdapter(command, emit) {
      return command.agent === 'claude' ? createClaudeAdapter(command, emit, fake.query)
        : createCodexAdapter(command, emit, codex.factory);
    } });
    const [socket] = await connection;
    t.after(() => socket.destroy());
    const lines: DriverLine[] = [];
    let buffer = '';
    socket.on('data', (chunk: Buffer) => {
      buffer += chunk.toString();
      while (buffer.includes('\n')) {
        const end = buffer.indexOf('\n');
        lines.push(JSON.parse(buffer.slice(0, end)) as DriverLine);
        buffer = buffer.slice(end + 1);
      }
    });
    // Commands may arrive together: dispatch must preserve start before send.
    socket.write([JSON.stringify({ ...start, agent }), JSON.stringify(send())].join('\n') + '\n');
    await until(() => data(lines, 'turn.completed').length === 1);
    assert.equal(lines[0]?.t, 'hello');
    assert.deepEqual(lines[0], { t: 'hello', nonce: 'FICTIONAL_NONCE', version: '0.0.0', agent: null });
    socket.write('not-json\n{"t":"mystery"}\n');
    await until(() => lines.filter(line => line.t === 'error').length === 2);
    socket.write('{"t":"stop"}\n');
    await driver;
    await until(() => lines.at(-1)?.t === 'stopped');
    assert.equal(lines.filter(line => line.t === 'stopped').length, 1);
  });
}

test('main reports commands before start and duplicate start without replacing a running adapter', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'wrapt-driver-'));
  const socketPath = join(directory, 'driver.sock');
  const server = createServer();
  t.after(async () => { server.close(); await rm(directory, { recursive: true, force: true }); });
  server.listen(socketPath);
  await once(server, 'listening');
  const connection = once(server, 'connection');
  let creations = 0;
  const driver = runDriver({ socketPath, nonce: 'FICTIONAL_NONCE', createAdapter(command, emit) {
    creations++;
    return createClaudeAdapter(command, emit, fakeClaude().query);
  } });
  const [socket] = await connection;
  const lines: DriverLine[] = [];
  let buffer = '';
  socket.on('data', (chunk: Buffer) => {
    buffer += chunk.toString();
    const parts = buffer.split('\n'); buffer = parts.pop()!;
    lines.push(...parts.map(part => JSON.parse(part) as DriverLine));
  });
  socket.write([send(), start, start, { t: 'stop' }].map(value => JSON.stringify(value)).join('\n') + '\n');
  await driver;
  await until(() => lines.at(-1)?.t === 'stopped');
  assert.equal(creations, 1);
  assert.equal(lines.filter(line => line.t === 'error').length, 2);
  socket.destroy();
});

type AdapterFactory = NonNullable<Parameters<typeof runDriver>[0]['createAdapter']>;

async function driverSocket(t: TestContext, createAdapter: AdapterFactory, allowHalfOpen = false) {
  const directory = await mkdtemp(join(tmpdir(), 'wrapt-driver-'));
  const socketPath = join(directory, 'driver.sock');
  const server = createServer({ allowHalfOpen });
  let peer: Socket | undefined;
  let running: Promise<unknown> | undefined;
  t.after(async () => {
    peer?.destroy();
    await running;
    await new Promise<void>(resolve => server.close(() => resolve()));
    await rm(directory, { recursive: true, force: true });
  });
  server.listen(socketPath);
  await once(server, 'listening');
  const connection = once(server, 'connection');
  const driver = runDriver({ socketPath, nonce: 'FICTIONAL_NONCE', createAdapter });
  running = driver;
  const [socket] = await connection as [Socket];
  peer = socket;
  // A late send can race the driver's shutdown; it must not cause an uncaught EPIPE.
  socket.on('error', () => {});
  const ended = new Promise<void>(resolve => {
    socket.once('end', resolve);
    socket.once('close', resolve);
  });
  const lines: DriverLine[] = [];
  let buffer = '';
  socket.on('data', (chunk: Buffer) => {
    buffer += chunk.toString();
    const parts = buffer.split('\n'); buffer = parts.pop()!;
    lines.push(...parts.map(part => JSON.parse(part) as DriverLine));
  });
  const write = (...commands: unknown[]) => socket.write(commands.map(value => JSON.stringify(value)).join('\n') + '\n');
  return { driver, socket, ended, lines, write };
}

for (const failure of ['iterator throws', 'iterator ends during a turn', 'iterator ends while idle', 'query factory throws'] as const) {
  test(`main socket: Claude ${failure} flushes its completion and error, then exits with code 1 before a later send`, { timeout: 5000 }, async t => {
    const message = 'Fictional SDK failure';
    const idle = failure === 'iterator ends while idle';
    const fake = fakeClaude(idle ? [(await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!] : [],
      failure === 'iterator throws' ? new Error(message) : 'end');
    const query: QueryFactory = failure === 'query factory throws' ? () => { throw new Error(message); } : fake.query;
    let sends = 0;
    // threadd may keep its write half open while waiting for the process to exit.
    const { driver, ended, lines, write } = await driverSocket(t, (command, emit) => {
      const adapter = createClaudeAdapter(command, emit, query);
      const send = adapter.send.bind(adapter);
      adapter.send = command => { sends++; return send(command); };
      return adapter;
    }, true);
    let finished = false;
    let exitCode: unknown;
    const finishedDriver = driver.then(code => { exitCode = code; finished = true; });
    write(start, send('first'));
    await until(() => data(lines, 'turn.completed').length === 1);
    write(send('later'));
    await until(() => finished || lines.some(line => line.t === 'error' && line.code === 'agent_stopped'));
    assert.equal(exitCode, 1, 'A terminal Claude SDK failure must end the driver with code 1');
    await finishedDriver;
    await ended;
    const error = failure === 'iterator ends during a turn' ? 'Claude stream ended before turn completed'
      : idle ? 'Claude stream ended unexpectedly' : message;
    assert.deepEqual(data(lines, 'turn.completed'), [idle ? { status: 'done' } : { status: 'failed', error }]);
    assert.deepEqual(lines.filter(line => line.t === 'error'), [{ t: 'error', code: 'agent_error', message: error }]);
    const completion = lines.findIndex(line => line.t === 'event' && line.event.kind === 'turn.completed');
    assert.ok(lines.findIndex(line => line.t === 'error') > completion);
    assert.equal(data(lines, 'turn.started').length, 1);
    assert.equal(sends, 1, 'The failed adapter must not receive later sends');
    assert.equal(lines.some(line => line.t === 'stopped'), false);
    if (failure !== 'query factory throws') assert.equal(fake.closed, true);
  });
}

for (const shutdown of ['stop', 'socket close'] as const) {
  test(`main socket: Claude ${shutdown} exits cleanly with code 0`, { timeout: 5000 }, async t => {
    const fake = fakeClaude();
    const { driver, socket, ended, lines, write } = await driverSocket(t,
      (command, emit) => createClaudeAdapter(command, emit, fake.query));
    write(start, send());
    await until(() => fake.inputs.length === 1);
    if (shutdown === 'stop') write({ t: 'stop' });
    else socket.end();
    assert.equal(await driver, 0);
    await ended;
    assert.equal(fake.closed, true);
    assert.deepEqual(lines.filter(line => line.t === 'error'), []);
    if (shutdown === 'stop') {
      assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'interrupted' }]);
      assert.equal(lines.filter(line => line.t === 'stopped').length, 1);
    }
  });
}

test('main: a factory AgentUnavailableError emits one agent_unavailable line and exits 0', { timeout: 5000 }, async t => {
  const { driver, ended, lines, write } = await driverSocket(t, () => { throw new AgentUnavailableError(); });
  write(start);
  assert.equal(await driver, 0);
  await ended;
  const errors = lines.filter(line => line.t === 'error');
  assert.deepEqual(errors, [{ t: 'error', code: 'agent_unavailable', message: new AgentUnavailableError().message }]);
  assert.equal(lines.some(line => line.t === 'stopped'), false);
});

test('main: an opencode start uses the OpenCode adapter; a missing binary is agent_unavailable with its message', { timeout: 5000 }, async t => {
  // The adapter writes OpenCode's shell script into the thread's home: here a folder of the test.
  const home = await mkdtemp(join(tmpdir(), 'wrapt-driver-'));
  const saved = { WRAPT_OPENCODE_BINARY: process.env.WRAPT_OPENCODE_BINARY, HOME: process.env.HOME };
  Object.assign(process.env, { WRAPT_OPENCODE_BINARY: join(tmpdir(), 'wrapt-no-such-dir', 'opencode'), HOME: home });
  t.after(async () => {
    for (const [key, value] of Object.entries(saved)) if (value === undefined) delete process.env[key]; else process.env[key] = value;
    await rm(home, { recursive: true, force: true });
  });
  // No adapter factory: the driver's own picks the adapter from `start.agent`.
  const { driver, ended, lines, write } = await driverSocket(t, undefined as unknown as AdapterFactory);
  write({ ...start, agent: 'opencode', session: null, model: 'anthropic/claude-opus-5-5' });
  assert.equal(await driver, 0);
  await ended;
  assert.deepEqual(lines.filter(line => line.t === 'error'), [{ t: 'error', code: 'agent_unavailable', message: OPENCODE_UNAVAILABLE }]);
});

test('main: an ordinary factory error stays driver_error and keeps the socket open', { timeout: 5000 }, async t => {
  const { driver, socket, ended, lines, write } = await driverSocket(t, () => { throw new Error('boom'); });
  write(start);
  await until(() => lines.some(line => line.t === 'error'));
  assert.equal(lines.find(line => line.t === 'error')?.t === 'error' && (lines.find(line => line.t === 'error') as { code: string }).code, 'driver_error');
  socket.end();
  assert.equal(await driver, 0);
  await ended;
});
