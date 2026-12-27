import assert from 'node:assert/strict';
import { test } from 'node:test';
import { LineDecoder, encodeLine, MAX_LINE_BYTES } from '../src/protocol.ts';
import { claudeTool, makeEvent, MAX_FIELD_BYTES, TRUNCATED } from '../src/events.ts';
import { start, send } from './support.test.ts';
import type { Command, DriverLine } from '../src/protocol.ts';

test('protocol decodes valid commands across arbitrary UTF-8 chunk boundaries', () => {
  const commands: Command[] = [];
  const errors: DriverLine[] = [];
  const reader = new LineDecoder(command => commands.push(command), line => errors.push(line));
  const expected: Command[] = [start, send('Hi 🦊'), { t: 'interrupt' },
    { t: 'approve', approval_id: 'approval', decision: 'allow_once' },
    { t: 'set_permission_mode', mode: 'ask' }, { t: 'stop' }];
  const wire = Buffer.from(expected.map(value => JSON.stringify(value)).join('\r\n') + '\n');
  for (const byte of wire) reader.push(Buffer.from([byte]));
  assert.deepEqual(commands, expected);
  assert.deepEqual(errors, []);
});

test('unknown commands, bad JSON and malformed command objects report errors and recover', () => {
  const commands: Command[] = [];
  const errors: DriverLine[] = [];
  const reader = new LineDecoder(command => commands.push(command), line => errors.push(line));
  reader.push(Buffer.from('oops\n{"t":"unknown"}\nnull\n[]\n{"t":"send","text":5}\n{"t":"stop"}\n'));
  assert.equal(errors.length, 5);
  assert.equal(errors[0]?.t, 'error');
  assert.ok(errors.some(line => line.t === 'error' && line.code === 'bad_line'));
  assert.deepEqual(commands, [{ t: 'stop' }]);
});

test('object-valued discriminators and decisions cannot throw during validation', () => {
  const commands: Command[] = [];
  const errors: DriverLine[] = [];
  const reader = new LineDecoder(command => commands.push(command), line => errors.push(line));
  assert.doesNotThrow(() => reader.push(Buffer.from([
    { t: { toString: 42 } },
    { t: 'approve', approval_id: 'fictional', decision: { toString: 42 } },
    { t: 'stop' },
  ].map(value => JSON.stringify(value)).join('\n') + '\n')));
  assert.equal(errors.length, 2);
  assert.deepEqual(commands, [{ t: 'stop' }]);
});

test('every unrecognized Claude tool is other, including names shared with Object properties', () => {
  for (const name of ['Unknown', 'constructor', 'toString', '__proto__']) {
    assert.deepEqual(claudeTool(name), { family: 'other', name });
  }
  assert.deepEqual(claudeTool('mcp__wrapt__meetings_search'), {
    family: 'mcp', name: 'mcp__wrapt__meetings_search', server: 'wrapt', module: 'meetings',
  });
});

test('an oversized line is refused once, discarded through newline, and the next line is read', () => {
  const commands: Command[] = [];
  const errors: DriverLine[] = [];
  const reader = new LineDecoder(command => commands.push(command), line => errors.push(line));
  for (let i = 0; i < 20; i++) reader.push(Buffer.alloc(100_000, 120));
  reader.push(Buffer.from('\n{"t":"stop"}\n'));
  assert.equal(errors.length, 1);
  assert.ok(errors[0]?.t === 'error' && errors[0].code === 'line_too_large');
  assert.deepEqual(commands, [{ t: 'stop' }]);
});

test('line size is measured in bytes and accepts the exact limit', () => {
  const errors: DriverLine[] = [];
  const reader = new LineDecoder(() => {}, line => errors.push(line));
  const wire = JSON.stringify(send('🦊'));
  reader.push(Buffer.from(wire + ' '.repeat(MAX_LINE_BYTES - Buffer.byteLength(wire)) + '\n'));
  assert.deepEqual(errors, []);
  reader.push(Buffer.from(wire + ' '.repeat(MAX_LINE_BYTES - Buffer.byteLength(wire) + 1) + '\n'));
  assert.equal(errors.length, 1);
});

