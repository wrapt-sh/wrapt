import assert from 'node:assert/strict';
import { createServer, request } from 'node:http';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { test } from 'node:test';

async function fixture(t, handler, options = {}) {
  const upstream = createServer(handler);
  await new Promise(resolve => upstream.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => { upstream.closeAllConnections(); upstream.close(resolve); }));
  const { startForwarder } = await import('./mcp-forwarder.mjs');
  const url = `http://127.0.0.1:${upstream.address().port}/mcp`;
  const forwarder = await startForwarder({ port: 0, envFile: null, token: 'fictional-a', upstream: url, ...options });
  t.after(() => forwarder.close());
  return { ...forwarder, upstream: url };
}

test('forwarder preserves method, /mcp query, body and allow-listed headers, replacing incoming auth', async t => {
  let received;
  const forwarder = await fixture(t, async (req, res) => {
    let body = '';
    for await (const chunk of req) body += chunk;
    received = { method: req.method, url: req.url, headers: req.headers, body };
    res.writeHead(202, { 'content-type': 'application/json', 'mcp-session-id': 'fictional-session',
      'mcp-protocol-version': '2026-07-28', 'mcp-future-extension': 'fictional-response',
      'cache-control': 'no-cache', 'set-cookie': 'must-not-leak', 'x-private': 'must-not-leak',
      'www-authenticate': 'must-not-discover' });
    res.end('{"ok":true}');
  });
  const allowed = { 'content-type': 'application/json', accept: 'application/json, text/event-stream',
    'mcp-session-id': 'fictional-session', 'mcp-protocol-version': '2026-07-28',
    'mcp-method': 'tools/call', 'mcp-name': 'wrapt_whoami', 'mcp-future-extension': 'fictional-request',
    traceparent: '00-11111111111111111111111111111111-2222222222222222-01', tracestate: 'fictional=value',
    'last-event-id': 'fictional-event', 'user-agent': 'fictional-agent' };
  const { 'mcp-method': method, 'mcp-name': name, ...outgoing } = allowed;
  const response = await fetch(`${forwarder.url}?cursor=fictional%2Fa&n=2`, {
    method: 'POST', headers: { ...outgoing, authorization: 'Bearer incoming-must-be-dropped',
      cookie: 'must-not-forward', 'x-private': 'must-not-forward', 'x-forwarded-for': '192.0.2.1',
      // Node normalizes header names before applying the forwarder's prefix rule.
      'Mcp-Method': method, 'Mcp-Name': name },
    body: '{"fictional":"body"}',
  });
  assert.equal(response.status, 202);
  assert.equal(await response.text(), '{"ok":true}');
  assert.deepEqual({ method: received.method, url: received.url, body: received.body },
    { method: 'POST', url: '/mcp?cursor=fictional%2Fa&n=2', body: '{"fictional":"body"}' });
  for (const [key, value] of Object.entries(allowed)) assert.equal(received.headers[key], value, key);
  assert.equal(received.headers.authorization, 'Bearer fictional-a');
  for (const key of ['cookie', 'origin', 'x-private', 'x-forwarded-for']) assert.equal(received.headers[key], undefined, key);
  for (const [key, value] of Object.entries({ 'content-type': 'application/json', 'mcp-session-id': 'fictional-session',
    'mcp-protocol-version': '2026-07-28', 'mcp-future-extension': 'fictional-response', 'cache-control': 'no-cache' })) {
    assert.equal(response.headers.get(key), value);
  }
  for (const key of ['set-cookie', 'x-private', 'www-authenticate']) assert.equal(response.headers.get(key), null);
  const get = await fetch(forwarder.url);
  await get.text();
  assert.equal(received.method, 'GET');
  const deleted = await fetch(forwarder.url, { method: 'DELETE' });
  await deleted.text();
  assert.equal(received.method, 'DELETE');
});

