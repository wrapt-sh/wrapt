#!/usr/bin/env node
// A small stand-in for `opencode serve --stdio` 2.4.6 (OS5c-2): the routes the console uses, with the same shapes
// and the same habits (a list that survives the process, a cursor, the inbox, undo, the configured shell).
// `acp` is the chat's side of the same store, as far as the driver's adapter needs it.
// Prompts: `hang` never ends, `slow N` ends after N ms, `ask` asks for a permission, `die` ends the process.
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { appendFileSync, existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const store = join(process.env.HOME, 'fake-opencode.json');
const db = existsSync(store) ? JSON.parse(readFileSync(store, 'utf8')) : { sessions: {}, next: 1 };
const save = () => writeFileSync(store, JSON.stringify(db));
const config = JSON.parse(process.env.OPENCODE_CONFIG_CONTENT);
const local = config.enabled_providers[0] === 'ollama';
const off = config.providers?.ollama?.models ?? {};
const ids = local ? ['stub:latest', 'other:latest', 'big:cloud'].filter(id => !off[id]?.disabled) : ['claude-opus-5-5', 'claude-haiku-5-5'];
const provider = config.enabled_providers[0];
const models = ids.map(id => ({ id, providerID: provider, name: id, variants: [], limit: { context: 1000, output: 100 } }));
appendFileSync(join(process.env.HOME, 'fake-starts.jsonl'), JSON.stringify({ argv: process.argv.slice(2), env: process.env, pid: process.pid }) + '\n');

const streams = new Set();
const active = new Map();
const shells = new Map();
const id = prefix => `${prefix}_${String(db.next++).padStart(6, '0')}`;
const event = (type, data) => { for (const s of streams) s.write(`data: ${JSON.stringify({ type, data })}\n\n`); };
const push = (session, message) => { session.messages.push({ id: id('msg'), time: { created: Date.now() }, ...message }); save(); event('session.changed', { sessionID: session.id }); return session.messages.at(-1); };
const tokens = { input: 10, output: 2, reasoning: 0, cache: { read: 0, write: 0 } };

function finish(session, message, text, more = {}) {
  Object.assign(message, { content: [{ type: 'text', text }], finish: 'stop', tokens, ...more });
  Object.assign(message.time, { streamed: Date.now(), completed: Date.now() });
}
function end(session, outcome) { push(session, { type: 'idle', outcome }); active.delete(session.id); event('session.execution.succeeded', { sessionID: session.id }); next(session); }
function next(session) {
  if (active.has(session.id)) return;
  const item = session.inbox.shift();
  if (item) run(session, item);
}
function run(session, item) {
  const { text } = item.payload;
  if (session.revert) { session.messages.splice(session.messages.findIndex(m => m.id === session.revert)); delete session.revert; }
  push(session, { id: item.id, type: 'user', text });
  const message = push(session, { type: 'assistant', agent: session.agent, model: session.model, content: [{ type: 'text', text: '' }] });
  const reply = () => { finish(session, message, `Reply to: ${text}`); end(session, 'succeeded'); };
  const slow = /^slow (\d+)/.exec(text);
  active.set(session.id, { message, timer: slow ? setTimeout(reply, Number(slow[1])) : undefined, reply });
  if (text === 'die') process.exit(1);
  if (text === 'ask') return event('permission.asked', { id: 'per_1', sessionID: session.id, action: 'shell' });
  if (!slow && text !== 'hang') setTimeout(reply, 5);
}

const routes = [
  ['GET', /^\/api\/model$/, () => ({ data: models })],
  ['GET', /^\/api\/provider$/, () => ({ data: [{ id: provider }, { id: 'other' }] })],
  ['GET', /^\/api\/session$/, () => ({ data: Object.values(db.sessions).map(({ messages: _m, inbox: _i, ...rest }) => rest) })],
  ['POST', /^\/api\/session$/, (_m, body) => {
    const session = { id: id('ses'), location: body.location, parentID: body.parentID, messages: [], inbox: [] };
    db.sessions[session.id] = session; save();
    return { data: session };
  }],
  ['GET', /^\/api\/session\/active$/, () => ({ data: Object.fromEntries([...active.keys()].map(key => [key, { type: 'running' }])) })],
  ['GET', /^\/api\/session\/([^/]+)$/, session => ({ data: { ...session, messages: undefined, inbox: undefined } })],
  ['GET', /^\/api\/session\/([^/]+)\/message$/, (session, _b, query) => {
    const limit = Number(query.get('limit') ?? 50);
    const cursor = query.get('cursor');
    const index = cursor ? session.messages.findIndex(m => m.id === cursor) : session.messages.length;
    const data = index < 0 ? [] : session.messages.slice(Math.max(0, index - limit), index).reverse();
    return { data, cursor: { next: data.at(-1)?.id ?? null } };
  }],
  ['POST', /^\/api\/session\/([^/]+)\/prompt$/, (session, body) => {
    const item = { id: body.id ?? id('msg'), sessionID: session.id, type: 'user', time: { created: Date.now() }, payload: { text: body.text } };
    session.inbox.push(item); save(); next(session);
    return { data: item };
  }],
  ['GET', /^\/api\/session\/([^/]+)\/inbox$/, session => ({ data: session.inbox })],
  ['DELETE', /^\/api\/session\/([^/]+)\/inbox\/([^/]+)$/, (session, _b, _q, m) => { session.inbox = session.inbox.filter(i => i.id !== m[2]); save(); }],
  ['POST', /^\/api\/session\/([^/]+)\/(model|agent)$/, (session, body, _q, m) => {
    Object.assign(session, body); save();
    push(session, m[2] === 'model' ? { type: 'model-switched', model: body.model } : { type: 'agent-switched', agent: body.agent });
  }],
  ['POST', /^\/api\/session\/([^/]+)\/interrupt$/, session => {
    const turn = active.get(session.id);
    if (!turn) return { interrupted: false };
    clearTimeout(turn.timer);
    finish(session, turn.message, 'cut', { finish: 'error', error: { type: 'aborted', message: 'Step interrupted' }, tokens: undefined });
    // As OpenCode: what waits in the inbox stays there.
    push(session, { type: 'idle', outcome: 'interrupted' }); active.delete(session.id);
    return { interrupted: true };
  }],
  ['POST', /^\/api\/session\/([^/]+)\/permission\/([^/]+)\/reply$/, (session, body) => {
    appendFileSync(join(process.env.HOME, 'fake-replies.jsonl'), JSON.stringify(body) + '\n');
    active.get(session.id)?.reply();
  }],
  ['POST', /^\/api\/session\/([^/]+)\/shell$/, (session, body) => {
    const shellID = id('sh');
    const message = push(session, { type: 'shell', shellID, command: body.command, status: 'running' });
    const child = spawn(config.shell, ['-c', body.command], { stdio: ['ignore', 'pipe', 'ignore'] });
    shells.set(shellID, child);
    let output = '';
    child.stdout.on('data', chunk => { output += chunk; });
    child.on('close', exit => {
      shells.delete(shellID);
      Object.assign(message, { status: 'exited', exit: exit ?? 1, output: { output } });
      message.time.completed = Date.now(); save(); event('session.shell.ended', { sessionID: session.id });
    });
  }],
  ['DELETE', /^\/api\/shell\/([^/]+)$/, (_s, _b, _q, m) => { shells.get(m[1])?.kill(); }],
  ['POST', /^\/api\/session\/([^/]+)\/revert\/stage$/, (session, body) => { session.revert = body.messageID; save(); return { data: body }; }],
];

function acp() {
  const write = message => console.log(JSON.stringify({ jsonrpc: '2.0', ...message }));
  createInterface({ input: process.stdin }).on('line', line => {
    const { id: request, method, params } = JSON.parse(line);
    if (request === undefined) return;
    const session = db.sessions[params.sessionId];
    if (method === 'session/load' && !session) return write({ id: request, error: { code: -32602, message: 'Session not found' } });
    if (method !== 'session/prompt') return write({ id: request, result: {} });
    const { text } = params.prompt[0];
    push(session, { type: 'user', text });
    finish(session, push(session, { type: 'assistant', agent: session.agent, model: session.model, content: [] }), `Chat reply to: ${text}`);
    push(session, { type: 'idle', outcome: 'succeeded' });
    write({ method: 'session/update', params: { sessionId: session.id, update: { sessionUpdate: 'agent_message_chunk', messageId: id('msg'), content: { type: 'text', text: `Chat reply to: ${text}` } } } });
    write({ id: request, result: { stopReason: 'end_turn' } });
  });
}

const server = createServer((request, response) => {
  let text = '';
  request.on('data', chunk => { text += chunk; });
  request.on('end', () => {
    const answer = (status, body) => { response.writeHead(status, { 'content-type': 'application/json' }); response.end(body === undefined ? '' : JSON.stringify(body)); };
    if (request.headers.authorization !== `Basic ${Buffer.from(`opencode:${process.env.OPENCODE_SERVER_PASSWORD}`).toString('base64')}`) return answer(401, {});
    const url = new URL(request.url, 'http://fake');
    appendFileSync(join(process.env.HOME, 'fake-calls.txt'), `${request.method} ${url.pathname}${url.searchParams.has('location[directory]') ? ` in ${url.searchParams.get('location[directory]')}` : ''}\n`);
    if (url.pathname === '/api/event') {
      response.writeHead(200, { 'content-type': 'text/event-stream' });
      streams.add(response);
      response.on('close', () => streams.delete(response));
      response.write('data: {"type":"server.connected","data":{}}\n\n');
      return;
    }
    for (const [method, path, handle] of routes) {
      const match = path.exec(url.pathname);
      if (method !== request.method || !match) continue;
      const session = url.pathname.startsWith('/api/session/') && match[1] ? db.sessions[match[1]] : undefined;
      if (match[1]?.startsWith('ses_') && !session) return answer(404, { _tag: 'SessionNotFoundError', message: 'Session not found' });
      const value = handle(session, text ? JSON.parse(text) : {}, url.searchParams, match);
      return answer(value === undefined ? 204 : 200, value);
    }
    answer(404, { message: `No route ${request.method} ${url.pathname}` });
  });
});
if (process.argv[2] === 'acp') acp(); else server.listen(0, '127.0.0.1', () => console.log(JSON.stringify({ url: `http://127.0.0.1:${server.address().port}`, version: '2.4.6' })));
process.stdin.resume();
process.stdin.on('end', () => process.exit(0));
