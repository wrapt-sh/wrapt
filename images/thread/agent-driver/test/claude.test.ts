import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { CanUseTool, HookInput, SDKMessage } from '@anthropic-ai/claude-agent-sdk';
import { createClaudeAdapter } from '../src/claude.ts';
import type { DriverLine } from '../src/protocol.ts';
import type { QueryFactory } from '../src/claude.ts';
import { assertGolden, data, fakeClaude, fixture, send, start, until } from './support.test.ts';

const PARENT = 'toolu_agent_1';
const events = (lines: DriverLine[]) => lines.flatMap(line => line.t === 'event' ? [line.event] : []);
const parentOf = (event: object) => (event as { parent?: string }).parent;
const askTool = (extra: Partial<Parameters<CanUseTool>[2]>): Parameters<CanUseTool>[2] =>
  ({ signal: new AbortController().signal, toolUseID: 'toolu_sub_bash', requestId: 'req', ...extra });

async function subagentRun() {
  const messages = await fixture<SDKMessage>('claude/subagent.jsonl');
  const fake = fakeClaude(messages);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  return { fake, lines, adapter, messages };
}

test('Claude fixture maps text, partials, safe reasoning, each tool family, files, plans and per-model usage', async () => {
  const messages = await fixture<SDKMessage>('claude/stream.jsonl');
  const fake = fakeClaude(messages);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(fake.ordering, ['input', 'init']);
  assert.equal(fake.inputs[0]?.message.content, 'Hello');
  assert.equal(fake.inputs[0]?.session_id, start.session);
  // The core stored the message when it was posted; the driver must not repeat it.
  assert.deepEqual(data(lines, 'message.user'), []);
  assert.deepEqual(data(lines, 'message.agent.delta').map(item => item.text), ['Hel', 'lo']);
  assert.deepEqual(data(lines, 'message.agent'), [{ msg_id: 'assistant-1', text: 'Hello' }]);
  assert.equal(data(lines, 'message.agent.delta')[0]?.msg_id, data(lines, 'message.agent')[0]?.msg_id);
  assert.deepEqual(data(lines, 'reasoning'), [{}]);
  assert.ok(!JSON.stringify(lines).includes('RAW_THINKING_MUST_NOT_LEAK'));
  assert.deepEqual(data(lines, 'tool.started').map(item => item.family),
    ['shell', 'edit', 'edit', 'edit', 'edit', 'read', 'read', 'read', 'search', 'web', 'web', 'subagent', 'subagent', 'other', 'mcp', 'mcp', 'other']);
  const wrapt = data(lines, 'tool.started').find(item => item.call_id === 'harness');
  assert.equal(wrapt?.server, 'plugin_wrapt_wrapt');
  assert.equal(wrapt?.module, 'meetings');
  assert.equal(data(lines, 'tool.started').find(item => item.call_id === 'external')?.module, undefined);
  assert.equal(data(lines, 'tool.completed').find(item => item.call_id === 'unknown')?.status, 'error');
  assert.deepEqual(data(lines, 'file.changed').map(item => [item.path, item.change]),
    [['src/example.ts', 'modified'], ['src/new.ts', 'created'], ['src/multi.ts', 'modified']]);
  assert.deepEqual(data(lines, 'plan.updated'), [{ items: [{ text: 'Build driver', status: 'in_progress' }] }]);
  assert.deepEqual(data(lines, 'usage'), [
    { model: 'fictional-main', input: 11, cache_read: 3, cache_write: 4, output: 7 },
    { model: 'fictional-helper', input: 5, cache_read: 0, cache_write: 1, output: 2 },
  ]);
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'done' }]);
  assert.deepEqual(lines.filter(line => line.t === 'state'), [{ t: 'state', busy: true }, { t: 'state', busy: false }]);
  await adapter.stop();
  assert.equal(fake.closed, true);
  assert.deepEqual(await fake.nextInput(), { done: true, value: undefined });
  await assertGolden('claude', lines);
});

test('Claude rate limits distinguish allowed windows from rejected requests', async () => {
  const fake = fakeClaude(await fixture<SDKMessage>('claude/limits.jsonl'));
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send());
  await until(() => lines.filter(line => line.t === 'limit').length === 3);
  assert.deepEqual(lines.filter(line => line.t === 'limit'), [
    { t: 'limit', signal: 'window_report', five_hour_pct: 35 },
    { t: 'limit', signal: 'window_report', weekly_pct: 81 },
    { t: 'limit', signal: 'limit_hit', resets_at: '2026-10-25T18:00:00.000Z' },
  ]);
  await adapter.stop();
});

for (const restricted of [true, false]) {
  for (const resume of [true, false]) {
    test(`Claude options never restrict tools, even with an extra restricted=${restricted}; resume=${resume}`, async () => {
      const fake = fakeClaude();
      // The codec preserves unknown fields; they must not change the SDK options.
      const command = { ...start, restricted, resume };
      const adapter = createClaudeAdapter(command, () => {}, fake.query);
      await adapter.send(send());
      const options = fake.params.options!;
      assert.deepEqual(options.settingSources, ['user', 'project', 'local']);
      assert.equal(options.includePartialMessages, true);
      assert.equal(options.permissionMode, 'bypassPermissions');
      assert.equal(options.allowDangerouslySkipPermissions, true);
      assert.equal(options.pathToClaudeCodeExecutable, '/usr/local/bin/claude');
      assert.equal(options.cwd, start.cwd);
      assert.equal(options.model, start.model);
      assert.equal(options.env, process.env);
      assert.equal(options.sessionId, resume ? undefined : start.session);
      assert.equal(options.resume, resume ? start.session : undefined);
      assert.equal(Object.hasOwn(options, 'disallowedTools'), false);
      await adapter.stop();
    });
  }
}

test('Claude canUseTool: allow_once, allow_thread remembers only that tool, and deny', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  assert.equal(fake.params.options?.permissionMode, 'default');
  const canUseTool = fake.params.options!.canUseTool!;
  const options: Parameters<CanUseTool>[2] = {
    signal: new AbortController().signal, toolUseID: 'permission-call', requestId: 'permission-request',
  };
  const input = { command: 'echo fictional' };
  for (const decision of ['allow_once', 'allow_thread', 'deny'] as const) {
    const tool = decision === 'deny' ? 'Edit' : 'Bash';
    const response = canUseTool(tool, input, options);
    const request = data(lines, 'approval.requested').at(-1)!;
    assert.match(request.approval_id, /^[0-9a-f-]{36}$/);
    assert.equal(request.call_id, 'permission-call');
    assert.equal(request.kind, 'tool');
    assert.deepEqual(request.details, { tool, input });
    await adapter.approve({ t: 'approve', approval_id: request.approval_id, decision, message: 'Fictional decision' });
    assert.deepEqual(await response, decision === 'deny'
      ? { behavior: 'deny', message: 'Fictional decision' }
      : { behavior: 'allow', updatedInput: input });
  }
  const count = data(lines, 'approval.requested').length;
  assert.deepEqual(await canUseTool('Bash', input, options), { behavior: 'allow', updatedInput: input });
  assert.equal(data(lines, 'approval.requested').length, count);
  assert.deepEqual(data(lines, 'approval.resolved').map(item => item.decision), ['allow_once', 'allow_thread', 'deny']);
  await adapter.stop();
});

test('Claude pending approval is cancelled on SDK abort and cannot later be approved', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  const controller = new AbortController();
  const response = fake.params.options!.canUseTool!('Bash', {}, { signal: controller.signal, toolUseID: 'call', requestId: 'req' });
  controller.abort();
  const result = await response;
  assert.ok(result);
  assert.equal(result.behavior, 'deny');
  await adapter.stop();
});

