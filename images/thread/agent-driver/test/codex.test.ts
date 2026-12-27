import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ThreadEvent } from '@openai/codex-sdk';
import { createCodexAdapter } from '../src/codex.ts';
import type { DriverLine } from '../src/protocol.ts';
import { assertGolden, data, fakeCodex, fixture, send, start, until } from './support.test.ts';

test('Codex fixture maps session, all item types, incremental text/output, files, plans, errors and usage', async () => {
  const fake = fakeCodex(await fixture<ThreadEvent>('codex/stream.jsonl'));
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(lines.filter(line => line.t === 'session'), [{ t: 'session', session_id: '00000000-0000-4000-8000-000000000002' }]);
  assert.deepEqual(data(lines, 'system'), [
    { code: 'session.started', session_id: '00000000-0000-4000-8000-000000000002', text: 'Codex session started' },
    { code: 'agent.error', text: 'Fictional warning' },
  ]);
  assert.deepEqual(data(lines, 'message.agent.delta').map(item => item.text), ['Hel', 'lo']);
  assert.deepEqual(data(lines, 'message.agent'), [{ msg_id: 'agent-1', text: 'Hello' }]);
  assert.deepEqual(data(lines, 'reasoning'), [{ summary: 'A safe summary' }]);
  assert.deepEqual(data(lines, 'tool.started').map(item => item.family), ['shell', 'mcp', 'web']);
  assert.equal(data(lines, 'tool.started')[1]?.module, 'meetings');
  assert.deepEqual(data(lines, 'tool.output.delta').map(item => item.chunk), ['one\n', 'two\n']);
  assert.equal(data(lines, 'tool.completed')[0]?.output, 'one\ntwo\n');
  assert.equal(data(lines, 'tool.completed')[0]?.exit_code, 0);
  assert.deepEqual(data(lines, 'file.changed').map(item => [item.path, item.change]), [
    ['new.ts', 'created'], ['old.ts', 'deleted'], ['existing.ts', 'modified'],
  ]);
  assert.deepEqual(data(lines, 'plan.updated'), [{ items: [
    { text: 'Complete', status: 'completed' }, { text: 'Next', status: 'pending' },
  ] }]);
  assert.deepEqual(data(lines, 'usage'), [{ model: 'fictional-model', input: 12, cache_read: 4, cache_write: 2, output: 8 }]);
  assert.deepEqual(data(lines, 'turn.started'), [{}]);
  assert.deepEqual(data(lines, 'message.user'), []); // the core stored it when it was posted
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'done' }]);
  assert.ok(lines.every(line => line.t !== 'event' || !Object.hasOwn(line.event, 'parent'))); // Codex sets no parent
  await adapter.stop();
  await assertGolden('codex', lines);
});

test('Codex uses autonomous options without webSearchMode, even with extra unknown fields', async () => {
  for (const restricted of [false, true]) {
    const fake = fakeCodex([{ type: 'turn.completed', usage: { input_tokens: 0, cached_input_tokens: 0, cache_write_input_tokens: 0, output_tokens: 0, reasoning_output_tokens: 0 } }]);
    const command = { ...start, agent: 'codex' as const, restricted };
    const adapter = createCodexAdapter(command, () => {}, fake.factory);
    await adapter.send(send());
    assert.equal(fake.options?.codexPathOverride, '/usr/local/bin/codex');
    assert.equal(fake.options?.env, process.env);
    // The workspace is the project root: a repository above it (a person's home kept in git) never is.
    assert.deepEqual(fake.options?.config, { project_root_markers: [] });
    assert.deepEqual(fake.started, [{ workingDirectory: start.cwd, skipGitRepoCheck: true,
      model: start.model, sandboxMode: 'danger-full-access', approvalPolicy: 'never',
    }]);
    assert.equal(Object.hasOwn(fake.started[0]!, 'webSearchMode'), false);
    await adapter.stop();
  }
});

