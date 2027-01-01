// Local, dependency-free checks of the mock; never invokes an agent or a model service.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const here = fileURLToPath(new URL('.', import.meta.url));
async function withMock(run) {
  const child = spawn(process.execPath, [`${here}server.mjs`, '--port', '0', '--scenarios', `${here}scenarios`], { env: { PATH: process.env.PATH }, stdio: ['ignore', 'ignore', 'pipe'] });
  let stderr = '';
  child.stderr.on('data', b => { stderr += b; });
  const exited = once(child, 'exit');
  try {
    const deadline = Date.now() + 5000;
    while (!/mock listening on ([1-9]\d*)/.test(stderr)) {
      assert.equal(child.exitCode, null, stderr);
      assert.ok(Date.now() < deadline, `mock startup timed out: ${stderr}`);
      await new Promise(r => setTimeout(r, 20));
    }
    const base = `http://127.0.0.1:${/mock listening on (\d+)/.exec(stderr)[1]}`;
    const post = async (path, body, token) => {
      const res = await fetch(base + path, { method: 'POST', headers: { 'content-type': 'application/json', ...(token ? { authorization: `Bearer ${token}` } : {}) }, body: JSON.stringify(body) });
      assert.equal(res.status, 200, await res.clone().text());
      return res.json();
    };
    await run({ base, post });
  } finally {
    child.kill('SIGTERM');
    await exited;
  }
}

test('new driver scenarios and old scenarios both select offered tools', async () => withMock(async ({ post }) => {
  for (const [agent, path, tools] of [
    ['claude', '/v1/messages', [{ name: 'Bash' }]],
    ['codex', '/v1/responses', [{ type: 'function', name: 'shell_command' }]],
  ]) {
    for (const scenario of [`driver-${agent}`, `${agent}-basic`]) {
      const prompt = `[[scenario:${scenario}]] Run the task.`;
      const body = agent === 'claude' ? { messages: [{ role: 'user', content: prompt }], tools } : { input: [{ role: 'user', content: prompt }], tools };
      const answer = await post(path, body);
      assert.match(JSON.stringify(answer), /tool_use|function_call/);
      assert.doesNotMatch(JSON.stringify(answer), /scenario error/);
    }
  }
}));

test('switch answers depend on the request history, with a fresh random word', async () => withMock(async ({ post }) => {
  for (const agent of ['claude', 'codex']) {
    const word = `codeword-${crypto.randomUUID()}`;
    const marker = `[[scenario:switch-${agent}]]`;
    const previous = { role: 'user', content: `${marker} remember the code word ${word}` };
    const latest = { role: 'user', content: `${marker} what is the code word?` };
    const path = agent === 'claude' ? '/v1/messages' : '/v1/responses';
    const body = history => agent === 'claude' ? { messages: history } : { input: history };
    assert.ok(JSON.stringify(await post(path, body([previous, latest]))).includes(word));
    assert.ok(JSON.stringify(await post(path, body([latest]))).includes('NO-HISTORY'));
  }
}));

test('Codex TUI title request is recorded separately from the resumed conversation that carries history', async () => withMock(async ({ base, post }) => {
  const word = `codeword-${crypto.randomUUID()}`, marker = '[[scenario:switch-codex]]';
  const question = `${marker} what is the code word`;
  const main = { input: [
    { role: 'user', content: [{ type: 'input_text', text: `${marker} remember the code word ${word}` }] },
    { role: 'assistant', content: [{ type: 'output_text', text: word }] },
    { role: 'user', content: [{ type: 'input_text', text: question }] },
  ] };
  const title = { input: [{ role: 'user', content: `Generate a concise, single-line task title.\n\nUser prompt:\n${question}` }] };
  assert.ok(JSON.stringify(await post('/v1/responses', main)).includes(word));
  assert.ok(JSON.stringify(await post('/v1/responses', title)).includes('NO-HISTORY'));
  const records = (await (await fetch(base + '/_requests')).text()).trim().split('\n').map(JSON.parse);
  assert.deepEqual(records.map(r => r.scenario), ['switch-codex', 'switch-codex']);
  assert.deepEqual(records.map(r => r.body), [main, title]);
  assert.deepEqual(records.map(r => r.content_encoding), [null, null]);
  assert.ok(records.every(r => r.route === 'POST /v1/responses' && !r.body.previous_response_id));
}));