test('Claude interrupt and permission changes call the query controls; stop cancels the open turn', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send());
  await adapter.interrupt();
  await adapter.setPermissionMode('ask');
  await adapter.setPermissionMode('autonomous');
  assert.equal(fake.interruptCalls, 1);
  assert.deepEqual(fake.modes, ['default', 'bypassPermissions']);
  await adapter.stop();
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'interrupted' }]);
  assert.equal(lines.at(-1)?.t, 'stopped');
});

test('Claude queues a send until result and interrupts before delivering an interrupting send', async () => {
  let release: (() => void) | undefined;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const order: string[] = [];
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), params => {
    const input = (params.prompt as AsyncIterable<unknown>)[Symbol.asyncIterator]();
    return {
      async *[Symbol.asyncIterator]() {
        await input.next(); order.push('first');
        await gate; yield result;
        await input.next(); order.push('second');
        yield result;
      },
      async interrupt() { order.push('interrupt'); return undefined; },
      async setPermissionMode() {}, async setModel() {}, async applyFlagSettings() {}, close() { release!(); },
    };
  });
  await adapter.send(send('first'));
  await until(() => order.includes('first'));
  await adapter.send(send('second', true));
  assert.deepEqual(order, ['first', 'interrupt']);
  assert.equal(data(lines, 'message.user').length, 0);
  release!();
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(order, ['first', 'interrupt', 'second']);
  assert.deepEqual(data(lines, 'turn.completed').map(item => item.status), ['interrupted', 'done']);
  const turns = lines.flatMap(line => line.t === 'event' && line.event.kind === 'turn.started' ? [line.event.turn] : []);
  assert.notEqual(turns[0], turns[1]);
  await adapter.stop();
});

test('Claude error results fail the turn with the SDK error text', async () => {
  const messages = await fixture<SDKMessage>('claude/errors.jsonl');
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fakeClaude(messages).query);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length > 0);
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'failed', error: 'Fictional execution failure' }]);
  await adapter.stop();
});

test('Claude non-interrupting sends wait for the current result; cumulative usage becomes per-turn usage', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  assert.equal(result.type, 'result');
  let release: (() => void) | undefined;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const inputs: unknown[] = [];
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), params => {
    const input = (params.prompt as AsyncIterable<SDKMessage>)[Symbol.asyncIterator]();
    return {
      async *[Symbol.asyncIterator]() {
        inputs.push((await input.next()).value);
        await gate;
        yield result;
        inputs.push((await input.next()).value);
        yield { ...result, modelUsage: { 'fictional-main': { ...result.modelUsage['fictional-main']!, inputTokens: 14, outputTokens: 9 } } };
      },
      async interrupt() { assert.fail('Queued input must not interrupt'); },
      async setPermissionMode() {}, async setModel() {}, async applyFlagSettings() {}, close() { release!(); },
    };
  });
  await adapter.send(send('first'));
  await until(() => inputs.length === 1);
  await adapter.send(send('second'));
  assert.equal(inputs.length, 1);
  release!();
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(data(lines, 'message.user'), []);
  assert.equal(data(lines, 'turn.started').length, 2);
  assert.deepEqual(data(lines, 'usage').at(-1), { model: 'fictional-main', input: 3, cache_read: 0, cache_write: 0, output: 2 });
  await adapter.stop();
});

test('Claude stop settles pending approval, closes the query and input, and emits stopped once', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  const pending = fake.params.options!.canUseTool!('Edit', {}, {
    signal: new AbortController().signal, toolUseID: 'call', requestId: 'req',
  });
  await adapter.stop();
  await adapter.stop();
  const response = await pending;
  assert.ok(response);
  assert.equal(response.behavior, 'deny');
  assert.equal(fake.closed, true);
  assert.equal((await fake.nextInput()).done, true);
  assert.equal(lines.filter(line => line.t === 'stopped').length, 1);
});

test('Claude unattended start: bypass even in ask mode, AskUserQuestion disallowed (merged), never an approval', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const command = { ...start, permission_mode: 'ask' as const, unattended: true };
  const adapter = createClaudeAdapter(command, line => lines.push(line), fake.query);
  await adapter.send(send());
  const options = fake.params.options!;
  assert.equal(options.permissionMode, 'bypassPermissions');
  assert.equal(options.allowDangerouslySkipPermissions, true);
  assert.deepEqual(options.disallowedTools, ['AskUserQuestion']);
  const tool = { signal: new AbortController().signal, toolUseID: 'call', requestId: 'req' };
  assert.deepEqual(await options.canUseTool!('Bash', { command: 'echo fictional' }, tool),
    { behavior: 'allow', updatedInput: { command: 'echo fictional' } });
  assert.deepEqual(await options.canUseTool!('AskUserQuestion', { questions: [] }, tool), { behavior: 'deny',
    message: 'No person is available in a loop run; decide yourself and continue.' });
  assert.deepEqual(data(lines, 'approval.requested'), []);
  await adapter.stop();
});

test('Claude unattended start refuses a switch to ask and keeps bypass', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, unattended: true }, line => lines.push(line), fake.query);
  await adapter.send(send());
  await adapter.setPermissionMode('ask');
  await adapter.setPermissionMode('autonomous');
  assert.deepEqual(fake.modes, []); // the SDK mode is never touched: it stays bypassPermissions
  assert.deepEqual(lines.filter(line => line.t === 'error'), [
    { t: 'error', code: 'unsupported', message: 'A loop run is always autonomous' }]);
  await adapter.stop();
});

test('Claude interactive and unattended=false starts keep today options', async () => {
  for (const extra of [{}, { unattended: false }]) {
    const fake = fakeClaude();
    const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask', ...extra }, () => {}, fake.query);
    await adapter.send(send());
    assert.equal(fake.params.options?.permissionMode, 'default');
    assert.equal(Object.hasOwn(fake.params.options!, 'disallowedTools'), false);
    await adapter.stop();
  }
});

test('Claude runs the executable WRAPT_CLAUDE_BINARY names (host runner), else the image path', async () => {
  const before = process.env.WRAPT_CLAUDE_BINARY;
  try {
    process.env.WRAPT_CLAUDE_BINARY = '/opt/fictional/bin/claude';
    const fake = fakeClaude();
    const adapter = createClaudeAdapter(start, () => {}, fake.query);
    await adapter.send(send());
    assert.equal(fake.params.options!.pathToClaudeCodeExecutable, '/opt/fictional/bin/claude');
    await adapter.stop();
  } finally {
    if (before === undefined) delete process.env.WRAPT_CLAUDE_BINARY;
    else process.env.WRAPT_CLAUDE_BINARY = before;
  }
});

const change = (model = 'claude-sonnet-5-5', extra: { effort?: 'high'; fast?: boolean } = {}) =>
  ({ t: 'set_model' as const, model, ...extra });
const tool = { signal: new AbortController().signal, toolUseID: 'call', requestId: 'req' };