test('Codex resume uses resumeThread with the given session and options', async () => {
  const fake = fakeCodex();
  const adapter = createCodexAdapter({ ...start, agent: 'codex', resume: true }, () => {}, fake.factory);
  assert.equal(fake.started.length, 0);
  assert.equal(fake.resumed.length, 1);
  assert.equal((fake.resumed[0] as unknown[])[0], start.session);
  await adapter.stop();
});

for (const message of ['Fictional failure', 'USAGE LIMIT reached', 'Rate Limit exceeded']) {
  test(`Codex failed turn: ${message}`, async () => {
    const fake = fakeCodex([{ type: 'turn.started' }, { type: 'turn.failed', error: { message } }]);
    const lines: DriverLine[] = [];
    const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
    await adapter.send(send());
    await until(() => data(lines, 'turn.completed').length > 0);
    assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'failed', error: message }]);
    assert.equal(lines.filter(line => line.t === 'limit').length, message === 'Fictional failure' ? 0 : 1);
    await adapter.stop();
  });
}

for (const failure of ['turn.failed', 'iterator throws', 'iterator ends'] as const) {
  test(`Codex remains usable after ${failure}`, async () => {
    const error = failure === 'iterator ends' ? 'Codex stream ended before turn completed' : 'Fictional failure';
    const fake = fakeCodex(failure === 'turn.failed' ? [{ type: 'turn.failed', error: { message: error } }] : [],
      false, failure === 'iterator throws' ? new Error(error) : undefined);
    const lines: DriverLine[] = [];
    const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
    try {
      await adapter.send(send('first'));
      await until(() => data(lines, 'turn.completed').length === 1);
      await adapter.send(send('later'));
      await until(() => data(lines, 'turn.completed').length === 2);
      assert.deepEqual(fake.runs.map(run => run.text), ['first', 'later']);
      assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'failed', error }, { status: 'failed', error }]);
      assert.deepEqual(lines.filter(line => line.t === 'error'), []);
    } finally { await adapter.stop(); }
  });
}

test('Codex interrupt aborts this turn; stop suppresses further output and is idempotent', async () => {
  const fake = fakeCodex([{ type: 'turn.started' }], true);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send());
  await until(() => fake.runs.length === 1);
  await adapter.interrupt();
  assert.equal(fake.runs[0]?.signal?.aborted, true);
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(data(lines, 'turn.completed'), [{ status: 'interrupted' }]);
  await adapter.stop();
  await adapter.stop();
  assert.equal(lines.filter(line => line.t === 'stopped').length, 1);
});

test('Codex queues sends and gives each turn its own abort signal', async () => {
  const fake = fakeCodex([{ type: 'turn.started' }], true);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send('first'));
  await until(() => fake.runs.length === 1);
  await adapter.send(send('second'));
  assert.equal(fake.runs.length, 1);
  await adapter.interrupt();
  await until(() => fake.runs.length === 2);
  assert.notEqual(fake.runs[0]?.signal, fake.runs[1]?.signal);
  assert.equal(fake.runs[1]?.signal?.aborted, false);
  await adapter.stop();
  assert.equal(fake.runs[1]?.signal?.aborted, true);
});

test('Codex ask mode and approvals return unsupported; autonomous changes do nothing', async () => {
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fakeCodex().factory);
  await adapter.setPermissionMode('ask');
  await adapter.approve({ t: 'approve', approval_id: 'fictional', decision: 'allow_once' });
  await adapter.setPermissionMode('autonomous');
  assert.deepEqual(lines, [
    { t: 'error', code: 'unsupported', message: 'Codex runs autonomous only' },
    { t: 'error', code: 'unsupported', message: 'Codex does not support approvals' },
  ]);
  await adapter.stop();
});

