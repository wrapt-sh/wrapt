import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { ConsoleHistory, readSince } from '../src/opencode-history.ts';
import type { Message } from '../src/opencode-history.ts';
import type { NewEvent } from '../src/events.ts';

// Messages of OpenCode 2.4.6, recorded from its API with a stub model (2026-12-20).
const recorded = JSON.parse(readFileSync(new URL('./fixtures/opencode-messages.json', import.meta.url), 'utf8')) as Message[];
const model = { id: 'stub:latest', providerID: 'ollama' };
const tokens = { input: 100, output: 7, reasoning: 0, cache: { read: 3, write: 2 } };
const history = () => new ConsoleHistory({ session: 'ses_1', cwd: '/w', window: () => 32768 });
const user = (n: number, text: string): Message => ({ id: `msg_${n}`, type: 'user', text, time: { created: n } });
const idle = (n: number, outcome = 'succeeded', error?: unknown): Message => ({ id: `msg_${n}`, type: 'idle', outcome, time: { created: n }, ...(error ? { error } : {}) }) as Message;
const reply = (n: number, content: unknown[], more: object = {}): Message =>
  ({ id: `msg_${n}`, type: 'assistant', agent: 'build', model, content, tokens, finish: 'stop', time: { created: n, streamed: n, completed: n }, ...more }) as Message;
const streaming = (n: number, content: unknown[]): Message => reply(n, content, { tokens: undefined, finish: undefined, time: { created: n } });
const said = (text: string) => ({ type: 'text', text });
const shell = (n: number, command: string, completed?: number): Message => ({ id: `msg_${n}`, type: 'shell', shellID: `sh_${n}`, command,
  status: completed ? 'exited' : 'running', time: { created: n, ...(completed ? { completed } : {}) }, ...(completed ? { exit: 0, output: { output: 'out\n' } } : {}) }) as Message;
const kinds = (events: NewEvent[]) => events.map(e => e.kind);
const of = <K extends NewEvent['kind']>(events: NewEvent[], kind: K) => events.filter((e): e is Extract<NewEvent, { kind: K }> => e.kind === kind);

test('a recorded conversation becomes the thread\'s events, all of the console', () => {
  const events = history().read(recorded.slice(1));
  assert.ok(events.every(e => e.origin === 'console'));
  assert.deepEqual(of(events, 'message.user').map(e => e.data.text.slice(0, 12)),
    ['TOOL:write {', 'TOOL:edit {"', 'TOOL:shell {', 'TOOL:read {"', '!echo from-p', 'SLOW please']);
  assert.deepEqual(of(events, 'turn.completed').map(e => e.data.status), ['done', 'done', 'done', 'done', 'done', 'interrupted']);
  assert.deepEqual(of(events, 'tool.completed').map(e => [e.data.name, e.data.family, e.data.status, e.data.exit_code]), [
    ['write', 'edit', 'ok', undefined], ['edit', 'edit', 'ok', undefined], ['shell', 'shell', 'error', 3],
    ['read', 'read', 'error', undefined], ['shell', 'shell', 'error', 2]]);
  assert.deepEqual(of(events, 'file.changed').map(e => [e.data.path, e.data.change, e.data.additions, e.data.deletions]),
    [['new.txt', 'created', undefined, undefined], ['new.txt', 'modified', 1, 1]]);
  assert.equal(of(events, 'message.agent').at(-1)!.data.text, 'slow start w0 w1 ');
  assert.deepEqual(of(events, 'usage')[0]!.data, { model: 'ollama/stub:latest', input: 200, cache_read: 0, cache_write: 0, output: 14 });
  assert.deepEqual(of(events, 'context.report')[0]!.data, { used: 107, window: 32768 });
  // The time is the message's, not the time of reading.
  assert.equal(events[0]!.at, new Date(recorded[1]!.time.created).toISOString());
});

test('one turn: the message, its start, the work, the usage, the end', () => {
  const tool = { type: 'tool', id: 'call_1', name: 'shell', time: { created: 2, ran: 2, completed: 3 },
    state: { status: 'completed', input: { command: 'ls' }, content: [said('a\n')], metadata: { exit: 0 } } };
  const events = history().read([user(1, 'List'), reply(2, [{ type: 'reasoning', text: 'Look.' }, said('I look.'), tool]), reply(4, [said('Done.')]), idle(5)]);
  assert.deepEqual(kinds(events), ['message.user', 'turn.started', 'reasoning', 'message.agent', 'tool.started', 'tool.completed',
    'message.agent', 'context.report', 'usage', 'turn.completed']);
  assert.equal(new Set(events.map(e => e.turn)).size, 1);
  assert.match(events[0]!.turn!, /^tu_[0-9a-f-]{36}$/);
  assert.deepEqual(of(events, 'usage')[0]!.data, { model: 'ollama/stub:latest', input: 200, cache_read: 6, cache_write: 4, output: 14 });
});

