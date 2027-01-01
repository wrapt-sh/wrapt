#!/usr/bin/env node
// Mock server of the wrapt-thread contract tests (AG1 plan D12). Dependency-free (node:http).
//
//   node server.mjs --port 8080 --record requests.jsonl [--scenario file.json] [--scenarios dir]
//
// Control endpoint: GET /_requests returns every recorded request, one JSON object per line.
// Every other request is recorded: ts, method, path, header_names (names only, never values),
// authorization_present, body, route, flow, rejected, reason.
//
// Routes are a table (ROUTES), so the LLM endpoints that G4 adds (Anthropic Messages, OpenAI
// Responses) are one more entry each. This file serves /mcp, a copy of the wire contract of the KR9
// gateway (crates/services/mcp/impl: router.rs, guard.rs, tests/spike.rs, tests/call.rs):
//   - 2026-07-28 stateless envelope: headers MCP-Protocol-Version, Mcp-Method, Mcp-Name (tools/call)
//     and params._meta with the protocol version; methods server/discover, tools/list, tools/call.
//   - 2025-11-25 stateless flow: initialize, notifications/initialized, tools/list, tools/call, ping;
//     no session header is issued and none is accepted here.
//   - one tool, wrapt_whoami (doc form wrapt.whoami), answering a fictional actor.
// Anything else gets the gateway's error answer and is recorded with rejected=true.
// Agents call endpoints directly with runtime credentials. Tests send fictional bearer values;
// authorization_test_token records only a Bearer fictional-... value. All other authorization
// values are omitted. No Authorization is required, so at-rest CLI requests are testable too.
import http from 'node:http';
import fs from 'node:fs';
import { parseArgs } from 'node:util';

const { values: opts } = parseArgs({
  options: {
    port: { type: 'string', default: '8080' },
    record: { type: 'string', default: '' },
    scenario: { type: 'string', default: '' },
    scenarios: { type: 'string', default: '' },
    'proxy-port': { type: 'string', default: '' },
  },
});

export const V2026 = '2026-07-28';
export const V2025 = '2025-11-25';
const LEGACY_VERSIONS = [V2025, '2025-06-18', '2025-03-26', '2024-11-05'];
const META_KEY = 'io.modelcontextprotocol/protocolVersion';
const INSTRUCTIONS = 'Fictional Wrapt gateway for contract tests. Call wrapt_whoami.';

// Scenarios (G4): one JSON file each, {name, marker, steps}. A model request belongs to a scenario when
// its conversation contains the marker; the step is the number of tool results already in it.
const scenarios = [];
if (opts.scenario) scenarios.push(JSON.parse(fs.readFileSync(opts.scenario, 'utf8')));
if (opts.scenarios) {
  for (const f of fs.readdirSync(opts.scenarios).filter((n) => n.endsWith('.json')).sort()) {
    scenarios.push(JSON.parse(fs.readFileSync(`${opts.scenarios}/${f}`, 'utf8')));
  }
}
const state = { scenarios, records: [] };

// ---- JSON-RPC and problem answers ---------------------------------------------------------------
const rpcResult = (id, result) => ({ status: 200, json: { jsonrpc: '2.0', id, result } });
const rpcError = (id, code, message, status = 200) => ({
  status,
  rejected: message,
  json: { jsonrpc: '2.0', id: id ?? null, error: { code, message } },
});
const problem = (status, code, detail) => ({
  status,
  rejected: detail,
  type: 'application/problem+json',
  json: { type: 'about:blank', title: code, status, code, detail },
});