test('normalized events have UUIDs, UTC millisecond timestamps, and bounded UTF-8 output/diff', () => {
  const event = makeEvent('tool.completed', { call_id: 'shell', status: 'ok', output: '🦊'.repeat(100_000) }, 'tu_test');
  assert.match(event.event_id, /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/);
  assert.match(event.at, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/);
  assert.equal(event.origin, 'chat');
  assert.equal(event.turn, 'tu_test');
  assert.ok(Buffer.byteLength(event.data.output!) <= MAX_FIELD_BYTES);
  assert.ok(event.data.output!.endsWith(TRUNCATED));
  assert.ok(!event.data.output!.includes('�'));
  const file = makeEvent('file.changed', { path: 'file.ts', change: 'modified', diff: 'x'.repeat(300_000) }, null);
  assert.ok(Buffer.byteLength(file.data.diff!) <= MAX_FIELD_BYTES);
  assert.ok(file.data.diff!.endsWith(TRUNCATED));
  assert.ok(Buffer.byteLength(encodeLine({ t: 'event', event })) <= MAX_LINE_BYTES + 1);
});

test('the encoder never writes a JSON line over the limit, including JSON escaping', () => {
  const event = makeEvent('tool.completed', { call_id: 'shell', status: 'ok', output: '\u0000'.repeat(300_000) }, null);
  const line = encodeLine({ t: 'event', event });
  assert.ok(Buffer.byteLength(line) <= MAX_LINE_BYTES + 1);
  assert.equal(JSON.parse(line).t, 'error');
});

test('start accepts an optional boolean unattended and refuses other types', () => {
  const commands: Command[] = [];
  const errors: DriverLine[] = [];
  const reader = new LineDecoder(command => commands.push(command), line => errors.push(line));
  const lines = [{ ...start, unattended: true }, { ...start, unattended: false }, { ...start, unattended: 'yes' },
    { ...start, unattended: 1 }, { ...start, unattended: null }];
  reader.push(Buffer.from(lines.map(value => JSON.stringify(value)).join('\n') + '\n'));
  assert.deepEqual(commands, [{ ...start, unattended: true }, { ...start, unattended: false }]);
  assert.equal(errors.length, 3);
});

function decode(...values: unknown[]): { commands: Command[]; errors: DriverLine[] } {
  const commands: Command[] = [];
  const errors: DriverLine[] = [];
  const reader = new LineDecoder(command => commands.push(command), line => errors.push(line));
  reader.push(Buffer.from(values.map(value => JSON.stringify(value)).join('\n') + '\n'));
  return { commands, errors };
}
const codes = (errors: DriverLine[]) => errors.map(line => line.t === 'error' ? line.code : line.t);

test('set_model is valid with and without effort and fast; bad values are bad_command', () => {
  const valid = [{ t: 'set_model', model: 'claude-sonnet-5-5' },
    { t: 'set_model', model: 'm', effort: 'max', fast: false }, { t: 'set_model', model: 'm', fast: true }];
  const ok = decode(...valid);
  assert.deepEqual(ok.commands, valid);
  assert.deepEqual(ok.errors, []);
  const bad = decode({ t: 'set_model', model: '' }, { t: 'set_model' }, { t: 'set_model', model: 'm', effort: 'turbo' },
    { t: 'set_model', model: 'm', fast: 'yes' });
  assert.deepEqual(bad.commands, []);
  assert.deepEqual(codes(bad.errors), ['bad_command', 'bad_command', 'bad_command', 'bad_command']);
});

test('start accepts auto only for Claude and not unattended; effort and fast are validated', () => {
  const good = [{ ...start, permission_mode: 'auto' }, { ...start, effort: 'xhigh', fast: true },
    { ...start, agent: 'codex', effort: 'low', fast: false },
    { ...start, agent: 'opencode', session: 'ses_fictional0001', resume: true, model: 'openai/gpt-6.1-sol', effort: 'high' }];
  const ok = decode(...good);
  assert.deepEqual(ok.commands, good);
  const bad = decode({ ...start, agent: 'codex', permission_mode: 'auto' }, { ...start, permission_mode: 'auto', unattended: true },
    { ...start, agent: 'codex', fast: true }, { ...start, effort: 'turbo' }, { ...start, fast: 1 },
    { ...start, agent: 'opencode', permission_mode: 'auto' }, { ...start, agent: 'opencode', fast: true },
    { ...start, agent: 'gemini' });
  assert.deepEqual(bad.commands, []);
  assert.deepEqual(codes(bad.errors), Array(8).fill('bad_command'));
});