test('Claude reads nothing from the folders above the thread: the start scope reaches the SDK', async () => {
  const scope = {
    config_root: '/',
    instruction_excludes: ['/home/ada/CLAUDE.md', '/home/ada/.claude/rules/**'],
    skill_dirs: ['/home/ada/run/th-1/home/.wrapt/repository-skills/shop'],
  };
  for (const fast of [false, true]) {
    const fake = fakeClaude();
    const adapter = createClaudeAdapter({ ...start, scope, ...(fast ? { fast } : {}) }, () => {}, fake.query);
    await adapter.send(send());
    const options = fake.params.options!;
    assert.equal(options.projectConfigRoot, '/');
    assert.deepEqual(options.additionalDirectories, scope.skill_dirs);
    assert.deepEqual(options.settings, { ...(fast ? { fastMode: true } : {}), claudeMdExcludes: scope.instruction_excludes });
    // The repositories' own instructions need the project source.
    assert.deepEqual(options.settingSources, ['user', 'project', 'local']);
    await adapter.stop();
  }
  const fake = fakeClaude();
  const adapter = createClaudeAdapter(start, () => {}, fake.query);
  await adapter.send(send());
  for (const key of ['projectConfigRoot', 'additionalDirectories', 'settings']) {
    assert.equal(Object.hasOwn(fake.params.options!, key), false, `${key} without a scope`);
  }
  await adapter.stop();
});

test('Claude start options carry effort, fast mode and auto permission mode', async () => {
  const fake = fakeClaude();
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'auto', effort: 'xhigh', fast: true }, () => {}, fake.query);
  await adapter.send(send());
  const options = fake.params.options!;
  assert.equal(options.effort, 'xhigh');
  assert.deepEqual(options.settings, { fastMode: true });
  assert.equal(options.permissionMode, 'auto');
  assert.equal(options.allowDangerouslySkipPermissions, true);
  await adapter.stop();
  const plain = fakeClaude();
  const other = createClaudeAdapter(start, () => {}, plain.query);
  await other.send(send());
  assert.equal(Object.hasOwn(plain.params.options!, 'effort'), false);
  assert.equal(Object.hasOwn(plain.params.options!, 'settings'), false);
  await other.stop();
});

test('Claude set_model before the first query lands in the start options and is announced', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.setModel(change('claude-opus-5', { effort: 'high', fast: true }));
  await adapter.send(send());
  const options = fake.params.options!;
  assert.equal(options.model, 'claude-opus-5');
  assert.equal(options.effort, 'high');
  assert.deepEqual(options.settings, { fastMode: true });
  assert.deepEqual(fake.controls, []);
  assert.deepEqual(data(lines, 'system').map(item => item.code), ['model.changed']);
  assert.match(data(lines, 'system')[0]!.text, /claude-opus-5.*effort high.*fast mode on/);
  await adapter.stop();
});

test('Claude set_model while idle is applied before the next input', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.setModel(change('claude-sonnet-5-5', { effort: 'high', fast: false }));
  assert.deepEqual(fake.controls, []); // nothing until the next message
  await adapter.send(send('second'));
  await until(() => fake.controls.length === 3);
  assert.deepEqual(fake.controls, [['setModel', 'claude-sonnet-5-5'], ['flags', { effortLevel: 'high' }], ['flags', { fastMode: false }]]);
  const next = await fake.nextInput();
  assert.equal(next.done, false);
  assert.equal(fake.inputs.at(-1)?.message.content, 'second');
  assert.deepEqual(data(lines, 'system').map(item => item.code), ['model.changed']);
  assert.match(data(lines, 'system')[0]!.text, /From the next message: claude-sonnet-5-5, effort high, fast mode off/);
  await adapter.stop();
});

test('Claude set_model during a turn is applied after its result and before the next input', async () => {
  let release: (() => void) | undefined;
  const gate = new Promise<void>(resolve => { release = resolve; });
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const order: string[] = [];
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), params => {
    const input = (params.prompt as AsyncIterable<unknown>)[Symbol.asyncIterator]();
    return {
      async *[Symbol.asyncIterator]() {
        await input.next(); order.push('input first');
        await gate; order.push('result'); yield result;
        await input.next(); order.push('input second');
        yield result;
      },
      async interrupt() { return undefined; }, async setPermissionMode() {},
      async setModel(model) { order.push(`setModel ${model}`); },
      async applyFlagSettings(settings) { order.push(`flags ${JSON.stringify(settings)}`); },
      close() { release!(); },
    };
  });
  await adapter.send(send('first'));
  await until(() => order.includes('input first'));
  await adapter.setModel(change('claude-sonnet-5-5', { effort: 'high', fast: true }));
  await adapter.send(send('second'));
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(order, ['input first']);
  release!();
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(order, ['input first', 'result', 'setModel claude-sonnet-5-5',
    'flags {"effortLevel":"high"}', 'flags {"fastMode":true}', 'input second']);
  await adapter.stop();
});

test('Claude failing model controls emit an error and the turn still runs', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  fake.failControlWith(new Error('model refused'));
  await adapter.setModel(change());
  await adapter.send(send('second'));
  await until(() => lines.some(line => line.t === 'error'));
  assert.deepEqual(lines.filter(line => line.t === 'error'), [{ t: 'error', code: 'agent_error', message: 'model refused' }]);
  assert.equal((await fake.nextInput()).done, false);
  assert.equal(fake.inputs.at(-1)?.message.content, 'second');
  // The chat says so, and the core takes back the settings still in force.
  assert.deepEqual(data(lines, 'system'), [{ code: 'model.refused', model: start.model, fast: false,
    text: `The model change was not applied (model refused); ${start.model} stays on.` }]);
  await adapter.stop();
});

test('Claude defers Approve for me behind a pending model change, so fast mode is off first', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, fast: true }, line => lines.push(line), fake.query);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.setModel(change('claude-opus-5-5', { fast: false }));
  await adapter.setPermissionMode('auto');
  assert.deepEqual(fake.modes, []); // not before fast mode is off
  await adapter.send(send('second'));
  await until(() => fake.ordering.includes('push second'));
  // The change without effort also returns the effort to the model's default (OS5b-1 D5).
  assert.deepEqual(fake.ordering.filter(step => step !== 'input' && step !== 'init'),
    ['setModel', 'flags', 'flags', 'mode auto', 'push second']);
  assert.deepEqual(fake.controls.at(-1), ['flags', { fastMode: false }]);
  await adapter.stop();
});

test('Claude applies a stricter mode at once and drops a deferred Approve for me', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, fast: true }, line => lines.push(line), fake.query);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.setModel(change('claude-opus-5-5', { fast: false }));
  await adapter.setPermissionMode('auto');
  await adapter.setPermissionMode('ask');
  assert.deepEqual(fake.modes, ['default']);
  await adapter.send(send('second'));
  await until(() => fake.controls.length === 2);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(fake.modes, ['default']);
  await adapter.stop();
});

// Plan OS5b-1 D5, review M1: a set_model without effort is the model's own default effort.
test('Claude set_model without effort during a live session clears the effort to the model default', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const controls: unknown[] = [];
  let refuse = false;
  let release: (() => void) | undefined;
  const closed = new Promise<void>(resolve => { release = resolve; });
  const lines: DriverLine[] = [];
  // Answers every input with a result, so the session lives across several turns.
  const adapter = createClaudeAdapter({ ...start, effort: 'high' }, line => lines.push(line), params => ({
    async *[Symbol.asyncIterator]() {
      for await (const _input of params.prompt as AsyncIterable<unknown>) yield result;
      await closed;
    },
    async interrupt() { return undefined; }, async setPermissionMode() {},
    async setModel(model) { controls.push(['setModel', model]); if (refuse) throw new Error('model refused'); },
    async applyFlagSettings(settings) { controls.push(['flags', settings]); },
    close() { release!(); },
  }));
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.setModel(change('claude-sonnet-5-5', { fast: false }));
  await adapter.send(send('second'));
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(controls, [['setModel', 'claude-sonnet-5-5'], ['flags', { effortLevel: null }], ['flags', { fastMode: false }]]);
  // The next refused change names the settings in force: the default effort, so no effort at all.
  refuse = true;
  await adapter.setModel(change('claude-opus-5-5', { effort: 'high', fast: false }));
  await adapter.send(send('third'));
  await until(() => data(lines, 'turn.completed').length === 3);
  assert.deepEqual(data(lines, 'system').filter(item => item.code === 'model.refused'), [{ code: 'model.refused',
    model: 'claude-sonnet-5-5', fast: false, text: 'The model change was not applied (model refused); claude-sonnet-5-5 stays on.' }]);
  await adapter.stop();
});