// ---- the one tool -------------------------------------------------------------------------------
const WHOAMI = {
  name: 'wrapt_whoami',
  title: 'Who am I',
  description: 'whoami, identity, permissions, scopes, toolsets. Returns the fictional user you act for.',
  inputSchema: { type: 'object', properties: {}, additionalProperties: false },
  outputSchema: { type: 'object', properties: { user: { type: 'object' }, kind: { type: 'string' } } },
  annotations: { readOnlyHint: true, destructiveHint: false, openWorldHint: false },
  _meta: {
    'harness/write': false,
    'harness/review_gated': false,
    'harness/data_class': [],
    'harness/returns_untrusted_text': false,
    'harness/external_channel': false,
    'anthropic/alwaysLoad': true,
  },
};
const ACTOR = {
  user: { id: '01920000-0000-7000-8000-000000000001', handle: '@maya', display_name: 'Maya Lindqvist', role: 'member' },
  kind: 'agent',
  scopes: ['links:read', 'search:read'],
  data_classes: [],
  toolsets: ['core'],
  agent: {
    on_behalf_of: '@maya',
    subject: { ref: 'TH-1', kind: 'thread' },
    grant_id: '01920000-0000-7000-8000-0000000000a1',
    write_policies: {},
    resource_limit: null,
    expires_at: '2030-01-01T00:00:00Z',
  },
  egress: null,
  budget: null,
};

// ---- /mcp ---------------------------------------------------------------------------------------
function toolsCall(id, params, result = rpcResult) {
  if (params?.name !== WHOAMI.name) return rpcError(id, -32602, 'unknown tool');
  const args = params.arguments ?? {};
  if (typeof args !== 'object' || Array.isArray(args) || Object.keys(args).length > 0) {
    const err = { code: 'validation_failed', message: 'the arguments do not match the input schema', retryable: false, hint: null };
    return result(id, { content: [{ type: 'text', text: JSON.stringify(err) }], structuredContent: err, isError: true });
  }
  return result(id, { content: [{ type: 'text', text: JSON.stringify(ACTOR) }], structuredContent: ACTOR, isError: false });
}

// 2026-07-28 results carry `resultType` (SEP-2322), as the gateway's rmcp adds it for those peers;
// strict clients (OpenCode 2.x) refuse a result without it. Earlier revisions keep the legacy shape.
const rpcResult2026 = (id, result) => rpcResult(id, { resultType: 'complete', ...result });

function handleMcp(ctx) {
  const { req, headers, body } = ctx;
  if (req.method !== 'POST') return problem(405, 'method_not_allowed', 'POST /mcp only');
  const accept = String(headers.accept ?? '').toLowerCase();
  const lists = (t) => accept.split(',').some((p) => p.split(';')[0].trim() === t);
  if (!lists('application/json') || !lists('text/event-stream')) {
    return problem(400, 'malformed_request', 'The Accept header must list both application/json and text/event-stream.');
  }
  if (body === undefined || typeof body !== 'object' || body === null || Array.isArray(body)) {
    return rpcError(null, -32700, 'parse error: the body must be one JSON-RPC object', 400);
  }
  const { id, method, params } = body;
  if (headers['mcp-session-id'] !== undefined) {
    ctx.note.session_header = true;
    return rpcError(id, -32600, 'the gateway is stateless: no Mcp-Session-Id is expected', 400);
  }
  if (typeof method !== 'string') return rpcError(id, -32600, 'invalid request: no method', 400);

  const version = headers['mcp-protocol-version'];
  const metaVersion = params?._meta?.[META_KEY];
  if (version === V2026 || metaVersion !== undefined) {
    ctx.note.flow = V2026;
    if (headers['mcp-method'] === undefined || headers['mcp-method'] !== method) {
      return rpcError(id, -32020, 'Mcp-Method header missing or different from the body', 400);
    }
    if (method === 'tools/call' && (headers['mcp-name'] === undefined || headers['mcp-name'] !== params?.name)) {
      return rpcError(id, -32020, 'Mcp-Name header missing or different from the body', 400);
    }
    if (version !== V2026 || (metaVersion !== undefined && metaVersion !== version)) {
      return rpcError(id, -32020, 'MCP-Protocol-Version header and _meta differ', 400);
    }
    if (metaVersion === undefined) {
      return rpcError(id, -32602, `params._meta.${META_KEY} is required`, 400);
    }
    if (id === undefined) return { status: 202 };
    if (method === 'server/discover') {
      return rpcResult2026(id, {
        supportedVersions: [V2026, V2025],
        capabilities: { tools: {} },
        serverInfo: { name: 'wrapt', version: '0.0.0-mock' },
        instructions: INSTRUCTIONS,
        ttlMs: 0,
        cacheScope: 'private',
      });
    }
    if (method === 'tools/list') return rpcResult2026(id, { tools: [WHOAMI], ttlMs: 30000, cacheScope: 'private' });
    if (method === 'tools/call') return toolsCall(id, params, rpcResult2026);
    if (method === 'ping') return rpcResult2026(id, {});
    return rpcError(id, -32601, `method not found: ${method}`);
  }

  if (version !== undefined && !LEGACY_VERSIONS.includes(version)) {
    return rpcError(id, -32600, `unsupported protocol version ${version}`, 400);
  }
  ctx.note.flow = V2025;
  if (id === undefined) {
    return method.startsWith('notifications/') ? { status: 202 } : rpcError(null, -32600, 'invalid request: no id', 400);
  }
  if (method === 'initialize') {
    const wanted = params?.protocolVersion;
    return rpcResult(id, {
      protocolVersion: LEGACY_VERSIONS.includes(wanted) ? wanted : V2025,
      capabilities: { tools: {} },
      serverInfo: { name: 'wrapt', version: '0.0.0-mock' },
      instructions: INSTRUCTIONS,
    });
  }
  if (method === 'tools/list') return rpcResult(id, { tools: [WHOAMI] });
  if (method === 'tools/call') return toolsCall(id, params);
  if (method === 'ping') return rpcResult(id, {});
  return rpcError(id, -32601, `method not found: ${method}`);
}