test('set_permission_mode accepts auto', () => {
  const { commands, errors } = decode({ t: 'set_permission_mode', mode: 'auto' });
  assert.deepEqual(commands, [{ t: 'set_permission_mode', mode: 'auto' }]);
  assert.deepEqual(errors, []);
});

test('send accepts a boolean plan flag and rejects any other plan value', () => {
  const ok = decode(send('plan it', false, true), { ...send('plain'), plan: false });
  assert.deepEqual(ok.commands, [send('plan it', false, true), { ...send('plain'), plan: false }]);
  assert.deepEqual(ok.errors, []);
  const bad = decode({ ...send(), plan: 'yes' }, { ...send(), plan: 1 }, { ...send(), plan: null });
  assert.deepEqual(bad.commands, []);
  assert.deepEqual(codes(bad.errors), ['bad_command', 'bad_command', 'bad_command']);
});

test('a send command accepts an attachment path and refuses a non-string one', () => {
  const lines: unknown[] = [];
  const commands: unknown[] = [];
  const decoder = new LineDecoder(command => commands.push(command), line => lines.push(line));
  decoder.push(Buffer.from('{"t":"send","text":"x","interrupt":false,"attachments":[{"name":"a","file_id":"f","path":"/p/a"},{"name":"T-1"}]}\n'));
  decoder.push(Buffer.from('{"t":"send","text":"x","interrupt":false,"attachments":[{"name":"a","path":7}]}\n'));
  assert.equal(commands.length, 1);
  assert.deepEqual(lines, [{ t: 'error', code: 'bad_command', message: 'Invalid or unknown driver command' }]);
});

test('start takes a console and its openings, for OpenCode only', () => {
  const opencode = { ...start, agent: 'opencode' };
  const good = [{ ...opencode, console: '0f0e0d0c-0000-4000-8000-000000000001' },
    { ...opencode, consoles: { held: ['0f0e0d0c-0000-4000-8000-000000000001'], delivered: [] } }];
  assert.deepEqual(decode(...good).errors, []);
  const bad = decode({ ...start, console: '0f0e0d0c-0000-4000-8000-000000000001' }, { ...opencode, console: '../../etc' },
    { ...opencode, consoles: { held: ['x/y'], delivered: [] } }, { ...opencode, consoles: [] });
  assert.deepEqual(codes(bad.errors), Array(4).fill('bad_command'));
});

test('a start scope is three checked fields, for Claude only', () => {
  const accepted = (extra: object) => {
    const commands: unknown[] = [], lines: DriverLine[] = [];
    const decoder = new LineDecoder(command => commands.push(command), line => lines.push(line));
    decoder.push(Buffer.from(`${JSON.stringify({ t: 'start', agent: 'claude', session: null, resume: false, cwd: '/data/workspace',
      model: 'fictional-model', permission_mode: 'ask', ...extra })}\n`));
    return commands.length === 1 && lines.length === 0;
  };
  const scope = { config_root: '/', instruction_excludes: ['/home/ada/CLAUDE.md'], skill_dirs: ['/home/ada/skills'] };
  assert.equal(accepted({}), true);
  assert.equal(accepted({ scope }), true);
  assert.equal(accepted({ scope: { ...scope, instruction_excludes: [], skill_dirs: [] } }), true);
  for (const bad of [null, '/', [], {}, { ...scope, config_root: '' }, { ...scope, config_root: 1 },
    { ...scope, instruction_excludes: [1] }, { ...scope, skill_dirs: '/home/ada/skills' }]) {
    assert.equal(accepted({ scope: bad }), false, JSON.stringify(bad));
  }
  assert.equal(accepted({ agent: 'codex', scope }), false);
});
