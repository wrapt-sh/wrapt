import assert from 'node:assert/strict';
import { test } from 'node:test';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { AcpError, ENDED, NOT_STARTED, spawnAcp } from '../src/acp.ts';

// A stand-in ACP agent in a real child process (newline-delimited JSON-RPC over stdio): it answers
// `initialize`, sends a notification, asks for a permission and reports the answer, fails
// `boom`, and exits on `quit`. Fictional values only.
const AGENT = `
const rl = require('node:readline').createInterface({ input: process.stdin });
const out = m => process.stdout.write(JSON.stringify(m) + '\\n');
rl.on('line', line => {
  const m = JSON.parse(line);
  if (m.method === 'initialize') {
    out({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: 'ses_x', update: { sessionUpdate: 'hello' } } });
    out({ jsonrpc: '2.0', id: m.id, result: { protocolVersion: 1, echo: m.params } });
  } else if (m.method === 'ask') {
    out({ jsonrpc: '2.0', id: 'agent-1', method: 'session/request_permission', params: { options: [] } });
    out({ jsonrpc: '2.0', id: 'agent-2', method: 'fs/read_text_file', params: { path: '/etc/passwd' } });
    pending = m.id;
  } else if (m.id === 'agent-1') {
    answers.push(m.result);
  } else if (m.id === 'agent-2') {
    answers.push(m.error);
    out({ jsonrpc: '2.0', id: pending, result: { answers } });
  } else if (m.method === 'boom') {
    out({ jsonrpc: '2.0', id: m.id, error: { code: -32603, message: 'Fictional failure', data: { message: 'more' } } });
  } else if (m.method === 'session/cancel') {
    out({ jsonrpc: '2.0', method: 'session/update', params: { cancelled: true } });
  } else if (m.method === 'quit') {
    process.exit(3);
  }
});
let pending; const answers = [];
`;

test('spawnAcp speaks newline-delimited JSON-RPC both ways with a real process', { timeout: 10000 }, async () => {
  const peer = spawnAcp({ command: process.execPath, args: ['-e', AGENT], cwd: tmpdir(), env: { PATH: process.env.PATH ?? '' } });
  const notes: unknown[] = [];
  peer.onNotification((method, params) => notes.push([method, params]));
  peer.onRequest(async (method, params) => {
    if (method === 'session/request_permission') return { outcome: { outcome: 'selected', optionId: 'once' }, saw: params };
    throw new AcpError(-32601, `Method not found: ${method}`);
  });
  assert.deepEqual(await peer.request('initialize', { protocolVersion: 1 }), { protocolVersion: 1, echo: { protocolVersion: 1 } });
  assert.deepEqual(notes, [['session/update', { sessionId: 'ses_x', update: { sessionUpdate: 'hello' } }]]);
  assert.deepEqual(await peer.request('ask', {}), { answers: [
    { outcome: { outcome: 'selected', optionId: 'once' }, saw: { options: [] } },
    { code: -32601, message: 'Method not found: fs/read_text_file' },
  ] });
  await assert.rejects(peer.request('boom', {}), (error: unknown) =>
    error instanceof AcpError && error.code === -32603 && error.message === 'Fictional failure' &&
    JSON.stringify(error.data) === '{"message":"more"}');
  peer.notify('session/cancel', { sessionId: 'ses_x' });
  const waiting = peer.request('quit', {});
  await assert.rejects(waiting, (error: unknown) => error instanceof AcpError && error.code === ENDED);
  assert.equal(await peer.closed, 'code 3');
  await assert.rejects(peer.request('initialize', {}), (error: unknown) => error instanceof AcpError && error.code === ENDED);
});

test('spawnAcp reports a binary that cannot start as NOT_STARTED, and close ends a live one', { timeout: 10000 }, async () => {
  const missing = spawnAcp({ command: join(tmpdir(), 'wrapt-no-such-dir', 'opencode'), args: ['acp'], cwd: tmpdir(), env: {} });
  await assert.rejects(missing.request('initialize', {}), (error: unknown) => error instanceof AcpError && error.code === NOT_STARTED);
  assert.equal(await missing.closed, 'not started');
  const live = spawnAcp({ command: process.execPath, args: ['-e', 'setInterval(() => {}, 1000)'], cwd: tmpdir(), env: {} });
  await live.close();
  assert.match(await live.closed, /^signal SIGTERM$|^code /);
});