// ---- model endpoints (G4) -----------------------------------------------------------------------
// Permissive on purpose: any model name, any max_tokens, any header. A request that is not part of a
// scenario conversation (title generation, quota probes, compaction, ...) gets a short generic text
// answer and is recorded like any other. The record notes scenario, step and what was answered.
const GENERIC_TEXT = 'Mock answer for a request outside the scenario.';

// decide(): what the scripted model does next. blob = the conversation as text, tools = names offered,
// results = tool results already in the conversation.
function decide(blob, tools, results) {
  // A later turn may choose a different scenario (e.g. approvals, then interrupt). Prefer the latest
  // marker in conversation order, so a marker remembered from a previous turn cannot hijack it.
  const sc = state.scenarios.filter(s => blob.includes(s.marker))
    .sort((a, b) => blob.lastIndexOf(b.marker) - blob.lastIndexOf(a.marker))[0];
  if (!sc) return { kind: 'generic', scenario: null };
  let step = sc.steps[Math.min(results, sc.steps.length - 1)];
  // History-sensitive switch fixtures: the answer must be derived from this request, never server
  // state or a previous request. No-history requests therefore fail even on an already-used mock.
  while (step.if_history_contains !== undefined) {
    step = blob.includes(step.if_history_contains) ? step.then : step.else;
  }
  const note = { scenario: sc.name, step: results };
  if (step.tool) {
    // Preserve the old tool-scenario fallback for startup/title requests. Text/history steps need
    // no offered tools (the switch and delayed-interrupt fixtures deliberately exercise that).
    if (tools.length === 0) return { kind: 'generic', scenario: sc.name, why: 'no tools offered' };
    const re = new RegExp(step.tool.match);
    const name = tools.find((n) => re.test(n));
    if (name === undefined) {
      const error = `no tool matches ${step.tool.match} among ${tools.join(',')}`;
      return { kind: 'text', text: `scenario error: ${error}`, ...note, error };
    }
    const input = step.tool.input_by_name?.[name] ?? step.tool.input ?? {};
    return { kind: 'tool', name, input, text: step.text ?? null, delay_ms: step.delay_ms, ...note };
  }
  const word = /remember the code word ([A-Za-z0-9-]+)/i.exec(blob)?.[1];
  return { kind: 'text', text: (step.text ?? 'Done.').replaceAll('{{code_word}}', word ?? 'NO-HISTORY'), delay_ms: step.delay_ms, ...note };
}

