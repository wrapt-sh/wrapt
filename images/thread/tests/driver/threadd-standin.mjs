#!/usr/bin/env node
// Minimal threadd peer. Usage: node threadd-standin.mjs script.json [driver.ts]
// Inherits the caller's agent environment; adds a private socket and a fresh hello nonce.
// Script: {timeout_ms?, steps:[{send:{...}} | {wait:{t?,kind?,data?,busy?},timeout_ms?} |
//   {approve:"allow_once"|"allow_thread"|"deny",message?} |
//   {wait_request:{url:"http://mock/_requests",match:{...}},timeout_ms?} |
//   {rotate_token:"fictional-b",records_url:"http://mock/_requests"}]}
// Optional spec.allow_error_codes: ["agent_unavailable"] lists driver error codes that are expected and do not fail the
// script (any other error line still does); the error line is printed like every other line.
// Run `--forwarder [control.sock]` separately as root for the entire case (including console).
// Script rotation sends {t:"rotate_token",token} on that private Unix control socket, then records
// the mock's request boundary as test.token_rotated on stdout (no writable fixture directory needed).
// The driver and agent children never receive the bearer in their env.
// Every received protocol line is printed unchanged as JSONL, including a bad hello or error.
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer } from 'node:net';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';
import { controlForwarder, startForwarder } from './mcp-forwarder.mjs';