test('loopback forwarder keeps the 2026 MCP envelope on one accepted flow without fallback', async () => withMock(async ({ base }) => {
  const { startForwarder } = await import('../driver/mcp-forwarder.mjs');
  const forwarder = await startForwarder({ port: 0, envFile: null, upstream: `${base}/mcp`, token: 'fictional-forwarder' });
  try {
    for (const [id, method] of ['server/discover', 'tools/list', 'tools/call'].entries()) {
      const params = { _meta: { 'io.modelcontextprotocol/protocolVersion': '2026-07-28' },
        ...(method === 'tools/call' ? { name: 'wrapt_whoami', arguments: {} } : {}) };
      const response = await fetch(forwarder.url, { method: 'POST', headers: {
        'content-type': 'application/json', accept: 'application/json, text/event-stream',
        'MCP-Protocol-Version': '2026-07-28', 'Mcp-Method': method,
        ...(method === 'tools/call' ? { 'Mcp-Name': 'wrapt_whoami' } : {}),
      }, body: JSON.stringify({ jsonrpc: '2.0', id, method, params }) });
      assert.equal(response.status, 200, await response.clone().text());
      assert.ok((await response.json()).result);
    }
    const records = (await (await fetch(base + '/_requests')).text()).trim().split('\n').map(JSON.parse);
    assert.equal(records.length, 3);
    assert.deepEqual([...new Set(records.map(r => r.flow))], ['2026-07-28']);
    assert.ok(records.every(r => !r.rejected && r.authorization_test_token === 'fictional-forwarder'));
  } finally { await forwarder.close(); }
}));

test('latest scenario marker resets tool-result counting for a new driver turn', async () => withMock(async ({ post }) => {
  const answer = await post('/v1/messages', { tools: [{ name: 'Bash' }], messages: [
    { role: 'user', content: '[[scenario:driver-claude]] Run the task.' },
    { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'old', content: 'done' }] },
    { role: 'user', content: '[[scenario:driver-claude-approval]] Run the approvals.' },
  ] });
  assert.match(JSON.stringify(answer), /driver-allowed/);
}));

test('rotation scenarios call Wrapt in each turn with the previous turn retained in history', async () => withMock(async ({ post }) => {
  for (const agent of ['claude', 'codex']) {
    const marker = `[[scenario:rotate-${agent}]]`;
    const history = [];
    for (const turn of [1, 2]) {
      history.push({ role: 'user', content: `${marker} identity turn ${turn}` });
      const claude = agent === 'claude';
      const tools = claude ? [{ name: 'mcp__plugin_wrapt_wrapt__wrapt_whoami' }]
        : [{ type: 'namespace', name: 'mcp__wrapt', tools: [{ type: 'function', name: 'wrapt_whoami' }] }];
      const body = () => claude ? { messages: history, tools } : { input: history, tools };
      const path = claude ? '/v1/messages' : '/v1/responses';
      const answer = await post(path, body());
      assert.match(JSON.stringify(answer), /wrapt_whoami/);
      assert.doesNotMatch(JSON.stringify(answer), /scenario error/);
      if (claude) {
        history.push({ role: 'assistant', content: answer.content },
          { role: 'user', content: [{ type: 'tool_result', tool_use_id: answer.content[0].id, content: 'fictional Wrapt result' }] });
      } else {
        history.push(...answer.output, { type: 'function_call_output', call_id: answer.output[0].call_id, output: 'fictional Wrapt result' });
      }
      const finished = await post(path, body());
      assert.match(JSON.stringify(finished), new RegExp(`rotate-${agent} finished`));
    }
  }
}));