test('Claude set_model without effort before the query starts drops the start effort', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, effort: 'xhigh', fast: true }, line => lines.push(line), fake.query);
  await adapter.setModel(change('claude-opus-5-5'));
  await adapter.send(send());
  const options = fake.params.options!;
  assert.equal(options.model, 'claude-opus-5-5');
  assert.equal(Object.hasOwn(options, 'effort'), false);
  // `fast` absent keeps the start's fast mode, as before.
  assert.deepEqual(options.settings, { fastMode: true });
  assert.deepEqual(fake.controls, []);
  await adapter.stop();
});

test('Claude a later set_model without effort wins over an earlier pending effort', async () => {
  const fake = fakeClaude();
  const adapter = createClaudeAdapter(start, () => {}, fake.query);
  await adapter.setModel(change('claude-opus-5-5', { effort: 'high', fast: true }));
  await adapter.setModel(change('claude-sonnet-5-5'));
  await adapter.send(send());
  const options = fake.params.options!;
  assert.equal(options.model, 'claude-sonnet-5-5');
  assert.equal(Object.hasOwn(options, 'effort'), false);
  assert.deepEqual(options.settings, { fastMode: true });
  await adapter.stop();
});

test('Claude unattended set_model is unsupported and does nothing', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, unattended: true }, line => lines.push(line), fake.query);
  await adapter.setModel(change());
  await adapter.send(send());
  assert.equal(fake.params.options!.model, start.model);
  assert.deepEqual(fake.controls, []);
  assert.deepEqual(lines.filter(line => line.t === 'error'), [
    { t: 'error', code: 'unsupported', message: 'A loop run keeps its model' }]);
  await adapter.stop();
});

test('Claude auto passes through setPermissionMode; a refused switch keeps the previous mode', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  await adapter.setPermissionMode('auto');
  assert.deepEqual(fake.modes, ['auto']);
  await adapter.setPermissionMode('ask');
  fake.failModeWith(new Error('not available'));
  await adapter.setPermissionMode('auto');
  assert.deepEqual(lines.filter(line => line.t === 'error'), [
    { t: 'error', code: 'unsupported', message: 'Approve for me is not available in this session' }]);
  // The chat says so, and the core takes back the mode still in force.
  assert.deepEqual(data(lines, 'system'), [{ code: 'permission.refused', mode: 'ask',
    text: 'Approve for me is not available in this session; Ask first stays on.' }]);
  // Still ask: the card is raised.
  const response = fake.params.options!.canUseTool!('Bash', { command: 'x' }, tool);
  const request = data(lines, 'approval.requested').at(-1)!;
  await adapter.approve({ t: 'approve', approval_id: request.approval_id, decision: 'deny' });
  assert.equal((await response)?.behavior, 'deny');
  await adapter.stop();
});

test('Claude in auto raises an approval card for an escalation and approve resolves it', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'auto' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  const input = { command: 'rm -rf build' };
  const response = fake.params.options!.canUseTool!('Bash', input, { ...tool, decisionReason: 'classifier unsure' });
  const request = data(lines, 'approval.requested').at(-1)!;
  assert.deepEqual(request.details, { tool: 'Bash', input });
  await adapter.approve({ t: 'approve', approval_id: request.approval_id, decision: 'allow_once' });
  assert.deepEqual(await response, { behavior: 'allow', updatedInput: input });
  await adapter.stop();
});

test('Claude turns a permission_denied message into the approval.auto_denied note', async () => {
  const denied = { type: 'system', subtype: 'permission_denied', tool_name: 'Bash', tool_use_id: 't1', decision_reason_type: 'classifier',
    decision_reason: 'deletes outside the workspace', message: 'blocked', uuid: 'u', session_id: 's' } as unknown as SDKMessage;
  const plain = { ...denied, decision_reason: undefined, tool_name: 'Edit' } as unknown as SDKMessage;
  // A deny rule is not Approve for me's block.
  const rule = { ...denied, decision_reason_type: 'rule', tool_name: 'Write' } as unknown as SDKMessage;
  const fake = fakeClaude([denied, rule, plain]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'auto' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  await until(() => data(lines, 'system').length === 2);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(data(lines, 'system'), [
    { code: 'approval.auto_denied', text: 'Approve for me blocked Bash: deletes outside the workspace' },
    { code: 'approval.auto_denied', text: 'Approve for me blocked Edit' }]);
  await adapter.stop();
});

test('Claude writes no Approve for me note for a denial in another mode', async () => {
  const denied = { type: 'system', subtype: 'permission_denied', tool_name: 'Bash', tool_use_id: 't1', decision_reason_type: 'classifier',
    message: 'blocked', uuid: 'u', session_id: 's' } as unknown as SDKMessage;
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([denied, result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(data(lines, 'system'), []);
  await adapter.stop();
});

test('Claude in auto shows every escalation, even of a tool allowed for the thread earlier', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  const first = fake.params.options!.canUseTool!('Bash', { command: 'ls' }, tool);
  const asked = data(lines, 'approval.requested').at(-1)!;
  await adapter.approve({ t: 'approve', approval_id: asked.approval_id, decision: 'allow_thread' });
  assert.equal((await first)?.behavior, 'allow');
  await adapter.setPermissionMode('auto');
  const escalated = fake.params.options!.canUseTool!('Bash', { command: 'rm -rf build' }, { ...tool, decisionReason: 'risky' });
  await until(() => data(lines, 'approval.requested').length === 2);
  const card = data(lines, 'approval.requested').at(-1)!;
  await adapter.approve({ t: 'approve', approval_id: card.approval_id, decision: 'deny' });
  assert.equal((await escalated)?.behavior, 'deny');
  await adapter.stop();
});

test('Claude subagent events carry parent on every kind; main-agent, turn and usage events carry none', async () => {
  const { lines, adapter } = await subagentRun();
  const all = events(lines);
  const child = all.filter(event => parentOf(event) !== undefined);
  assert.deepEqual(child.map(event => event.kind),
    ['message.agent.delta', 'reasoning', 'message.agent', 'tool.started', 'tool.completed']);
  assert.ok(child.every(event => parentOf(event) === PARENT));
  const started = all.filter(event => event.kind === 'tool.started');
  assert.deepEqual(started.map(event => (event.data as { call_id: string }).call_id), [PARENT, 'toolu_sub_bash']);
  assert.equal(Object.hasOwn(started[0]!, 'parent'), false);
  const completed = all.filter(event => event.kind === 'tool.completed');
  assert.deepEqual(completed.map(event => [(event.data as { call_id: string }).call_id, parentOf(event)]),
    [['toolu_sub_bash', PARENT], [PARENT, undefined]]);
  assert.equal(Object.hasOwn(completed[1]!, 'parent'), false);
  const text = all.filter(event => event.kind === 'message.agent');
  assert.deepEqual(text.map(event => [(event.data as { text: string }).text, parentOf(event)]), [['Looking', PARENT], ['Done', undefined]]);
  for (const kind of ['turn.started', 'turn.completed', 'usage'] as const) {
    assert.ok(all.filter(event => event.kind === kind).every(event => !Object.hasOwn(event, 'parent')));
  }
  assert.ok(!JSON.stringify(lines).includes('RAW_THINKING_MUST_NOT_LEAK'));
  await adapter.stop();
});

test('Claude subagent tool.completed and file.changed agree with the call parent', async () => {
  const content = (name: string, id: string, input: object) => [{ type: 'tool_use' as const, id, name, input }];
  const base = { session_id: 's', uuid: '00000000-0000-4000-8000-000000000010' as const };
  const messages = [
    { type: 'assistant', ...base, parent_tool_use_id: PARENT, message: { id: 'a', role: 'assistant', content: content('Write', 'w1', { file_path: '/data/workspace/x.ts' }) } },
    { type: 'user', ...base, parent_tool_use_id: PARENT, message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'w1', content: 'ok' }] } },
    { type: 'assistant', ...base, parent_tool_use_id: PARENT, message: { id: 'b', role: 'assistant', content: content('TodoWrite', 't1', { todos: [{ content: 'Step', status: 'pending' }] }) } },
    (await fixture<SDKMessage>('claude/subagent.jsonl')).at(-1)!,
  ] as unknown as SDKMessage[];
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fakeClaude(messages).query);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  const kinds = events(lines).filter(event => ['tool.started', 'file.changed', 'tool.completed', 'plan.updated'].includes(event.kind));
  assert.deepEqual(kinds.map(event => event.kind), ['tool.started', 'tool.completed', 'file.changed', 'tool.started', 'plan.updated']);
  assert.ok(kinds.every(event => parentOf(event) === PARENT));
  await adapter.stop();
});