if (process.argv[2] === '--forwarder') {
  const forwarder = await startForwarder({ controlPath: process.argv[3] ?? '/run/wrapt/test-mcp-forwarder.sock' });
  process.stderr.write(`stand-in MCP forwarder listening at ${forwarder.url}\n`);
  await new Promise(resolve => { process.once('SIGTERM', resolve); process.once('SIGINT', resolve); });
  await forwarder.close();
} else {
const spec = JSON.parse(await readFile(process.argv[2], 'utf8'));
if (!Array.isArray(spec.steps)) throw new Error('script.steps must be an array');
const driver = process.argv[3] ?? '/opt/wrapt/agent-driver/src/main.ts';
const timeout = spec.timeout_ms ?? 60000;
const nonce = randomBytes(32).toString('hex');
// Short enough for sockaddr_un on Linux and macOS, even when TMPDIR has a long name.
const directory = await mkdtemp('/tmp/hxd-');
const socketPath = `${directory}/driver.sock`;
const lines = [];
let peer, child, failure, exitInfo, cursor = 0;
const server = createServer(socket => {
  if (peer) { socket.destroy(); failure = 'a second driver connected'; return; }
  peer = socket;
  socket.on('error', error => { failure ??= `socket error: ${error.message}`; });
  const reader = createInterface({ input: socket, crlfDelay: Infinity });
  reader.on('line', raw => {
    let line;
    try { line = JSON.parse(raw); }
    catch { failure = `driver emitted invalid JSON: ${raw}`; return; }
    process.stdout.write(`${JSON.stringify(line)}\n`);
    lines.push(line);
    if (lines.length === 1 && (line.t !== 'hello' || line.nonce !== nonce)) failure = 'first line must be hello with the expected nonce';
    if (line.t === 'error' && !(spec.allow_error_codes ?? []).includes(line.code)) failure = `driver error: ${line.code}: ${line.message}`;
  });
});
server.on('error', error => { failure ??= `server error: ${error.message}`; });
const subset = (value, expected) => expected !== null && typeof expected === 'object'
  ? value !== null && typeof value === 'object' && Object.entries(expected).every(([k, v]) => subset(value[k], v))
  : value === expected;
const describe = value => JSON.stringify(value);
function checkFailure() {
  if (failure) throw new Error(failure);
}
async function waitLine(match, ms = timeout) {
  const deadline = Date.now() + ms;
  while (true) {
    checkFailure();
    for (; cursor < lines.length; cursor++) {
      const line = lines[cursor];
      const candidate = match.kind ? (line.t === 'event' ? line.event : undefined) : line;
      if (subset(candidate, match)) { cursor++; return line; }
    }
    if (exitInfo) throw new Error(`driver exited ${describe(exitInfo)} before ${describe(match)}`);
    if (Date.now() >= deadline) throw new Error(`timed out after ${ms} ms waiting for ${describe(match)}; received ${lines.length} lines`);
    await sleep(10);
  }
}
function send(line) {
  checkFailure();
  if (!peer || peer.destroyed || peer.writableEnded) throw new Error(`cannot send ${describe(line)}: driver socket closed`);
  peer.write(`${JSON.stringify(line)}\n`);
}
async function waitRequest(step, ms) {
  const deadline = Date.now() + ms;
  let evidence = 'no HTTP response';
  while (Date.now() < deadline) {
    checkFailure();
    if (exitInfo) throw new Error(`driver exited ${describe(exitInfo)} while waiting for mock request`);
    try {
      const res = await fetch(step.url, { signal: AbortSignal.timeout(Math.max(1, Math.min(2000, deadline - Date.now()))) });
      evidence = await res.text();
      if (res.ok && evidence.trim().split('\n').filter(Boolean).map(JSON.parse).some(line => subset(line, step.match))) return;
    } catch (error) { evidence = String(error); }
    await sleep(50);
  }
  throw new Error(`timed out waiting for mock request ${describe(step.match)} at ${step.url}; evidence: ${evidence}`);
}
async function waitExit(ms) {
  const deadline = Date.now() + ms;
  while (!exitInfo) {
    if (Date.now() >= deadline) throw new Error(`driver did not exit within ${ms} ms after stopped`);
    await sleep(10);
  }
}
// Only this script's detached child process group is ever signalled (including its SDK subprocesses).
function signalChild(signal) {
  if (child?.pid) {
    try { process.kill(-child.pid, signal); }
    catch (error) { if (error.code !== 'ESRCH') throw error; }
  }
}
let succeeded = false;
try {
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(socketPath, () => { server.off('error', reject); resolve(); });
  });
  const driverEnv = { ...process.env, WRAPT_THREADD_SOCKET: socketPath, WRAPT_DRIVER_NONCE: nonce };
  delete driverEnv.WRAPT_TOKEN;
  child = spawn(process.execPath, ['--disable-warning=ExperimentalWarning', driver], {
    env: driverEnv,
    stdio: ['ignore', 'ignore', 'pipe'], detached: true,
  });
  // The host test starts its independent root auditor from this marker. Native SDK processes
  // may deny /proc reads to dev; such a failure must never stop this protocol peer's turns.
  if (spec.assert_no_wrapt_bearer) process.stdout.write(`${JSON.stringify({ t: 'test.driver_started', driver_pid: child.pid })}\n`);
  child.stderr.on('data', chunk => process.stderr.write(chunk));
  child.once('error', error => { failure = `cannot spawn driver: ${error.message}`; });
  child.once('exit', (code, signal) => { exitInfo = { code, signal }; });
  await waitLine({ t: 'hello' });
  for (const [index, step] of spec.steps.entries()) {
    process.stderr.write(`stand-in step ${index + 1}: ${describe(step.rotate_token !== undefined ? { ...step, rotate_token: '[redacted]' } : step)}\n`);
    const ms = step.timeout_ms ?? timeout;
    if (step.send) send(step.send);
    else if (step.wait) await waitLine(step.wait, ms);
    else if (step.approve) {
      if (!['allow_once', 'allow_thread', 'deny'].includes(step.approve)) throw new Error(`invalid approval decision: ${step.approve}`);
      const line = await waitLine({ kind: 'approval.requested' }, ms);
      const approval_id = line.event.data.approval_id;
      if (typeof approval_id !== 'string') throw new Error('approval.requested has no approval_id');
      send({ t: 'approve', approval_id, decision: step.approve, ...(step.message ? { message: step.message } : {}) });
    } else if (step.wait_request) await waitRequest(step.wait_request, ms);
    else if (step.rotate_token !== undefined) {
      await controlForwarder(process.env.WRAPT_TEST_MCP_CONTROL ?? '/run/wrapt/test-mcp-forwarder.sock',
        { t: 'rotate_token', token: step.rotate_token });
      const response = await fetch(step.records_url, { signal: AbortSignal.timeout(ms) });
      if (!response.ok) throw new Error('could not record rotation request boundary');
      const records = (await response.text()).trim().split('\n').filter(Boolean).map(JSON.parse);
      process.stdout.write(`${JSON.stringify({ t: 'test.token_rotated', requests: records.length })}\n`);
    }
    else throw new Error(`unknown script step ${index + 1}: ${describe(step)}`);
  }
  await waitExit(10000);
  checkFailure();
  if (exitInfo.code !== 0) throw new Error(`driver exit: ${describe(exitInfo)}`);
  succeeded = true;
} catch (error) {
  process.stderr.write(`threadd-standin: ${error.message}\nreceived lines:\n${lines.map(describe).join('\n')}\n`);
  process.exitCode = 1;
} finally {
  peer?.destroy();
  if (!succeeded) {
    signalChild('SIGTERM');
    if (child && !exitInfo) await Promise.race([new Promise(resolve => child.once('exit', resolve)), sleep(1000, undefined, { ref: false })]);
    signalChild('SIGKILL');
  }
  await new Promise(resolve => server.close(resolve));
  await rm(directory, { recursive: true, force: true });
}
}