test('a second reading, also by another process, adds nothing and names every event the same', () => {
  const reader = history();
  const first = reader.read(recorded);
  assert.deepEqual(reader.read(recorded), []);
  const again = history().read(recorded);
  assert.deepEqual(again, first);
  assert.equal(new Set(first.map(e => e.event_id)).size, first.length);
  assert.match(first[0]!.event_id, /^[0-9a-f]{8}-[0-9a-f]{4}-5[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
});

test('what is read step by step is what is read at once', () => {
  const whole = history().read(recorded);
  const reader = history();
  const steps = recorded.flatMap((_, i) => reader.read(recorded.slice(0, i + 1)));
  const key = (e: NewEvent) => e.event_id;
  assert.deepEqual(steps.map(key).sort(), whole.map(key).sort());
});

test('text waits until OpenCode has finished it, and what follows waits for the text', () => {
  const reader = history();
  const running = { type: 'tool', id: 'c', name: 'shell', time: { created: 3 }, state: { status: 'running', input: { command: 'x' }, metadata: {} } };
  assert.deepEqual(kinds(reader.read([user(1, 'Go'), streaming(2, [said('Hal')])])), ['message.user', 'turn.started']);
  assert.deepEqual(kinds(reader.read([user(1, 'Go'), streaming(2, [said('Half'), running])])), []);
  const streamed = reply(2, [said('Half a reply'), running], { time: { created: 2, streamed: 4 } });
  assert.deepEqual(kinds(reader.read([user(1, 'Go'), streamed])), ['message.agent', 'tool.started']);
  assert.equal(reader.busy, true);
});

test('a message sent into a running turn stays in that turn', () => {
  const events = history().read([user(1, 'One'), reply(2, [said('a')]), user(3, 'Two'), reply(4, [said('b')]), idle(5)]);
  assert.equal(of(events, 'turn.started').length, 1);
  assert.deepEqual(of(events, 'message.user').map(e => e.data.text), ['One', 'Two']);
  assert.equal(new Set(events.map(e => e.turn)).size, 1);
});

test('a background result that wakes the agent opens a turn without a message', () => {
  const synthetic = { id: 'msg_4', type: 'synthetic', text: 'A subagent finished', time: { created: 4 } } as Message;
  const events = history().read([user(1, 'Go'), reply(2, [said('a')]), idle(3), synthetic, reply(5, [said('b')]), idle(6)]);
  assert.equal(of(events, 'message.user').length, 1);
  assert.equal(of(events, 'turn.started').length, 2);
  assert.equal(of(events, 'turn.completed').length, 2);
});

test('a command typed with ! is a short turn, or part of the turn it overlaps', () => {
  const alone = history().read([shell(1, 'ls', 2)]);
  assert.deepEqual(kinds(alone), ['message.user', 'turn.started', 'tool.started', 'tool.completed', 'turn.completed']);
  assert.equal(of(alone, 'message.user')[0]!.data.text, '!ls');
  assert.deepEqual(of(alone, 'tool.completed')[0]!.data, { call_id: 'sh_1', status: 'ok', family: 'shell', name: 'shell', output: 'out\n', exit_code: 0 });
  // Still running when the next message comes: one turn, closed when both have ended.
  const reader = history();
  const first = reader.read([shell(1, 'sleep 9'), user(3, 'Go'), reply(4, [said('a')]), idle(5)]);
  assert.equal(of(first, 'turn.started').length, 1);
  assert.equal(of(first, 'turn.completed').length, 0);
  assert.equal(reader.busy, true);
  const rest = reader.read([shell(1, 'sleep 9', 8), user(3, 'Go'), reply(4, [said('a')]), idle(5)]);
  assert.deepEqual(kinds(rest), ['tool.completed', 'context.report', 'usage', 'turn.completed']);
  assert.equal(reader.busy, false);
});

test('a failed turn names the reason; a limit is marked', () => {
  const reader = history();
  const events = reader.read([user(1, 'Go'), idle(2, 'failed', { type: 'provider.rate-limit', message: 'Rate limit reached', status: 429 })]);
  assert.deepEqual(of(events, 'turn.completed')[0]!.data, { status: 'failed', error: 'Rate limit reached' });
  assert.equal(reader.limited, true);
  const refused = history().read([user(1, 'Go'), reply(2, [], { finish: 'content-filter' }), idle(3)]);
  assert.deepEqual(of(refused, 'turn.completed')[0]!.data, { status: 'failed', error: 'The model refused the request' });
});

test('a changed model and effort say what is in force', () => {
  const switched = (n: number, ref: object) => ({ id: `msg_${n}`, type: 'model-switched', model: ref, time: { created: n } }) as Message;
  const events = history().read([switched(1, { id: 'claude-opus-5-5', providerID: 'anthropic', variant: 'high' }),
    switched(2, { id: 'claude-opus-5-5', providerID: 'anthropic', variant: 'default' })]);
  assert.deepEqual(events.map(e => e.data), [
    { code: 'model.changed', model: 'anthropic/claude-opus-5-5', effort: 'high', text: 'From the next message: anthropic/claude-opus-5-5, effort high' },
    { code: 'model.changed', model: 'anthropic/claude-opus-5-5', text: 'From the next message: anthropic/claude-opus-5-5' }]);
});

test('an MCP call through OpenCode\'s script tool has the server\'s name', () => {
  const call = { type: 'tool', id: 'c', name: 'execute', time: { created: 2, ran: 2, completed: 2 },
    state: { status: 'completed', input: { code: 'return tools["wrapt"].wrapt_whoami({})' }, content: [said('{}')], metadata: {} } };
  const started = of(history().read([user(1, 'Who?'), reply(2, [call]), idle(3)]), 'tool.started')[0]!.data;
  assert.deepEqual([started.family, started.name, started.server, started.module], ['mcp', 'wrapt_whoami', 'wrapt', 'wrapt']);
});

test('the last reading closes a turn that was cut, once', () => {
  const reader = history();
  reader.read([user(1, 'Go')]);
  const cut = [user(1, 'Go'), streaming(2, [said('Half')])];
  const closing = reader.read(cut, true);
  assert.deepEqual(kinds(closing), ['message.agent', 'turn.completed']);
  assert.equal(of(closing, 'turn.completed')[0]!.data.status, 'interrupted');
  assert.deepEqual(reader.read(cut, true), []);
  // The driver died before that: the next one closes the same turn, under the same ids.
  const recovered = history().read(cut, true);
  assert.deepEqual(recovered.slice(-2).map(e => e.event_id), closing.map(e => e.event_id));
});

test('a turn whose messages an undo removed is closed', () => {
  const reader = history();
  const [, started] = reader.read([user(1, 'Go')]);
  const events = reader.read([user(5, 'Other'), reply(6, [said('b')]), idle(7)]);
  assert.deepEqual([events[0]!.kind, events[0]!.turn], ['turn.completed', started!.turn]);
  assert.equal(of(events, 'turn.completed').length, 2);
});

test('compacting counts its tokens and opens no turn', () => {
  const compaction = { id: 'msg_4', type: 'compaction', status: 'completed', reason: 'manual', summary: 's', model, tokens, time: { created: 4 } } as Message;
  const reader = history();
  reader.read([user(1, 'Go'), reply(2, [said('a')]), idle(3)]);
  const events = reader.read([user(1, 'Go'), reply(2, [said('a')]), idle(3), compaction, idle(5)]);
  assert.deepEqual(kinds(events), ['usage']);
  assert.equal(events[0]!.turn, null);
});

test('the reader says up to where everything is settled', () => {
  const reader = history();
  reader.read([user(1, 'Go')]);
  assert.equal(reader.settled, undefined);
  reader.read([user(1, 'Go'), idle(2), user(3, 'More')]);
  assert.deepEqual(reader.settled, { id: 'msg_2', at: 2 });
});

test('reading goes back from the newest message to the point, over pages', async () => {
  const all = Array.from({ length: 7 }, (_, i) => user(i + 1, `m${i + 1}`));
  const pages: (string | undefined)[] = [];
  // As OpenCode: newest first, and a cursor for the next page.
  const page = async (cursor?: string) => {
    pages.push(cursor);
    const end = cursor === undefined ? all.length : Number(cursor);
    const data = all.slice(Math.max(0, end - 3), end).reverse();
    return { data, ...(end - 3 > 0 ? { next: String(end - 3) } : {}) };
  };
  const ids = async (point?: { id?: string; at: number }) => (await readSince(page, point)).map(m => m.id);
  assert.deepEqual(await ids({ id: 'msg_6', at: 6 }), ['msg_7']);
  assert.deepEqual(pages, [undefined]);
  assert.deepEqual(await ids({ id: 'msg_2', at: 2 }), ['msg_3', 'msg_4', 'msg_5', 'msg_6', 'msg_7']);
  assert.equal((await ids()).length, 7);
  // An undo removed the message of the point: the time decides.
  assert.deepEqual(await ids({ id: 'msg_gone', at: 5 }), ['msg_5', 'msg_6', 'msg_7']);
  assert.deepEqual(await ids({ id: 'msg_7', at: 7 }), []);
});