test('Claude approval inside a subagent carries parent on requested and resolved', async () => {
  const { fake, lines, adapter } = await subagentRun();
  const response = fake.params.options!.canUseTool!('Bash', { command: 'ls modules' }, askTool({ agentID: 'agent-a1' }));
  const request = events(lines).find(event => event.kind === 'approval.requested')!;
  assert.equal(parentOf(request), PARENT);
  const id = (request.data as { approval_id: string }).approval_id;
  await adapter.approve({ t: 'approve', approval_id: id, decision: 'allow_once' });
  await response;
  assert.equal(parentOf(events(lines).find(event => event.kind === 'approval.resolved')!), PARENT);
  await adapter.stop();
});

test('Claude approval resolves parent from the tool call alone, and a cancelled approval keeps it', async () => {
  const { fake, lines, adapter } = await subagentRun();
  const response = fake.params.options!.canUseTool!('Bash', {}, askTool({ toolUseID: 'toolu_sub_bash', agentID: 'agent-unknown' }));
  assert.equal(parentOf(events(lines).find(event => event.kind === 'approval.requested')!), PARENT);
  await adapter.stop();
  assert.equal((await response)?.behavior, 'deny');
  assert.equal(parentOf(events(lines).find(event => event.kind === 'approval.resolved')!), PARENT);
});

for (const carrier of ['task_started', 'assistant'] as const) {
  test(`Claude approval race: the agent mapping arrives in a queued ${carrier} message`, async () => {
    const messages = await fixture<SDKMessage>('claude/subagent.jsonl');
    const mapping = messages.find(message => carrier === 'task_started'
      ? message.type === 'system' && message.subtype === 'task_started'
      : message.type === 'assistant' && message.parent_tool_use_id !== null)!;
    const lines: DriverLine[] = [];
    let response: ReturnType<CanUseTool> | undefined;
    const factory: QueryFactory = params => {
      const input = (params.prompt as AsyncIterable<unknown>)[Symbol.asyncIterator]();
      return {
        async *[Symbol.asyncIterator]() {
          await input.next();
          // The control request is read before the message that precedes it on the wire is consumed.
          response = params.options!.canUseTool!('Bash', {}, askTool({ toolUseID: 'toolu_unseen', agentID: 'agent-a1' }));
          yield mapping;
          await new Promise(() => {});
        },
        async interrupt() { return undefined; }, async setPermissionMode() {},
        async setModel() {}, async applyFlagSettings() {}, close() {},
      };
    };
    const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), factory);
    await adapter.send(send());
    await until(() => data(lines, 'approval.requested').length === 1);
    assert.equal(parentOf(events(lines).find(event => event.kind === 'approval.requested')!), PARENT);
    await adapter.stop();
    assert.equal((await response!)?.behavior, 'deny');
  });
}

test('Claude approval with an unknown agent id is still requested, without parent', async () => {
  const { fake, lines, adapter } = await subagentRun();
  void fake.params.options!.canUseTool!('Bash', {}, askTool({ toolUseID: 'toolu_other', agentID: 'agent-unknown' }));
  await until(() => data(lines, 'approval.requested').length === 1);
  assert.equal(Object.hasOwn(events(lines).find(event => event.kind === 'approval.requested')!, 'parent'), false);
  await adapter.stop();
  assert.equal(Object.hasOwn(events(lines).find(event => event.kind === 'approval.resolved')!, 'parent'), false);
});

test('Claude approval without agent id or known call is requested at once, without parent', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send());
  void fake.params.options!.canUseTool!('Bash', {}, askTool({ toolUseID: 'toolu_main' }));
  assert.equal(data(lines, 'approval.requested').length, 1);
  assert.equal(Object.hasOwn(events(lines).find(event => event.kind === 'approval.requested')!, 'parent'), false);
  await adapter.stop();
});

test('Claude options leave forwardSubagentText unset', async () => {
  const fake = fakeClaude();
  const adapter = createClaudeAdapter(start, () => {}, fake.query);
  await adapter.send(send());
  assert.equal(Object.hasOwn(fake.params.options!, 'forwardSubagentText'), false);
  await adapter.stop();
});

test('Claude runs subagents in the foreground: a PreToolUse hook sets run_in_background to false on Agent and Task', async () => {
  // Agents launch in the background by default (AgentInput.run_in_background); a background
  // call's result is its launch, not its end.
  const fake = fakeClaude();
  const adapter = createClaudeAdapter(start, () => {}, fake.query);
  await adapter.send(send());
  const matchers = fake.params.options!.hooks?.PreToolUse ?? [];
  assert.equal(matchers.length, 1);
  assert.equal(matchers[0]!.matcher, 'Agent|Task');
  const tool_input = { description: 'Survey', prompt: 'Look', subagent_type: 'Explore', run_in_background: true };
  const input = { hook_event_name: 'PreToolUse', tool_name: 'Agent', tool_use_id: PARENT, session_id: 's',
    transcript_path: '/tmp/t.jsonl', cwd: start.cwd, tool_input } as unknown as HookInput;
  const out = await matchers[0]!.hooks[0]!(input, PARENT, { signal: new AbortController().signal });
  assert.deepEqual(out, { hookSpecificOutput: { hookEventName: 'PreToolUse',
    updatedInput: { ...tool_input, run_in_background: false } } });
  await adapter.stop();
});

for (const status of ['completed', 'failed', 'stopped'] as const) {
  test(`Claude subagent moved to the background ends at its task notification (${status}), not at its launch`, async () => {
    const messages = await fixture<SDKMessage>('claude/subagent-background.jsonl');
    const last = messages.at(-1) as unknown as { status: string };
    last.status = status;
    const lines: DriverLine[] = [];
    const adapter = createClaudeAdapter(start, line => lines.push(line), fakeClaude(messages).query);
    await adapter.send(send());
    await until(() => data(lines, 'turn.completed').length === 1
      && data(lines, 'tool.completed').some(item => item.call_id === PARENT));
    const ends = events(lines).filter(event => event.kind === 'tool.completed' && (event.data as { call_id: string }).call_id === PARENT);
    assert.equal(ends.length, 1);
    assert.deepEqual(ends[0]!.data, { call_id: PARENT, status: status === 'completed' ? 'ok' : 'error',
      family: 'subagent', name: 'Agent', output: 'Modules: alpha, beta' });
    assert.equal(parentOf(ends[0]!), undefined);
    // It ends after what it did, and after the turn that launched it.
    const kinds = events(lines).map(event => event.kind);
    assert.ok(kinds.indexOf('turn.completed') < kinds.lastIndexOf('tool.completed'), kinds.join());
    await adapter.stop();
  });
}