test('Codex failed patches emit no file.changed, failed tools carry error status', async () => {
  const fake = fakeCodex([
    { type: 'item.completed', item: { type: 'file_change', id: 'file', changes: [{ path: 'never.ts', kind: 'add' }], status: 'failed' } },
    { type: 'item.completed', item: { type: 'command_execution', id: 'shell', command: 'false', aggregated_output: 'failure', exit_code: 1, status: 'failed' } },
    { type: 'item.completed', item: { type: 'mcp_tool_call', id: 'mcp', server: 'external', tool: 'find', arguments: {}, error: { message: 'No results' }, status: 'failed' } },
    { type: 'turn.failed', error: { message: 'Failure' } },
  ]);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length > 0);
  assert.deepEqual(data(lines, 'file.changed'), []);
  assert.deepEqual(data(lines, 'tool.completed').map(item => item.status), ['error', 'error']);
  await adapter.stop();
});

test('Codex rejects an initial ask mode without starting an autonomous turn', async () => {
  const fake = fakeCodex();
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex', permission_mode: 'ask' }, line => lines.push(line), fake.factory);
  await adapter.send(send());
  assert.equal(fake.runs.length, 0);
  assert.ok(lines.some(line => line.t === 'error' && line.code === 'unsupported'));
  assert.deepEqual(data(lines, 'turn.started'), []);
  await adapter.stop();
});

test('Codex accepts unattended and behaves as before', async () => {
  const fake = fakeCodex([{ type: 'turn.completed', usage: { input_tokens: 0, cached_input_tokens: 0, cache_write_input_tokens: 0, output_tokens: 0, reasoning_output_tokens: 0 } }]);
  const adapter = createCodexAdapter({ ...start, agent: 'codex', unattended: true }, () => {}, fake.factory);
  await adapter.send(send());
  assert.deepEqual(fake.started, [{ workingDirectory: start.cwd, skipGitRepoCheck: true,
    model: start.model, sandboxMode: 'danger-full-access', approvalPolicy: 'never' }]);
  await adapter.stop();
});

test('Codex runs the executable WRAPT_CODEX_BINARY names (host runner), else the image path', () => {
  const before = process.env.WRAPT_CODEX_BINARY;
  try {
    process.env.WRAPT_CODEX_BINARY = '/opt/fictional/bin/codex';
    const fake = fakeCodex([]);
    createCodexAdapter({ ...start, agent: 'codex' }, () => {}, fake.factory);
    assert.equal(fake.options?.codexPathOverride, '/opt/fictional/bin/codex');
  } finally {
    if (before === undefined) delete process.env.WRAPT_CODEX_BINARY;
    else process.env.WRAPT_CODEX_BINARY = before;
  }
});

const completed = { type: 'turn.completed' as const,
  usage: { input_tokens: 0, cached_input_tokens: 0, cache_write_input_tokens: 0, output_tokens: 0, reasoning_output_tokens: 0 } };
const SESSION = '00000000-0000-4000-8000-000000000002';

test('Codex start options carry modelReasoningEffort', async () => {
  const fake = fakeCodex([completed]);
  const adapter = createCodexAdapter({ ...start, agent: 'codex', effort: 'high' }, () => {}, fake.factory);
  await adapter.send(send());
  assert.deepEqual(fake.started, [{ workingDirectory: start.cwd, skipGitRepoCheck: true, model: start.model,
    sandboxMode: 'danger-full-access', approvalPolicy: 'never', modelReasoningEffort: 'high' }]);
  await adapter.stop();
});

test('Codex set_model before any turn changes the first thread options', async () => {
  const fake = fakeCodex([completed]);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.setModel({ t: 'set_model', model: 'gpt-6-astra', effort: 'xhigh' });
  await adapter.send(send());
  assert.equal((fake.started[0] as { model: string }).model, 'gpt-6-astra');
  assert.equal((fake.started[0] as { modelReasoningEffort: string }).modelReasoningEffort, 'xhigh');
  assert.deepEqual(fake.resumed, []);
  assert.deepEqual(data(lines, 'system').map(item => item.code), ['model.changed']);
  await adapter.stop();
});