test('only fictional bearer values are recorded; TUI probes get empty JSON success', async () => withMock(async ({ base, post }) => {
  for (const token of ['fictional-acme-token', 'not-a-test-credential']) await post('/unknown-tui-startup', {}, token);
  assert.deepEqual(await (await fetch(base + '/unknown-tui-startup')).json(), {});
  const records = (await (await fetch(base + '/_requests')).text()).trim().split('\n').map(JSON.parse);
  assert.deepEqual(records.map(r => r.authorization_test_token), ['fictional-acme-token', null, null]);
  assert.ok(records.every(r => r.rejected === false));
  assert.ok(!JSON.stringify(records).includes('not-a-test-credential'));
}));

test('Codex edit scenario supports both freeform and JSON apply_patch tools', async () => withMock(async ({ post }) => {
  for (const type of ['custom', 'function']) {
    const answer = await post('/v1/responses', {
      tools: [{ type, name: 'apply_patch' }],
      input: [{ role: 'user', content: '[[scenario:driver-codex]] Run the task.' }, { type: 'function_call_output', call_id: 'shell', output: 'done' }],
    });
    const call = answer.output.find(i => i.type === (type === 'custom' ? 'custom_tool_call' : 'function_call'));
    assert.ok(call, JSON.stringify(answer));
    const patch = type === 'custom' ? call.input : JSON.parse(call.arguments).input;
    assert.match(patch, /^\*\*\* Begin Patch\n/);
  }
}));

test('Codex driver completes shell, custom patch, qualified MCP and plan with real output item shapes', async () => withMock(async ({ base, post }) => {
  const tools = [
    { type: 'namespace', name: 'functions', tools: [
      { type: 'function', name: 'exec_command' }, { type: 'custom', name: 'apply_patch' },
      { type: 'function', name: 'update_plan' },
    ] },
    { type: 'namespace', name: 'mcp__wrapt', tools: [{ type: 'function', name: 'wrapt_whoami' }] },
  ];
  const input = [{ role: 'user', content: '[[scenario:driver-codex]] Run the driver task.' }];
  for (const [step, name, type, namespace] of [
    [0, 'exec_command', 'function_call', 'functions'], [1, 'apply_patch', 'custom_tool_call', 'functions'],
    [2, 'wrapt_whoami', 'function_call', 'mcp__wrapt'], [3, 'update_plan', 'function_call', 'functions'],
  ]) {
    const response = await fetch(base + '/v1/responses', { method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ tools, input, stream: true }) });
    const stream = await response.text();
    const events = stream.split('\n').filter(line => line.startsWith('data: ')).map(line => JSON.parse(line.slice(6)));
    const call = events.find(event => event.type === 'response.output_item.done' && event.item.name === name)?.item;
    const evidence = JSON.stringify({ step, tools, events });
    assert.ok(call, evidence);
    assert.equal(call.type, type, evidence);
    assert.equal(call.namespace, namespace, evidence);
    if (name === 'apply_patch') assert.match(call.input, /^\*\*\* Begin Patch\n.*\n\*\*\* End Patch\n$/s, evidence);
    if (name === 'update_plan') assert.deepEqual(JSON.parse(call.arguments), { plan: [{ step: 'Verify driver', status: 'completed' }] }, evidence);
    input.push(call, { type: `${type}_output`, call_id: call.call_id, output: 'fictional result' });
  }
  const answer = await post('/v1/responses', { tools, input });
  assert.equal(answer.output[0].content[0].text, 'driver-codex finished.', JSON.stringify(answer));
  const records = (await (await fetch(base + '/_requests')).text()).trim().split('\n').map(JSON.parse);
  assert.deepEqual(records.map(record => [record.step, record.scenario_error]), [[0, null], [1, null], [2, null], [3, null], [4, null]], JSON.stringify(records));
}));