// TC5 plan first: a plan turn, the plan card, and the switch back to the thread's mode.
const planTool = { ...tool, toolUseID: 'exit-plan' };
const planInput = { plan: '# Plan\n\n1. Fictional step', planFilePath: '/data/plans/fictional.md' };
const setMode = (mode: string) => [{ type: 'setMode', mode, destination: 'session' }];

test('Claude a first plan send starts the query in plan mode', async () => {
  const fake = fakeClaude();
  const adapter = createClaudeAdapter(start, () => {}, fake.query);
  await adapter.send(send('plan it', false, true));
  assert.equal(fake.params.options?.permissionMode, 'plan');
  assert.deepEqual(fake.modes, []);
  await adapter.stop();
});

test('Claude a later plan send switches to plan mode before the input is pushed', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.send(send('second', false, true));
  await until(() => fake.ordering.includes('push second'));
  assert.deepEqual(fake.modes, ['plan']);
  assert.deepEqual(fake.ordering.slice(-2), ['mode plan', 'push second']);
  await adapter.stop();
});

test('Claude a permission change while plan mode is being turned on is kept for the approval', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  const release = fake.holdMode('plan');
  await adapter.send(send('second', false, true));
  await until(() => fake.modes.includes('plan'));
  // Full access chosen while the SDK is still switching to plan mode must not end plan mode.
  await adapter.setPermissionMode('autonomous');
  release();
  await until(() => fake.ordering.includes('push second'));
  assert.deepEqual(fake.modes, ['plan']);
  const response = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
  const request = data(lines, 'approval.requested').at(-1)!;
  await adapter.approve({ t: 'approve', approval_id: request.approval_id, decision: 'allow_once' });
  assert.deepEqual(await response, { behavior: 'allow', updatedInput: planInput, updatedPermissions: setMode('bypassPermissions') });
  await adapter.stop();
});

test('Claude a permission change while plan mode is being left applies before the next input', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send('first', false, true));
  await until(() => data(lines, 'turn.completed').length === 1);
  const release = fake.holdMode('default');
  await adapter.send(send('second'));
  await until(() => fake.modes.includes('default'));
  await adapter.setPermissionMode('autonomous');
  release();
  await until(() => fake.ordering.includes('push second'));
  assert.deepEqual(fake.ordering.filter(step => step.startsWith('mode') || step.startsWith('push')),
    ['mode default', 'mode bypassPermissions', 'push second']);
  await adapter.stop();
});

test('Claude Approve for me chosen while planning still waits for a model change that turns fast mode off', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask', fast: true }, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  await until(() => fake.inputs.length === 1);
  await adapter.setModel(change('claude-opus-5-5', { fast: false }));
  await adapter.setPermissionMode('auto');
  const response = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
  const request = data(lines, 'approval.requested').at(-1)!;
  await adapter.approve({ t: 'approve', approval_id: request.approval_id, decision: 'allow_once' });
  // Fast mode is still on: the plan starts in the mode in force, and auto waits for the change.
  assert.deepEqual(await response, { behavior: 'allow', updatedInput: planInput, updatedPermissions: setMode('default') });
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.send(send('second'));
  await until(() => fake.ordering.includes('push second'));
  // The change without effort also returns the effort to the model's default (OS5b-1 D5).
  assert.deepEqual(fake.ordering.filter(step => step !== 'input' && step !== 'init'),
    ['setModel', 'flags', 'flags', 'mode auto', 'push second']);
  await adapter.stop();
});

test('Claude a cancelled plan approval is not presented as the person asking for changes', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  const controller = new AbortController();
  const response = fake.params.options!.canUseTool!('ExitPlanMode', planInput, { ...planTool, signal: controller.signal });
  controller.abort();
  assert.deepEqual(await response, { behavior: 'deny', message: 'Approval cancelled' });
  await adapter.stop();
});

test('Claude ExitPlanMode raises a plan card even on an autonomous thread; allow switches to the thread mode', async () => {
  for (const [mode, sdk] of [['autonomous', 'bypassPermissions'], ['ask', 'default'], ['auto', 'auto']] as const) {
    const fake = fakeClaude();
    const lines: DriverLine[] = [];
    const adapter = createClaudeAdapter({ ...start, permission_mode: mode }, line => lines.push(line), fake.query);
    await adapter.send(send('plan it', false, true));
    const response = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
    const request = data(lines, 'approval.requested').at(-1)!;
    assert.equal(request.kind, 'plan');
    assert.equal(request.call_id, 'exit-plan');
    assert.deepEqual(request.details, { plan_md: planInput.plan });
    await adapter.approve({ t: 'approve', approval_id: request.approval_id, decision: 'allow_once' });
    assert.deepEqual(await response, { behavior: 'allow', updatedInput: planInput, updatedPermissions: setMode(sdk) });
    assert.deepEqual(data(lines, 'approval.resolved'), [{ approval_id: request.approval_id, decision: 'allow_once' }]);
    // The plan approval is not a thread-wide grant, and planning is over: other tools follow the mode again.
    const other = fake.params.options!.canUseTool!('Write', { file_path: 'x' }, tool);
    if (mode === 'autonomous') assert.equal((await other)?.behavior, 'allow');
    else {
      await until(() => data(lines, 'approval.requested').length === 2);
      assert.equal(data(lines, 'approval.requested')[1]!.kind, 'tool');
      await adapter.approve({ t: 'approve', approval_id: data(lines, 'approval.requested')[1]!.approval_id, decision: 'deny' });
      await other;
    }
    await adapter.stop();
  }
});

test('Claude allow_thread on a plan does not add ExitPlanMode to the allowed tools', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  const first = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
  await adapter.approve({ t: 'approve', approval_id: data(lines, 'approval.requested')[0]!.approval_id, decision: 'allow_thread' });
  assert.equal((await first)?.behavior, 'allow');
  const second = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
  assert.equal(data(lines, 'approval.requested').length, 2);
  await adapter.approve({ t: 'approve', approval_id: data(lines, 'approval.requested')[1]!.approval_id, decision: 'deny' });
  await second;
  await adapter.stop();
});

test('Claude keep planning denies with the note and stays in plan mode; a second plan is another card', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  const canUseTool = fake.params.options!.canUseTool!;
  const first = canUseTool('ExitPlanMode', planInput, planTool);
  await adapter.approve({ t: 'approve', approval_id: data(lines, 'approval.requested')[0]!.approval_id,
    decision: 'deny', message: 'Split step one' });
  const denied = await first;
  assert.equal(denied?.behavior, 'deny');
  assert.match((denied as { message: string } | null)!.message, /Split step one/);
  assert.deepEqual(fake.modes, []);
  const again = canUseTool('ExitPlanMode', planInput, planTool);
  assert.equal(data(lines, 'approval.requested').length, 2);
  assert.equal(data(lines, 'approval.requested')[1]!.kind, 'plan');
  await adapter.approve({ t: 'approve', approval_id: data(lines, 'approval.requested')[1]!.approval_id, decision: 'deny' });
  assert.equal((await again)?.behavior, 'deny');
  await adapter.stop();
});