// Use node:http so Host is tested even on Node versions whose fetch restricts that header.
async function raw(url, headers) {
  return new Promise((resolve, reject) => {
    const req = request(url, { headers }, res => {
      res.resume(); res.on('end', () => resolve(res.statusCode));
    });
    req.on('error', reject); req.end();
  });
}
test('Origin and non-loopback Host are refused before contacting upstream', async t => {
  let calls = 0;
  const f = await fixture(t, (_req, res) => { calls++; res.end('ok'); });
  for (const headers of [
    { origin: 'https://attacker.example' }, { origin: '' }, { host: 'attacker.example' },
    { host: '127.0.0.1:1' }, { host: 'localhost' },
  ]) assert.equal(await raw(f.url, headers), 403, JSON.stringify(headers));
  assert.equal(calls, 0);
  assert.equal(await raw(f.url, { host: `localhost:${new URL(f.url).port}` }), 200);
  assert.equal(calls, 1);
  assert.equal((await fetch(f.url.replace('/mcp', '/other'))).status, 404);
});
test('no token or upstream answers 503, and an upstream 401 never reaches the agent as 401', async t => {
  for (const options of [{ token: '' }, { upstream: '' }, {}]) {
    const f = await fixture(t, (_req, res) => {
      res.writeHead(401, { 'www-authenticate': 'Bearer fictional' }); res.end('private auth failure');
    }, options);
    const response = await fetch(f.url);
    assert.equal(response.status, 503);
    assert.equal(response.headers.get('www-authenticate'), null);
    assert.ok(!(await response.text()).includes('private auth failure'));
  }
});
test('SSE is delivered before upstream finishes, without buffering', async t => {
  let finish;
  const gate = new Promise(resolve => { finish = resolve; });
  t.after(() => finish());
  const f = await fixture(t, async (_req, res) => {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
    res.write('event: first\ndata: fictional-first\n\n');
    await gate;
    res.end('event: second\ndata: fictional-second\n\n');
  });
  const response = await fetch(f.url, { signal: AbortSignal.timeout(5000) });
  assert.equal(response.headers.get('content-type'), 'text/event-stream');
  const reader = response.body.getReader();
  const first = await reader.read();
  assert.match(Buffer.from(first.value).toString(), /fictional-first/);
  assert.equal(first.done, false);
  finish();
  let rest = '';
  for (;;) { const { done, value } = await reader.read(); if (done) break; rest += Buffer.from(value); }
  assert.match(rest, /fictional-second/);
});
test('control-channel rotation changes the next bearer; scrub immediately returns 503', async t => {
  const dir = await mkdtemp('/tmp/hxf-test-');
  t.after(() => rm(dir, { recursive: true, force: true }));
  const seen = [];
  const f = await fixture(t, (req, res) => { seen.push(req.headers.authorization); res.end('ok'); },
    { controlPath: `${dir}/control.sock` });
  const { controlForwarder } = await import('./mcp-forwarder.mjs');
  await (await fetch(f.url)).text();
  assert.deepEqual(await controlForwarder(`${dir}/control.sock`, { t: 'rotate_token', token: 'fictional-b' }), { ok: true });
  await (await fetch(f.url)).text();
  assert.deepEqual(seen, ['Bearer fictional-a', 'Bearer fictional-b']);
  await controlForwarder(`${dir}/control.sock`, { t: 'rotate_token', token: '' });
  assert.equal((await fetch(f.url)).status, 503);
  assert.equal(seen.length, 2);
});
test('upstream is read from agent.env at request time', async t => {
  const dir = await mkdtemp('/tmp/hxf-env-');
  t.after(() => rm(dir, { recursive: true, force: true }));
  const envFile = `${dir}/agent.env`;
  const seen = [];
  const f = await fixture(t, (req, res) => { seen.push(req.url); res.end('ok'); }, { envFile });
  await writeFile(envFile, `WRAPT_MCP_URL=${f.upstream}\n`);
  assert.equal((await fetch(f.url)).status, 200);
  await writeFile(envFile, `WRAPT_MCP_URL=${f.upstream}?file=updated\n`);
  assert.equal((await fetch(f.url)).status, 200);
  await writeFile(envFile, `WRAPT_MCP_URL=${f.upstream}\nWRAPT_MCP_URL=\n`);
  assert.equal((await fetch(f.url)).status, 503);
  await rm(envFile);
  assert.equal((await fetch(f.url)).status, 200);
  assert.deepEqual(seen, ['/mcp', '/mcp?file=updated', '/mcp']);
});

test('an upstream 401 refreshes once and retries the same request with the new bearer', async t => {
  let refreshes = 0;
  const seen = [];
  const f = await fixture(t, async (req, res) => {
    let body = '';
    for await (const chunk of req) body += chunk;
    seen.push({ authorization: req.headers.authorization, method: req.method, url: req.url, body });
    res.writeHead(req.headers.authorization === 'Bearer fictional-b' ? 200 : 401);
    res.end('fictional-result');
  }, { refreshToken: async () => { refreshes++; return 'fictional-b'; } });
  const response = await fetch(`${f.url}?retry=1`, { method: 'POST', body: 'fictional-request' });
  assert.equal(response.status, 200);
  assert.equal(await response.text(), 'fictional-result');
  assert.equal(refreshes, 1);
  assert.deepEqual(seen, ['fictional-a', 'fictional-b'].map(token => ({
    authorization: `Bearer ${token}`, method: 'POST', url: '/mcp?retry=1', body: 'fictional-request',
  })));
});
test('a repeated upstream 401 stops after one refresh and one retry', async t => {
  let requests = 0, refreshes = 0;
  const f = await fixture(t, (_req, res) => { requests++; res.writeHead(401); res.end(); },
    { refreshToken: async () => { refreshes++; return 'fictional-b'; } });
  assert.equal((await fetch(f.url)).status, 503);
  assert.equal(requests, 2);
  assert.equal(refreshes, 1);
});
