// Test the stand-in locally with a tiny protocol peer; no SDK, credential store or model calls.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtemp, writeFile, rm } from 'node:fs/promises';
import { test } from 'node:test';
import { createServer } from 'node:http';
import { fileURLToPath } from 'node:url';
import { auditAgentEnvironment } from './agent-environment-audit.mjs';

const standin = fileURLToPath(new URL('threadd-standin.mjs', import.meta.url));
async function trial(steps, extraEnv = {}, extraSpec = {}) {
  const dir = await mkdtemp('/tmp/hxd-test-');
  try {
    await writeFile(`${dir}/peer.mjs`, `
      import { createConnection } from 'node:net';
      import { createInterface } from 'node:readline';
      const socket = createConnection(process.env.WRAPT_THREADD_SOCKET);
      const emit = line => socket.write(JSON.stringify(line)+'\\n');
      socket.on('connect', () => emit({t:'hello',nonce:process.env.WRONG_NONCE || process.env.WRAPT_DRIVER_NONCE,version:'test',agent:null}));
      createInterface({input:socket}).on('line', async raw => {
        const line = JSON.parse(raw);
        if(line.t==='start' && process.env.START_ERROR) { emit({t:'error',code:process.env.START_ERROR,message:'fictional'}); socket.end(() => process.exit(0)); return; }
        if(line.t==='start') emit({t:'session',session_id:'fictional-session'});
        if(line.t==='send' && process.env.MCP_LOOPBACK_URL) {
          if (process.env.WRAPT_TOKEN !== undefined) throw new Error('driver inherited a Wrapt bearer');
          const response = await fetch(process.env.MCP_LOOPBACK_URL, {method:'POST',body:'fictional-mcp-body'});
          if (!response.ok) throw new Error('MCP call failed: '+response.status);
          await response.text();
          emit({t:'event',event:{kind:'turn.completed',data:{status:'done'}}});
          emit({t:'state',busy:false});
        } else if(line.t==='send' && !process.env.QUIET) {
          emit({t:'state',busy:true});
          emit({t:'event',event:{kind:'approval.requested',data:{approval_id:'fictional-approval'}}});
        }
        if(line.t==='approve') {
          emit({t:'event',event:{kind:'approval.resolved',data:{decision:line.decision}}});
          emit({t:'event',event:{kind:'turn.completed',data:{status:'done'}}});
          emit({t:'state',busy:false});
        }
        if(line.t==='stop') {emit({t:'stopped'}); socket.end();}
      });
    `);
    await writeFile(`${dir}/script.json`, JSON.stringify({ timeout_ms: 3000, ...extraSpec, steps }));
    const child = spawn(process.execPath, [standin, `${dir}/script.json`, `${dir}/peer.mjs`], { env: { PATH: process.env.PATH, ...extraEnv }, stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '', stderr = '';
    child.stdout.on('data', b => { stdout += b; });
    child.stderr.on('data', b => { stderr += b; });
    const code = await new Promise((resolve, reject) => { child.once('error', reject); child.once('close', resolve); });
    return { code, stderr, lines: stdout.trim() ? stdout.trim().split('\n').map(JSON.parse) : [] };
  } finally { await rm(dir, { recursive: true, force: true }); }
}

test('nonce handshake, buffered ordered waits, approval reply, idle, stopped and child exit', async () => {
  const result = await trial([
    { send: { t: 'start' } }, { wait: { t: 'session' } },
    { send: { t: 'send' } }, { approve: 'deny' },
    { wait: { kind: 'approval.resolved', data: { decision: 'deny' } } },
    { wait: { kind: 'turn.completed', data: { status: 'done' } } },
    { wait: { t: 'state', busy: false } },
    { send: { t: 'stop' } }, { wait: { t: 'stopped' } },
  ]);
  assert.equal(result.code, 0, result.stderr);
  assert.equal(result.lines[0].t, 'hello');
  assert.equal(result.lines.at(-1).t, 'stopped');
  assert.ok(result.lines.some(l => l.event?.data?.decision === 'deny'));
});
test('an error line fails the script unless its code is listed in allow_error_codes', async () => {
  const steps = [{ send: { t: 'start' } }, { wait: { t: 'error', code: 'agent_unavailable' } }];
  const refused = await trial(steps, { START_ERROR: 'agent_unavailable' });
  assert.equal(refused.code, 1);
  assert.match(refused.stderr, /driver error: agent_unavailable/);
  const allowed = await trial(steps, { START_ERROR: 'agent_unavailable' }, { allow_error_codes: ['agent_unavailable'] });
  assert.equal(allowed.code, 0, allowed.stderr);
  assert.equal(allowed.lines.filter(l => l.t === 'error').length, 1);
  const other = await trial(steps, { START_ERROR: 'driver_error' }, { allow_error_codes: ['agent_unavailable'] });
  assert.equal(other.code, 1);
});

test('wrong hello nonce is refused with evidence', async () => {
  const result = await trial([], { WRONG_NONCE: 'wrong' });
  assert.notEqual(result.code, 0);
  assert.match(result.stderr, /nonce/);
  assert.equal(result.lines[0].nonce, 'wrong');
});
test('timeout names the missing event and prints the received lines', async () => {
  const result = await trial([{ send: { t: 'send' } }, { wait: { kind: 'turn.completed' }, timeout_ms: 100 }], { QUIET: '1' });
  assert.notEqual(result.code, 0);
  assert.match(result.stderr, /timed out.*turn.completed/);
  assert.equal(result.lines[0].t, 'hello');
});

test('wait_request ignores stale records and waits for the matching in-flight request', async () => {
  let polls = 0;
  const server = createServer((req, res) => {
    res.setHeader('content-type', 'application/x-ndjson');
    res.end(JSON.stringify({scenario: ++polls > 1 ? 'interrupt' : 'old'})+'\n');
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    const result = await trial([
      {wait_request:{url:`http://127.0.0.1:${server.address().port}/_requests`,match:{scenario:'interrupt'}}},
      {send:{t:'stop'}}, {wait:{t:'stopped'}},
    ]);
    assert.equal(result.code, 0, result.stderr);
    assert.ok(polls >= 2);
  } finally { await new Promise(resolve => server.close(resolve)); }
});

test('separate forwarder survives driver exit, rotates between two turns, and serves a console/restart phase', async () => {
  const dir = await mkdtemp('/tmp/hxf-standin-');
  const records = [];
  const upstream = createServer(async (req, res) => {
    if (req.url === '/_requests') { res.end(records.map(JSON.stringify).join('\n')); return; }
    let body = '';
    for await (const chunk of req) body += chunk;
    records.push({ authorization: req.headers.authorization, body });
    res.end('fictional-result');
  });
  await new Promise(resolve => upstream.listen(0, '127.0.0.1', resolve));
  const base = `http://127.0.0.1:${upstream.address().port}`;
  const daemon = spawn(process.execPath, [standin, '--forwarder', `${dir}/control.sock`], {
    env: { PATH: process.env.PATH, WRAPT_TEST_MCP_PORT: '0', WRAPT_TOKEN: 'fictional-a', WRAPT_MCP_URL: `${base}/mcp` },
    stdio: ['ignore', 'ignore', 'pipe'],
  });
  let stderr = '';
  daemon.stderr.on('data', chunk => { stderr += chunk; });
  const exited = new Promise((resolve, reject) => { daemon.on('error', reject); daemon.on('close', resolve); });
  try {
    const deadline = Date.now() + 5000;
    while (!/listening at (http:\/\/127\.0\.0\.1:\d+\/mcp)/.test(stderr)) {
      assert.equal(daemon.exitCode, null, stderr);
      assert.ok(Date.now() < deadline, stderr);
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    const url = /listening at (http:\/\/127\.0\.0\.1:\d+\/mcp)/.exec(stderr)[1];
    const turn = [{ send: { t: 'send' } }, { wait: { kind: 'turn.completed', data: { status: 'done' } } }, { wait: { t: 'state', busy: false } }];
    const stop = [{ send: { t: 'stop' } }, { wait: { t: 'stopped' } }];
    const env = { MCP_LOOPBACK_URL: url, WRAPT_TEST_MCP_CONTROL: `${dir}/control.sock`,
      WRAPT_TOKEN: 'fictional-must-not-reach-driver' };
    const first = await trial([
      { send: { t: 'start' } }, ...turn,
      { rotate_token: 'fictional-b', records_url: `${base}/_requests` },
      ...turn, ...stop,
    ], env, { assert_no_wrapt_bearer: true });
    assert.equal(first.code, 0, first.stderr);
    assert.equal(first.lines.filter(l => l.t === 'hello').length, 1, 'one driver process');
    assert.equal(first.lines.filter(l => l.t === 'test.driver_started').length, 1, 'PID marker for independent root audit');
    assert.equal(first.lines.filter(l => l.event?.kind === 'turn.completed').length, 2);
    assert.deepEqual(first.lines.filter(l => l.t === 'test.token_rotated'), [{ t: 'test.token_rotated', requests: 1 }]);
    assert.deepEqual(records.map(r => r.authorization), ['Bearer fictional-a', 'Bearer fictional-b']);
    assert.ok(records.every(r => r.body === 'fictional-mcp-body'));
    assert.ok(!first.stderr.includes('fictional-b'), 'rotation diagnostics redact the token');
    // Stand in for a console turn after the first driver stopped, then another driver run.
    assert.equal((await fetch(url)).status, 200);
    const resumed = await trial([...turn, ...stop], env);
    assert.equal(resumed.code, 0, resumed.stderr);
    assert.equal(daemon.exitCode, null, stderr);
    assert.deepEqual(records.map(r => r.authorization), [
      'Bearer fictional-a', 'Bearer fictional-b', 'Bearer fictional-b', 'Bearer fictional-b',
    ]);
  } finally {
    daemon.kill('SIGTERM');
    await exited;
    await new Promise(resolve => { upstream.closeAllConnections(); upstream.close(resolve); });
    await rm(dir, { recursive: true, force: true });
  }
});

for (const agent of ['claude', 'codex']) {
  test(`root audit follows the actual driver/${agent} tree, including grandchildren`, async () => {
    let alive = true;
    const command = agent === 'claude' ? 'node\0/opt/node_modules/@anthropic-ai/claude-agent-sdk/cli.js\0'
      : '/opt/node_modules/@openai/codex/vendor/aarch64/codex/codex\0exec\0';
    const files = new Map([
      ['/proc/100/environ', 'HOME=/data/home\0'], ['/proc/100/cmdline', 'node\0/opt/agent-driver/src/main.ts\0'],
      ['/proc/100/task/100/children', '101'], ['/proc/101/environ', 'HOME=/data/home\0'],
      ['/proc/101/cmdline', 'intermediate-helper\0'], ['/proc/101/task/101/children', '102'],
      ['/proc/102/environ', 'HOME=/data/home\0'], ['/proc/102/cmdline', command], ['/proc/102/task/102/children', ''],
    ]);
    const report = await auditAgentEnvironment({ pid: 100, agent, pause: async () => { alive = false; },
      read: async path => {
        if (alive && files.has(path)) return files.get(path);
        throw Object.assign(new Error('process exited'), { code: 'ENOENT' });
      } });
    assert.equal(report.ok, true);
    assert.equal(report.processes, 3);
    assert.equal(report.sdk_processes, 1);
    assert.equal(report.wrapt_bearer_present, false);
  });
}

test('audit EACCES and bearer leaks are failed evidence without printing any environment values', async () => {
  for (const denied of [false, true]) {
    let alive = true;
    const report = await auditAgentEnvironment({ pid: 100, agent: 'codex', pause: async () => { alive = false; },
      read: async path => {
        if (!alive) throw Object.assign(new Error('exited'), { code: 'ENOENT' });
        if (path === '/proc/100/task/100/children') return '101';
        if (path.endsWith('/children')) return '';
        if (path === '/proc/101/environ' && denied) throw Object.assign(new Error('private value must not be printed'), { code: 'EACCES' });
        if (path.endsWith('/environ')) return 'WRAPT_TOKEN=fictional-private-bearer\0';
        return path.includes('/101/') ? '/usr/bin/codex\0' : 'node\0main.ts\0';
      } });
    assert.equal(report.ok, false);
    assert.equal(report.wrapt_bearer_present, true);
    assert.equal(report.errors.some(error => error.code === 'EACCES'), denied);
    assert.doesNotMatch(JSON.stringify(report), /fictional-private-bearer|private value/);
  }
});