test('Claude while planning another tool is denied even on an autonomous thread; AskUserQuestion keeps its rules', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  const canUseTool = fake.params.options!.canUseTool!;
  const write = await canUseTool('Write', { file_path: 'src/x.ts' }, tool);
  assert.equal(write?.behavior, 'deny');
  assert.match((write as { message: string } | null)!.message, /plan/i);
  assert.deepEqual(await canUseTool('AskUserQuestion', { questions: [] }, tool), { behavior: 'allow', updatedInput: { questions: [] } });
  assert.deepEqual(data(lines, 'approval.requested'), []);
  await adapter.stop();
});

test('Claude a message while a plan approval is pending is the keep planning note and starts no turn', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  const response = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
  const request = data(lines, 'approval.requested')[0]!;
  const turns = data(lines, 'turn.started').length;
  await adapter.send(send('Use fewer steps'));
  const denied = await response;
  assert.equal(denied?.behavior, 'deny');
  assert.match((denied as { message: string } | null)!.message, /Use fewer steps/);
  assert.deepEqual(data(lines, 'approval.resolved'), [{ approval_id: request.approval_id, decision: 'deny', message: 'Use fewer steps' }]);
  assert.equal(data(lines, 'turn.started').length, turns);
  assert.ok(!fake.ordering.some(entry => entry.startsWith('push')));
  await adapter.stop();
});

test('Claude a message with files while a plan approval is pending gives the agent their paths with the note', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  const response = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
  const request = data(lines, 'approval.requested')[0]!;
  await adapter.send({ ...send('Follow this spec'),
    attachments: [{ name: 'spec.pdf', file_id: 'f-1', path: '/data/workspace/.wrapt/uploads/f-1/spec.pdf' }, { name: 'T-205' }] });
  const denied = (await response) as { behavior: string; message: string };
  assert.equal(denied.behavior, 'deny');
  assert.match(denied.message, /Follow this spec/);
  assert.match(denied.message, /Attached files:\n- \/data\/workspace\/\.wrapt\/uploads\/f-1\/spec\.pdf$/);
  // The person's note stays their text: the paths are for the agent.
  assert.deepEqual(data(lines, 'approval.resolved'), [{ approval_id: request.approval_id, decision: 'deny', message: 'Follow this spec' }]);
  await adapter.stop();
});

test('Claude set_permission_mode while planning does not call the SDK; the approval switches to the new mode', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  await adapter.setPermissionMode('ask');
  assert.deepEqual(fake.modes, []);
  const response = fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
  await adapter.approve({ t: 'approve', approval_id: data(lines, 'approval.requested')[0]!.approval_id, decision: 'allow_once' });
  assert.deepEqual(await response, { behavior: 'allow', updatedInput: planInput, updatedPermissions: setMode('default') });
  await adapter.stop();
});

test('Claude a send without plan after an unapproved plan turn switches back to the thread mode first', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, permission_mode: 'ask' }, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.send(send('never mind'));
  await until(() => fake.ordering.includes('push never mind'));
  assert.deepEqual(fake.modes, ['default']);
  assert.deepEqual(fake.ordering.slice(-2), ['mode default', 'push never mind']);
  await adapter.stop();
});

test('Claude a refused plan switch fails the turn with a note and never runs it in the thread mode', async () => {
  const result = (await fixture<SDKMessage>('claude/stream.jsonl')).at(-1)!;
  const fake = fakeClaude([result]);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  fake.failModeWith(new Error('no plan mode'));
  await adapter.send(send('second', false, true));
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(data(lines, 'system').map(item => item.code), ['plan.refused']);
  assert.equal(data(lines, 'turn.completed')[1]!.status, 'failed');
  assert.ok(!fake.ordering.includes('push second'));
  await adapter.stop();
});

test('Claude ExitPlanMode outside a plan turn: autonomous allows, ask and auto raise a plan card', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send());
  assert.equal((await fake.params.options!.canUseTool!('ExitPlanMode', planInput, planTool))?.behavior, 'allow');
  assert.deepEqual(data(lines, 'approval.requested'), []);
  await adapter.stop();
  for (const mode of ['ask', 'auto'] as const) {
    const other = fakeClaude();
    const otherLines: DriverLine[] = [];
    const ask = createClaudeAdapter({ ...start, permission_mode: mode }, line => otherLines.push(line), other.query);
    await ask.send(send());
    const response = other.params.options!.canUseTool!('ExitPlanMode', planInput, planTool);
    assert.equal(data(otherLines, 'approval.requested')[0]!.kind, 'plan');
    await ask.approve({ t: 'approve', approval_id: data(otherLines, 'approval.requested')[0]!.approval_id, decision: 'deny' });
    await response;
    await ask.stop();
  }
});

test('Claude an unattended adapter refuses a plan send and runs nothing', async () => {
  const fake = fakeClaude();
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter({ ...start, unattended: true }, line => lines.push(line), fake.query);
  await adapter.send(send('plan it', false, true));
  assert.deepEqual(lines, [{ t: 'error', code: 'unsupported', message: 'A loop run does not plan' }]);
  assert.throws(() => fake.params);
  await adapter.stop();
});

const PNG_BYTES = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2]);

async function files(): Promise<{ dir: string; png: string; pdf: string; big: string; fake: string }> {
  const { mkdtemp, writeFile } = await import('node:fs/promises');
  const { tmpdir } = await import('node:os');
  const dir = await mkdtemp(`${tmpdir()}/wrapt-attachments-`);
  const png = `${dir}/shot.PNG`, pdf = `${dir}/plan.pdf`, big = `${dir}/big.jpg`, fake = `${dir}/fake.png`;
  await writeFile(png, PNG_BYTES);
  // A file named like an image whose bytes are not one: listed, never sent as an image.
  await writeFile(fake, 'not an image');
  await writeFile(pdf, 'fictional pdf');
  await writeFile(big, Buffer.alloc(3_932_161));
  return { dir, png, pdf, big, fake };
}

test('Claude lists attached file paths in the prompt and sends images as base64 image blocks', async () => {
  const { dir, png, pdf, big, fake: misnamed } = await files();
  const { rm } = await import('node:fs/promises');
  try {
    const fake = fakeClaude(await fixture<SDKMessage>('claude/stream.jsonl'));
    const adapter = createClaudeAdapter(start, () => {}, fake.query);
    await adapter.send({ ...send('Look'), attachments: [
      { name: 'shot.PNG', file_id: 'f1', path: png }, { name: 'plan.pdf', file_id: 'f2', path: pdf },
      { name: 'big.jpg', file_id: 'f3', path: big }, { name: 'fake.png', file_id: 'f4', path: misnamed },
      { name: 'T-205' }] });
    await until(() => fake.inputs.length === 1);
    assert.deepEqual(fake.inputs[0]?.message.content, [
      { type: 'text', text: `Look\n\nAttached files:\n- ${png}\n- ${pdf}\n- ${big}\n- ${misnamed}` },
      { type: 'image', source: { type: 'base64', media_type: 'image/png', data: PNG_BYTES.toString('base64') } },
    ]);
    await adapter.stop();
  } finally { await rm(dir, { recursive: true }); }
});