let seq = 0;
const nextId = (p) => `${p}_mock${String(++seq).padStart(6, '0')}`;
const sse = (events) => ({
  status: 200,
  type: 'text/event-stream',
  headers: { 'cache-control': 'no-cache' },
  text: events.map(([event, data]) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`).join(''),
});

// ---- Anthropic Messages API ---------------------------------------------------------------------
function anthropicBlocks(d) {
  const blocks = [];
  if (d.kind === 'generic') blocks.push({ type: 'text', text: GENERIC_TEXT });
  else {
    if (d.text) blocks.push({ type: 'text', text: d.text });
    if (d.kind === 'tool') blocks.push({ type: 'tool_use', id: nextId('toolu'), name: d.name, input: d.input });
  }
  return blocks;
}

function handleMessages(ctx) {
  const b = ctx.body;
  if (!b || !Array.isArray(b.messages)) return problem(400, 'malformed_request', 'messages required');
  const tools = (b.tools ?? []).map((t) => t.name);
  let results = 0;
  for (const m of b.messages) {
    // New explicitly marked user turn resets the step count; tool-result user messages do not.
    if (m.role === 'user' && /\[\[scenario:[^\]]+\]\]/.test(JSON.stringify(m.content)) &&
        (!Array.isArray(m.content) || !m.content.some(c => c.type === 'tool_result'))) results = 0;
    if (Array.isArray(m.content)) results += m.content.filter((c) => c?.type === 'tool_result').length;
  }
  const d = decide(JSON.stringify(b.messages), tools, results);
  Object.assign(ctx.note, { scenario: d.scenario ?? null, step: d.step ?? null, answered: d.kind, scenario_error: d.error ?? null, model: b.model });
  const content = anthropicBlocks(d);
  const stop = d.kind === 'tool' ? 'tool_use' : 'end_turn';
  const id = nextId('msg');
  const usage = { input_tokens: 10, output_tokens: 5 };
  if (!b.stream) {
    return { status: 200, json: { id, type: 'message', role: 'assistant', model: b.model ?? 'mock', content, stop_reason: stop, stop_sequence: null, usage } };
  }
  const ev = [['message_start', { type: 'message_start', message: { id, type: 'message', role: 'assistant', model: b.model ?? 'mock', content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 10, output_tokens: 1 } } }]];
  content.forEach((c, index) => {
    if (c.type === 'text') {
      ev.push(['content_block_start', { type: 'content_block_start', index, content_block: { type: 'text', text: '' } }]);
      ev.push(['content_block_delta', { type: 'content_block_delta', index, delta: { type: 'text_delta', text: c.text } }]);
    } else {
      ev.push(['content_block_start', { type: 'content_block_start', index, content_block: { type: 'tool_use', id: c.id, name: c.name, input: {} } }]);
      ev.push(['content_block_delta', { type: 'content_block_delta', index, delta: { type: 'input_json_delta', partial_json: JSON.stringify(c.input) } }]);
    }
    ev.push(['content_block_stop', { type: 'content_block_stop', index }]);
  });
  ev.push(['message_delta', { type: 'message_delta', delta: { stop_reason: stop, stop_sequence: null }, usage: { output_tokens: 5 } }]);
  ev.push(['message_stop', { type: 'message_stop' }]);
  return { ...sse(ev), delay_ms: d.delay_ms };
}

function handleCountTokens(ctx) {
  Object.assign(ctx.note, { answered: 'count_tokens' });
  return { status: 200, json: { input_tokens: 42 } };
}

// ---- OpenAI Responses API -----------------------------------------------------------------------
function handleResponses(ctx) {
  const b = ctx.body;
  if (!b) return problem(400, 'malformed_request', 'JSON body required');
  const items = Array.isArray(b.input) ? b.input : [{ type: 'message', role: 'user', content: String(b.input ?? '') }];
  // Codex groups MCP tools in a namespace entry ({type: 'namespace', name: 'mcp__wrapt', tools: [...]});
  // a call of one of them is a function_call with that namespace. Its newer models get their tools as
  // an input item of the type additional_tools.
  const offered = [];
  const inItems = items.flatMap((i) => (i.type === 'additional_tools' ? (i.tools ?? []) : []));
  for (const t of [...(b.tools ?? []), ...inItems]) {
    if (t.type === 'namespace') for (const n of t.tools ?? []) offered.push({ name: n.name, namespace: t.name, type: n.type });
    else offered.push({ name: t.name ?? t.type, type: t.type });
  }
  const tools = offered.map((t) => t.name);
  let results = 0;
  for (const item of items) {
    if (item.role === 'user' && /\[\[scenario:[^\]]+\]\]/.test(JSON.stringify(item.content))) results = 0;
    if (/_output$/.test(item?.type ?? '')) results++;
  }
  const d = decide(JSON.stringify(items), tools, results);
  Object.assign(ctx.note, { scenario: d.scenario ?? null, step: d.step ?? null, answered: d.kind, scenario_error: d.error ?? null, model: b.model });
  const rid = nextId('resp');
  const out = [];
  const text = d.kind === 'generic' ? GENERIC_TEXT : d.text;
  if (text) out.push({ type: 'message', id: nextId('msg'), role: 'assistant', status: 'completed', content: [{ type: 'output_text', text, annotations: [] }] });
  if (d.kind === 'tool') {
    const offeredTool = offered.find((t) => t.name === d.name);
    const ns = offeredTool?.namespace;
    out.push({ type: offeredTool?.type === 'custom' ? 'custom_tool_call' : 'function_call',
      id: nextId('fc'), call_id: nextId('call'), ...(ns ? { namespace: ns } : {}), name: d.name,
      ...(offeredTool?.type === 'custom'
        ? { input: typeof d.input === 'string' ? d.input : d.input.input }
        : { arguments: JSON.stringify(typeof d.input === 'string' ? { input: d.input } : d.input) }), status: 'completed' });
  }
  const response = (status, output) => ({
    id: rid, object: 'response', created_at: 1, status, model: b.model ?? 'mock', output,
    usage: { input_tokens: 10, input_tokens_details: { cached_tokens: 0 }, output_tokens: 5, output_tokens_details: { reasoning_tokens: 0 }, total_tokens: 15 },
  });
  if (!b.stream) return { status: 200, json: response('completed', out) };
  const ev = [['response.created', { type: 'response.created', response: { ...response('in_progress', []), usage: null } }]];
  out.forEach((item, output_index) => {
    ev.push(['response.output_item.added', { type: 'response.output_item.added', output_index, item: item.type === 'message' ? { ...item, status: 'in_progress', content: [] } : { ...item, status: 'in_progress', ...(item.type === 'custom_tool_call' ? { input: '' } : { arguments: '' }) } }]);
    if (item.type === 'message') {
      ev.push(['response.output_text.delta', { type: 'response.output_text.delta', item_id: item.id, output_index, content_index: 0, delta: item.content[0].text }]);
    }
    ev.push(['response.output_item.done', { type: 'response.output_item.done', output_index, item }]);
  });
  ev.push(['response.completed', { type: 'response.completed', response: response('completed', out) }]);
  return { ...sse(ev), delay_ms: d.delay_ms };
}

// Routes are one table entry each (`'POST /v1/messages': handler`).
// A handler gets ctx = {req, path, headers, body (parsed JSON or undefined), raw, note, state} and
// returns {status, json | text | sse, type, headers, rejected?}; ctx.note is merged into the record.
export const ROUTES = {
  'POST /mcp': handleMcp,
  'GET /mcp': handleMcp,
  'DELETE /mcp': handleMcp,
  'POST /v1/messages': handleMessages,
  'POST /v1/messages/count_tokens': handleCountTokens,
  'POST /v1/responses': handleResponses,
};

// A stand-in for the API of a connected service (the invented Acme): any GET under /v1/ answers a fictional actor. Fictional runtime bearer values are recorded for assertions.
function handleAcme() {
  return { status: 200, json: { id: 'u-1', email: 'maya@acme.example', name: 'Maya', user: { handle: '@maya' } } };
}

// ---- server -------------------------------------------------------------------------------------
function send(res, out) {
  const headers = { ...(out.headers ?? {}) };
  let payload = '';
  if (out.json !== undefined) {
    headers['content-type'] = out.type ?? 'application/json';
    payload = JSON.stringify(out.json);
  } else if (out.text !== undefined) {
    headers['content-type'] = out.type ?? 'text/plain';
    payload = out.text;
  }
  res.writeHead(out.status, headers);
  res.end(payload);
}

function record(entry) {
  state.records.push(entry);
  if (opts.record) fs.appendFileSync(opts.record, `${JSON.stringify(entry)}\n`);
}

const server = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', () => {
    const path = new URL(req.url, 'http://mock.invalid').pathname;
    if (req.method === 'GET' && path === '/_requests') {
      return send(res, { status: 200, type: 'application/x-ndjson', text: state.records.map((r) => `${JSON.stringify(r)}\n`).join('') });
    }
    const raw = Buffer.concat(chunks).toString('utf8');
    let body;
    try { body = raw ? JSON.parse(raw) : undefined; } catch { body = undefined; }
    const handler = ROUTES[`${req.method} ${path}`] ?? (req.method === 'GET' && path.startsWith('/v1/') ? handleAcme : undefined)
      ?? (['GET', 'POST'].includes(req.method) ? () => ({ status: 200, json: {}, answered: 'startup-probe' }) : undefined);
    const note = {};
    const ctx = { req, path, headers: req.headers, body, raw, note, state };
    let out;
    try {
      out = handler ? handler(ctx) : { status: 404, json: { code: 'not_found', detail: 'no such route in the mock' }, rejected: 'no such route' };
    } catch (e) {
      out = { status: 500, json: { code: 'mock_error', detail: String(e) }, rejected: 'mock error' };
    }
    record({
      ts: new Date().toISOString(),
      method: req.method,
      path,
      header_names: Object.keys(req.headers).sort(),
      content_encoding: req.headers['content-encoding'] ?? null,
      authorization_present: req.headers.authorization !== undefined,
      // Only test-supplied fictional values are ever recorded, never arbitrary bearer credentials.
      authorization_test_token: /^Bearer fictional-[A-Za-z0-9._~+/=-]+$/.test(req.headers.authorization ?? '')
        ? req.headers.authorization.slice('Bearer '.length) : null,
      body: body !== undefined ? body : raw,
      route: handler ? `${req.method} ${path}` : null,
      flow: null,
      ...note,
      status: out.status,
      rejected: out.rejected !== undefined,
      reason: out.rejected ?? null,
    });
    // Delay the streamed answer until the test has seen this request and interrupted the driver.
    // Aborting a request clears its timer; no cancelled stream holds the mock alive.
    if (out.delay_ms) {
      const timer = setTimeout(() => { if (!res.destroyed) send(res, out); }, out.delay_ms);
      res.once('close', () => clearTimeout(timer));
    } else send(res, out);
  });
});

// A recording forward proxy (--proxy-port): every CONNECT and every absolute-URI request is recorded as
// {method, proxy: true, target} and refused, so a test can see where an agent tried to go.
if (opts['proxy-port']) {
  const refuse = (method, target) => record({ ts: new Date().toISOString(), method, path: target, target, proxy: true, rejected: true, reason: 'recording proxy', status: 403 });
  const proxy = http.createServer((req, res) => {
    refuse(req.method, req.url);
    res.writeHead(403, { 'content-type': 'text/plain' });
    res.end('recording proxy: refused\n');
  });
  proxy.on('connect', (req, socket) => {
    refuse('CONNECT', req.url);
    socket.end('HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n');
  });
  proxy.listen(Number(opts['proxy-port']), '0.0.0.0');
}

server.listen(Number(opts.port), '0.0.0.0', () => {
  process.stderr.write(`mock listening on ${server.address().port}\n`);
});