test('a missing scenario tool records the matcher and all offered tool names', async () => withMock(async ({ base, post }) => {
  const answer = await post('/v1/responses', {
    tools: [{ type: 'function', name: 'exec_command' }, { type: 'namespace', name: 'mcp__wrapt', tools: [{ type: 'function', name: 'wrapt_whoami' }] }],
    input: [{ role: 'user', content: '[[scenario:driver-codex]] Run the task.' }, { type: 'function_call_output', call_id: 'shell', output: 'done' }],
  });
  const record = JSON.parse((await (await fetch(base + '/_requests')).text()).trim());
  assert.match(record.scenario_error, /apply_patch.*exec_command.*wrapt_whoami/, JSON.stringify({ answer, record }));
}));

test('Wrapt MCP accepts a direct runtime bearer', async () => withMock(async ({ base }) => {
  const response = await fetch(base + '/mcp', { method: 'POST', headers: {
    'content-type': 'application/json', accept: 'application/json, text/event-stream',
    authorization: 'Bearer fictional-wrapt-agent-token',
  }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'wrapt_whoami', arguments: {} } }) });
  assert.equal(response.status, 200);
  assert.equal((await response.json()).result.structuredContent.user.handle, '@maya');
  const record = JSON.parse((await (await fetch(base + '/_requests')).text()).trim());
  assert.equal(record.authorization_test_token, 'fictional-wrapt-agent-token');
  assert.equal(record.rejected, false);
}));

test('delayed stream is recorded before its answer, so interruption can wait for real work', async () => withMock(async ({ base }) => {
  const controller = new AbortController();
  let answered = false;
  const pending = fetch(base + '/v1/messages', { method: 'POST', signal: controller.signal,
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ stream: true, messages: [{ role: 'user', content: '[[scenario:driver-claude-interrupt]] Wait.' }] }),
  }).then(res => { answered = true; return res; });
  // Observe the rejection immediately, before the test aborts the pending request.
  pending.catch(() => {});
  try {
    const deadline = Date.now() + 5000;
    while (!(await (await fetch(base + '/_requests')).text()).includes('driver-claude-interrupt')) {
      assert.ok(Date.now() < deadline, 'delayed request was never recorded');
      await new Promise(resolve => setTimeout(resolve, 20));
    }
    assert.equal(answered, false, 'the delayed answer finished before the interrupt barrier');
    controller.abort();
    await assert.rejects(pending, /abort/i);
  } finally { controller.abort(); }
}));

test('tool-result reminders containing a marker never reset the current turn step', async () => withMock(async ({ post }) => {
  const marker = '[[scenario:driver-claude]]';
  const answer = await post('/v1/messages', { tools: [{ name: 'Bash' }, { name: 'Write' }, { name: 'mcp__wrapt__wrapt_whoami' }], messages: [
    { role: 'user', content: marker + ' Run the task.' },
    { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'shell', content: 'done' }, { type: 'text', text: 'Reminder: ' + marker }] },
    { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'edit', content: 'done' }, { type: 'text', text: 'Reminder: ' + marker }] },
  ] });
  assert.equal(answer.content[0].name, 'mcp__wrapt__wrapt_whoami', JSON.stringify(answer));
}));

test('legacy tool scenarios still answer generic startup/title requests with no tools', async () => withMock(async ({ post }) => {
  const answer = await post('/v1/messages', { messages: [{ role: 'user', content: '[[scenario:claude-basic]] Title this conversation.' }] });
  assert.equal(answer.content[0].text, 'Mock answer for a request outside the scenario.');
}));

test('Codex offers the tools of its newer models as an input item', async () => withMock(async ({ post }) => {
  // The tools come as the item `additional_tools`, and shell commands go through the custom tool `exec`.
  const answer = await post('/v1/responses', { input: [
    { type: 'additional_tools', role: 'developer', tools: [{ type: 'namespace', name: 'functions', tools: [{ type: 'custom', name: 'apply_patch' }] }] },
    { role: 'user', content: '[[scenario:driver-codex]] Run the task.' }, { type: 'function_call_output', call_id: 'shell', output: 'done' },
  ] });
  const call = answer.output.find(i => i.type === 'custom_tool_call');
  assert.ok(call, JSON.stringify(answer));
  assert.equal(call.namespace, 'functions');
}));