test('Claude sends images up to a total per message and lists the rest by path (review)', async () => {
  const { mkdtemp, writeFile, rm } = await import('node:fs/promises');
  const { tmpdir } = await import('node:os');
  const dir = await mkdtemp(`${tmpdir()}/wrapt-attachments-`);
  try {
    // Six images of 3 MB: one message of all of them would pass the API's request limit.
    const shot = Buffer.concat([PNG_BYTES, Buffer.alloc(3_000_000 - PNG_BYTES.length)]);
    const paths = await Promise.all([1, 2, 3, 4, 5, 6].map(async n => {
      const path = `${dir}/shot-${n}.png`;
      await writeFile(path, shot);
      return path;
    }));
    const fake = fakeClaude(await fixture<SDKMessage>('claude/stream.jsonl'));
    const adapter = createClaudeAdapter(start, () => {}, fake.query);
    await adapter.send({ ...send('Look'), attachments: paths.map((path, i) => ({ name: `shot-${i + 1}.png`, file_id: `f${i}`, path })) });
    await until(() => fake.inputs.length === 1);
    const content = fake.inputs[0]?.message.content as { type: string; text?: string }[];
    assert.equal(content[0]?.text, `Look\n\nAttached files:\n${paths.map(p => `- ${p}`).join('\n')}`);
    assert.equal(content.filter(block => block.type === 'image').length, 5);
    await adapter.stop();
  } finally { await rm(dir, { recursive: true }); }
});

test('Claude keeps the plain string without file attachments, and never lists refs', async () => {
  const fake = fakeClaude(await fixture<SDKMessage>('claude/stream.jsonl'));
  const adapter = createClaudeAdapter(start, () => {}, fake.query);
  await adapter.send({ ...send('Plain'), attachments: [{ name: 'T-205' }, { name: 'N-7' }] });
  await until(() => fake.inputs.length === 1);
  assert.equal(fake.inputs[0]?.message.content, 'Plain');
  await adapter.stop();
});

// TC10, ADR-0052 amendment 2026-12-05: context.report carries the last main-loop call's input side.
const sdk = (value: unknown) => value as SDKMessage;
const call = (input: number, read = 0, write = 0, extra: Record<string, unknown> = {}, model = 'fictional-main') => sdk({
  type: 'assistant', uuid: '00000000-0000-4000-8000-000000000010', session_id: start.session,
  parent_tool_use_id: null,
  message: { id: `call-${input}-${read}-${write}`, type: 'message', role: 'assistant', model,
    content: [{ type: 'text', text: 'ok' }], stop_reason: null, stop_sequence: null,
    usage: { input_tokens: input, output_tokens: 5000, cache_read_input_tokens: read, cache_creation_input_tokens: write } },
  ...extra,
});
const boundary = (post_tokens?: number) => sdk({
  type: 'system', subtype: 'compact_boundary', uuid: '00000000-0000-4000-8000-000000000010', session_id: start.session,
  compact_metadata: { trigger: 'auto', pre_tokens: 190000, ...(post_tokens === undefined ? {} : { post_tokens }) },
});
const finish = (modelUsage: Record<string, unknown> = { 'fictional-main': { inputTokens: 1, cacheReadInputTokens: 0,
  cacheCreationInputTokens: 0, outputTokens: 1, webSearchRequests: 0, costUSD: 0, contextWindow: 200000, maxOutputTokens: 10000 } }) => sdk({
  type: 'result', subtype: 'success', uuid: '00000000-0000-4000-8000-000000000010', session_id: start.session,
  duration_ms: 1, duration_api_ms: 1, is_error: false, num_turns: 1, stop_reason: 'end_turn', total_cost_usd: 0,
  usage: {}, modelUsage, permission_denials: [], result: 'ok',
});

async function reports(messages: SDKMessage[]): Promise<{ lines: DriverLine[] }> {
  const fake = fakeClaude(messages);
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), fake.query);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.stop();
  return { lines };
}

test('Claude reports the last main-loop call as the context, not a sum and not a subagent call', async () => {
  const { lines } = await reports([call(1000, 500, 100), call(2000, 3000, 400),
    call(900000, 0, 0, { parent_tool_use_id: 'toolu_sub' }), finish()]);
  assert.deepEqual(data(lines, 'context.report'), [{ used: 5400, window: 200000 }]);
  assert.equal(data(lines, 'usage').length, 1);
  const kinds = lines.flatMap(line => line.t === 'event' ? [line.event.kind] : []);
  assert.deepEqual(kinds.slice(-3), ['usage', 'context.report', 'turn.completed']);
  const report = lines.find(line => line.t === 'event' && line.event.kind === 'context.report');
  assert.ok(report && report.t === 'event' && report.event.turn !== null);
});

test('Claude context falls after a compaction and ignores synthetic or errored frames', async () => {
  const synthetic = call(7, 0, 0, {}, '<synthetic>');
  const errored = call(8, 0, 0, { error: 'rate_limit' });
  const withError = sdk({ ...errored, error: 'rate_limit' });
  assert.deepEqual(data((await reports([call(150000, 20000, 0), boundary(30000), call(2000, 30000, 0), finish()])).lines, 'context.report'),
    [{ used: 32000, window: 200000 }]);
  assert.deepEqual(data((await reports([call(150000, 20000, 0), boundary(30000), finish()])).lines, 'context.report'),
    [{ used: 30000, window: 200000 }]);
  assert.deepEqual(data((await reports([call(150000, 20000, 0), boundary(), finish()])).lines, 'context.report'), []);
  assert.deepEqual(data((await reports([call(100, 0, 0), synthetic, withError, finish()])).lines, 'context.report'),
    [{ used: 100, window: 200000 }]);
});

test('Claude context report has no window when the result does not know the model', async () => {
  const zero = { 'fictional-main': { inputTokens: 1, cacheReadInputTokens: 0, cacheCreationInputTokens: 0, outputTokens: 1,
    webSearchRequests: 0, costUSD: 0, contextWindow: 0, maxOutputTokens: 10000 } };
  assert.deepEqual(data((await reports([call(100), finish({})])).lines, 'context.report'), [{ used: 100 }]);
  assert.deepEqual(data((await reports([call(100), finish(zero)])).lines, 'context.report'), [{ used: 100 }]);
});

test('Claude context report takes the first positive window, the reply model\'s or else the model in force', async () => {
  const usage = (contextWindow: number) => ({ inputTokens: 1, cacheReadInputTokens: 0, cacheCreationInputTokens: 0,
    outputTokens: 1, webSearchRequests: 0, costUSD: 0, contextWindow, maxOutputTokens: 10000 });
  assert.deepEqual(data((await reports([call(100), finish({ 'fictional-main': usage(0), [start.model]: usage(1000000) })])).lines,
    'context.report'), [{ used: 100, window: 1000000 }]);
});

test('Claude ignores a subagent message without a parent tool use when it carries an agent id', async () => {
  // A resumed subagent keeps its agent_id (SDK 0.3.304: "Absent on main-thread messages").
  assert.deepEqual(data((await reports([call(100), call(900000, 0, 0, { agent_id: 'a1' }), finish()])).lines,
    'context.report'), [{ used: 100, window: 200000 }]);
});

test('Claude emits no context report for a turn without a main-loop call and does not repeat an earlier figure', async () => {
  const lines: DriverLine[] = [];
  const adapter = createClaudeAdapter(start, line => lines.push(line), params => {
    const input = (params.prompt as AsyncIterable<SDKMessage>)[Symbol.asyncIterator]();
    return {
      async *[Symbol.asyncIterator]() {
        await input.next();
        yield call(100, 50, 0);
        yield finish();
        await input.next();
        yield finish();
      },
      async interrupt() {}, async setPermissionMode() {}, async setModel() {}, async applyFlagSettings() {}, close() {},
    };
  });
  await adapter.send(send('one'));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.send(send('two'));
  await until(() => data(lines, 'turn.completed').length === 2);
  assert.deepEqual(data(lines, 'context.report'), [{ used: 150, window: 200000 }]);
  await adapter.stop();
  assert.deepEqual(data((await reports([call(5, 0, 0, { parent_tool_use_id: 'toolu_sub' }), finish()])).lines, 'context.report'), []);
});