test('Codex set_model while idle resumes the session with the new options before the next run', async () => {
  const fake = fakeCodex([{ type: 'thread.started', thread_id: SESSION }, completed]);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send('first'));
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.setModel({ t: 'set_model', model: 'gpt-6-astra', effort: 'low' });
  assert.deepEqual(fake.resumed, []);
  await adapter.send(send('second'));
  await until(() => fake.runs.length === 2);
  assert.deepEqual(fake.resumed, [[SESSION, { workingDirectory: start.cwd, skipGitRepoCheck: true, model: 'gpt-6-astra',
    sandboxMode: 'danger-full-access', approvalPolicy: 'never', modelReasoningEffort: 'low' }]]);
  assert.deepEqual(fake.calls, ['run', 'resume', 'run']);
  const note = data(lines, 'system').find(item => item.code === 'model.changed')!;
  assert.match(note.text, /From the next message: gpt-6-astra, effort low/);
  await until(() => data(lines, 'turn.completed').length === 2);
  // Usage goes to the model in force, not the start's.
  assert.deepEqual(data(lines, 'usage').map(item => item.model), [start.model, 'gpt-6-astra']);
  await adapter.stop();
});

test('Codex set_model without an effort goes back to the model default (OS5b-1)', async () => {
  const fake = fakeCodex([{ type: 'thread.started', thread_id: SESSION }, completed]);
  const adapter = createCodexAdapter({ ...start, agent: 'codex', effort: 'high' }, () => {}, fake.factory);
  await adapter.send(send('first'));
  await until(() => fake.runs.length === 1);
  // A later pending change without an effort replaces an earlier one: set_model carries the settings after the change.
  await adapter.setModel({ t: 'set_model', model: 'gpt-6-astra', effort: 'xhigh' });
  await adapter.setModel({ t: 'set_model', model: 'gpt-6-astra' });
  await adapter.send(send('second'));
  await until(() => fake.runs.length === 2);
  assert.deepEqual(fake.resumed, [[SESSION, { workingDirectory: start.cwd, skipGitRepoCheck: true, model: 'gpt-6-astra',
    sandboxMode: 'danger-full-access', approvalPolicy: 'never' }]]);
  await adapter.stop();
});

test('Codex set_model during a turn is deferred until the turn ends', async () => {
  const fake = fakeCodex([{ type: 'thread.started', thread_id: SESSION }], true);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send('first'));
  await until(() => fake.runs.length === 1);
  await adapter.setModel({ t: 'set_model', model: 'gpt-6-astra' });
  await adapter.send(send('second'));
  assert.deepEqual(fake.calls, ['run']);
  await adapter.interrupt();
  await until(() => fake.runs.length === 2);
  assert.deepEqual(fake.calls, ['run', 'resume', 'run']);
  assert.equal(((fake.resumed[0] as unknown[])[1] as { model: string }).model, 'gpt-6-astra');
  await adapter.stop();
});

test('Codex fast mode and auto are unsupported', async () => {
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fakeCodex().factory);
  await adapter.setModel({ t: 'set_model', model: 'gpt-6-astra', fast: true });
  await adapter.setPermissionMode('auto');
  assert.deepEqual(lines, [
    { t: 'error', code: 'unsupported', message: 'Codex has no fast mode' },
    { t: 'error', code: 'unsupported', message: 'Codex runs autonomous only' }]);
});

test('Codex lists attached file paths in the prompt and passes images as local_image input', async () => {
  const { mkdtemp, writeFile, rm } = await import('node:fs/promises');
  const { tmpdir } = await import('node:os');
  const dir = await mkdtemp(`${tmpdir()}/wrapt-attachments-`);
  const png = `${dir}/shot.png`, pdf = `${dir}/plan.pdf`, big = `${dir}/big.webp`;
  try {
    await writeFile(png, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2]));
    await writeFile(pdf, 'fictional pdf');
    await writeFile(big, Buffer.alloc(3_932_161));
    const fake = fakeCodex(await fixture<ThreadEvent>('codex/stream.jsonl'));
    const adapter = createCodexAdapter({ ...start, agent: 'codex' }, () => {}, fake.factory);
    await adapter.send({ ...send('Look'), attachments: [
      { name: 'shot.png', file_id: 'f1', path: png }, { name: 'plan.pdf', file_id: 'f2', path: pdf },
      { name: 'big.webp', file_id: 'f3', path: big }, { name: 'T-205' }] });
    await until(() => fake.runs.length === 1);
    assert.deepEqual(fake.runs[0]?.text, [
      { type: 'text', text: `Look\n\nAttached files:\n- ${png}\n- ${pdf}\n- ${big}` },
      { type: 'local_image', path: png },
    ]);
    await adapter.stop();
  } finally { await rm(dir, { recursive: true }); }
});

test('Codex sends only the text list for non-image files, and the plain string without files or with refs only', async () => {
  const fake = fakeCodex([{ type: 'turn.completed', usage: { input_tokens: 0, cached_input_tokens: 0, cache_write_input_tokens: 0, output_tokens: 0, reasoning_output_tokens: 0 } }]);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send({ ...send('Doc'), attachments: [{ name: 'plan.pdf', file_id: 'f2', path: '/data/workspace/.harness/uploads/f2/plan.pdf' }] });
  await until(() => data(lines, 'turn.completed').length === 1);
  await adapter.send({ ...send('Plain'), attachments: [{ name: 'T-205' }] });
  await until(() => fake.runs.length === 2);
  assert.deepEqual(fake.runs.map(run => run.text), [
    'Doc\n\nAttached files:\n- /data/workspace/.harness/uploads/f2/plan.pdf', 'Plain']);
  await adapter.stop();
});

test('Codex refuses a plan send and runs nothing', async () => {
  const fake = fakeCodex();
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send('fictional plan', false, true));
  assert.deepEqual(lines, [{ t: 'error', code: 'unsupported', message: 'Codex cannot plan first' }]);
  assert.deepEqual(fake.runs, []);
  await adapter.stop();
});

test('Codex reports usage but no context.report (TC10: the SDK has only per-turn totals and no window)', async () => {
  const fake = fakeCodex([{ type: 'turn.completed', usage: { input_tokens: 9, cached_input_tokens: 3, cache_write_input_tokens: 0, output_tokens: 4, reasoning_output_tokens: 0 } }]);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.equal(data(lines, 'usage').length, 1);
  assert.deepEqual(data(lines, 'context.report'), []);
  await adapter.stop();
});

// Every run after the first is `codex exec resume`, and each run reports `thread.started` again with
// the same id: the chat showed "Codex session started" under every message.
test('Codex notes its session once, though every resumed run reports it again', async () => {
  const fake = fakeCodex([{ type: 'thread.started', thread_id: SESSION }, completed]);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex' }, line => lines.push(line), fake.factory);
  for (const [i, text] of ['first', 'second', 'third'].entries()) {
    await adapter.send(send(text));
    await until(() => data(lines, 'turn.completed').length === i + 1);
  }
  assert.deepEqual(data(lines, 'system').filter(item => item.code === 'session.started'),
    [{ code: 'session.started', session_id: SESSION, text: 'Codex session started' }]);
  await adapter.stop();
});

test('Codex resumed after a restart does not note the session it was given', async () => {
  const fake = fakeCodex([{ type: 'thread.started', thread_id: start.session! }, completed]);
  const lines: DriverLine[] = [];
  const adapter = createCodexAdapter({ ...start, agent: 'codex', resume: true }, line => lines.push(line), fake.factory);
  await adapter.send(send());
  await until(() => data(lines, 'turn.completed').length === 1);
  assert.deepEqual(data(lines, 'system').filter(item => item.code === 'session.started'), []);
  await adapter.stop();
});
