// Offline regressions for the image test harness. Docker is a shell stub, never a daemon.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const tests = fileURLToPath(new URL('../', import.meta.url));
function scratch(t) {
  const dir = mkdtempSync(join(tests, '.contract-harness-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}
function shell(script, args = [], cwd = tests) {
  return spawnSync('/bin/bash', ['--noprofile', '--norc', '-c', script, '_', ...args], {
    cwd, env: { PATH: process.env.PATH, HOME: cwd, BASH_ENV: '/dev/null', IMAGE: 'fictional-image',
      RUNID: 'fictional-run', TESTS_DIR: tests }, encoding: 'utf8', timeout: 10000, maxBuffer: 4 * 1024 * 1024,
  });
}

test('an empty-output failure reports its status and later checks still run', () => {
  const result = shell('. "$1/lib.sh"; t_check "silent failure" false; t_eq "later" yes yes; t_done', [tests]);
  const evidence = JSON.stringify(result);
  assert.equal(result.status, 1, evidence);
  assert.match(result.stdout, /FAIL - silent failure\n\s+\| exit status: 1/, evidence);
  assert.match(result.stdout, /ok\s+- later/, evidence);
});

test('large evidence cannot SIGPIPE the caller or hide actual after a long expected value', () => {
  const result = shell(`
    . "$1/lib.sh"
    set -e
    expected=$(printf 'expected line %s\\n' {1..20000})
    t_eq "large failure" "$expected" 'fictional actual'
    t_eq "still running" yes yes
    t_done
  `, [tests]);
  const evidence = JSON.stringify(result);
  assert.equal(result.status, 1, evidence);
  assert.match(result.stdout, /\| actual: {3}fictional actual/, evidence);
  assert.match(result.stdout, /ok\s+- still running/, evidence);
});

test('the runner records failures and shell crashes, then runs later cases and preserves TSV results', t => {
  const dir = scratch(t);
  copyFileSync(join(tests, 'run.sh'), join(dir, 'run.sh'));
  mkdirSync(join(dir, 'cases'));
  const cases = {
    'u-01-fail': 'exit 23\n',
    'u-02-crash': 'set -u\nprintf "%s" "$missing_fictional_variable"\n',
    'u-03-skip': 'exit 77\n',
    'u-44-later': 'printf "later case ran\\n"\n',
  };
  for (const [name, body] of Object.entries(cases)) writeFileSync(join(dir, 'cases', `${name}.sh`), body);
  const result = shell(`
    docker() { if [ "$1" = info ]; then printf '%s\\n' 'Docker Desktop (fictional stub)'; fi; return 0; }
    export -f docker
    exec bash "$1/run.sh" --results "$1/results.tsv"
  `, [dir], dir);
  const evidence = JSON.stringify(result);
  assert.equal(result.status, 1, evidence);
  assert.match(result.stdout, /later case ran/, evidence);
  assert.match(result.stdout, /exit status: 23/, evidence);
  assert.match(result.stdout, /passed 1, failed 2, skipped 1/, evidence);
  const rows = readFileSync(join(dir, 'results.tsv'), 'utf8').trim().split('\n').map(row => row.split('\t'));
  assert.deepEqual(rows.map(([name, status]) => [name, status]), [
    ['u-01-fail', 'FAIL'], ['u-02-crash', 'FAIL'], ['u-03-skip', 'SKIP'], ['u-44-later', 'PASS'],
  ], evidence);
  assert.ok(rows.every(row => row.length === 3 && /^\d+$/.test(row[2])), evidence);
});

test('normalization removes only window reports and retains session, tool text and limit hits', () => {
  const events = [
    { t: 'limit', signal: 'window_report' }, { t: 'limit', signal: 'limit_hit' },
    { t: 'session', session_id: 'fictional-session' },
    { t: 'event', event: { kind: 'tool.completed', data: { output: 'fictional tool output' } } },
  ];
  const result = spawnSync('jq', ['-s', '-f', join(tests, 'normalize/driver-events.jq')], {
    input: events.map(event => JSON.stringify(event)).join('\n'), encoding: 'utf8', timeout: 5000,
  });
  const evidence = JSON.stringify(result);
  assert.equal(result.status, 0, evidence);
  assert.deepEqual(JSON.parse(result.stdout), [events[1], { t: 'session' }, events[3]], evidence);
});

test('mock diagnostics retain qualified tools and Wrapt auth, and omit model credentials and bodies', () => {
  const records = [
    { method: 'POST', path: '/v1/responses', scenario: 'driver-codex', step: 1, answered: 'text',
      scenario_error: 'no tool matches apply_patch', authorization_test_token: 'fictional-model-oauth',
      body: { input: 'fictional request body that must not be logged', tools: [
        { type: 'custom', name: 'apply_patch' },
        { type: 'namespace', name: 'mcp__wrapt', tools: [{ type: 'function', name: 'wrapt_whoami' }] },
      ] } },
    { method: 'POST', path: '/mcp', authorization_present: true, authorization_test_token: 'fictional-wrapt-agent-token' },
    { method: 'GET', path: '/mcp', body: '' },
  ];
  const result = spawnSync('jq', ['-c', '-f', join(tests, 'driver/mock-records.jq')], {
    input: JSON.stringify(records), encoding: 'utf8', timeout: 5000,
  });
  const evidence = JSON.stringify(result);
  assert.equal(result.status, 0, evidence);
  const summary = result.stdout.trim().split('\n').map(JSON.parse);
  assert.deepEqual(summary[0].offered_tools, ['apply_patch', 'mcp__wrapt.wrapt_whoami'], evidence);
  assert.equal(summary[1].authorization_test_token, 'fictional-wrapt-agent-token', evidence);
  assert.deepEqual(summary[2].offered_tools, [], evidence);
  assert.equal(summary[2].body_type, 'string', evidence);
  assert.doesNotMatch(result.stdout, /fictional-model-oauth|fictional request body/, evidence);
});

function switchQuery(query, records, args = {}) {
  const result = spawnSync('jq', ['-c', '-L', join(tests, 'driver'),
    ...Object.entries(args).flatMap(([key, value]) => ['--argjson', key, JSON.stringify(value)]),
    `include "switch-evidence"; ${query}`], {
    input: JSON.stringify(records), encoding: 'utf8', timeout: 5000,
  });
  assert.equal(result.status, 0, JSON.stringify(result));
  return JSON.parse(result.stdout);
}

for (const agent of ['claude', 'codex']) {
  test(`${agent} history evidence requires the real question's previous user history and ignores title subrequests`, () => {
    const scenario = `switch-${agent}`, word = 'codeword-fictional';
    const previous = { role: 'user', content: [{ type: 'input_text', text: `[[scenario:${scenario}]] remember the code word ${word}` }] };
    const question = { role: 'user', content: [{ type: 'input_text', text: `[[scenario:${scenario}]] what is the code word` }] };
    const record = messages => ({ method: 'POST', path: agent === 'claude' ? '/v1/messages' : '/v1/responses', scenario,
      body: { [agent === 'claude' ? 'messages' : 'input']: messages } });
    const main = record([previous, { role: 'assistant', content: word }, question]);
    const title = record([{ role: 'user', content: 'Generate a concise title.\n\nUser prompt:\n' + question.content[0].text }]);
    const query = 'switch_history_sent($scenario;$word)', args = { scenario, word };
    assert.equal(switchQuery(query, [main, title], args), true);
    assert.equal(switchQuery(query, [title, main], args), true);
    const withReminder = { ...question, content: [
      { type: 'text', text: '<system-reminder>Fictional session reminder</system-reminder>' }, ...question.content,
    ] };
    assert.equal(switchQuery(query, [record([previous, withReminder]), title], args), true);
    assert.equal(switchQuery(query, [title], args), false, 'a title never proves a console turn');
    assert.equal(switchQuery(query, [record([question]), main], args), false, 'every real turn request must retain history');
    assert.equal(switchQuery(query, [record([{ role: 'assistant', content: word }, question])], args), false, 'word in another field is not prior user history');
    assert.equal(switchQuery(query, [record([question]), record([{ role: 'user', content: `Generate a title for ${word}` }])], args), false);
    const summary = switchQuery('switch_request_summary($scenario;$word)', [main, title], args);
    assert.deepEqual(summary.map(r => [r.is_console_question, r.history_word_present]), [[true, true], [false, false]]);
    assert.ok(!JSON.stringify(summary).includes(word), 'diagnostics report evidence without bodies');
  });
}

test('Codex lifecycle requires the console session and turn in both rollout task_complete and notify', () => {
  const sid = 'fictional-session', word = 'codeword-fictional', turn = 'fictional-turn';
  const user = { type: 'event_msg', payload: { type: 'item_completed', thread_id: sid, turn_id: turn,
    item: { type: 'UserMessage', content: [{ type: 'text', text: '[[scenario:switch-codex]] what is the code word' }] } } };
  const done = { type: 'event_msg', payload: { type: 'task_complete', turn_id: turn, last_agent_message: word } };
  const notify = { event: 'codex-notify', payload: { type: 'agent-turn-complete', 'thread-id': sid, 'turn-id': turn, 'last-assistant-message': word } };
  const query = 'codex_console_turn_done($sid;$word;$hooks)';
  assert.equal(switchQuery(query, [user, done], { sid, word, hooks: [notify] }), true);
  for (const hooks of [[], [{ ...notify, payload: { ...notify.payload, 'thread-id': 'title-subthread' } }],
    [{ ...notify, payload: { ...notify.payload, 'turn-id': 'another-turn' } }]]) {
    assert.equal(switchQuery(query, [user, done], { sid, word, hooks }), false);
  }
  assert.equal(switchQuery(query, [user, { ...done, payload: { ...done.payload, turn_id: 'another-turn' } }], { sid, word, hooks: [notify] }), false);
  assert.equal(switchQuery(query, [{ ...user, payload: { ...user.payload, thread_id: 'title-subthread' } }, done], { sid, word, hooks: [notify] }), false);
  assert.equal(switchQuery(query, [done], { sid, word, hooks: [notify] }), false);
});

test('the TUI status wrapper survives an exec launcher and records the real success or failure', t => {
  const dir = scratch(t), status = join(dir, 'tui-status');
  for (const code of [0, 23]) {
    // An old status must be overwritten, and the launcher's exec must not replace the parent.
    writeFileSync(status, 'stale status\n');
    const result = shell('exec bash "$1/driver/tui-status.sh" "$2" bash -c \'exec bash -c "exit $1"\' _ "$3"', [tests, status, String(code)]);
    assert.equal(result.status, code, JSON.stringify(result));
    assert.equal(readFileSync(status, 'utf8'), `${code}\n`);
  }
});

test('u-44 checks its status file when tmux reports pane_dead but has no pane_dead_status', t => {
  const dir = scratch(t);
  const source = readFileSync(join(tests, 'cases/u-44-switch.sh'), 'utf8');
  const prefix = source.slice(0, source.indexOf('mock="$(start_mock mock44)"'))
    .replace('source "$(dirname "$0")/../lib.sh"', 'source "$TESTS_DIR/lib.sh"');
  const file = join(dir, 'switch-exit.sh');
  writeFileSync(file, prefix + `
    c=fictional-container
    docker() {
      case "$*" in
        *pane_dead_status*) return 0 ;;
        *pane_dead*) printf '1\\n' ;;
        *cat*) cat "$TUI_EXIT_STATUS" ;;
      esac
    }
    TUI_EXIT_STATUS="$1"
    wait_tui_exit
  `);
  const status = join(dir, 'exit-status');
  for (const code of [0, 23]) {
    writeFileSync(status, `${code}\n`);
    const result = shell('exec bash "$1" "$2"', [file, status]);
    assert.equal(result.status, code === 0 ? 0 : 1, JSON.stringify(result));
    assert.match(result.stdout, new RegExp(`TUI exit status: ${code}`));
  }
});

// Image CI run 40282994668: turn 2 was typed into Codex's provisional startup composer.
test('u-44 types only into the resumed session view that shows turn 1, never the startup composer', t => {
  const dir = scratch(t);
  const source = readFileSync(join(tests, 'cases/u-44-switch.sh'), 'utf8');
  const prefix = source.slice(0, source.indexOf('mock="$(start_mock mock44)"'))
    .replace('source "$(dirname "$0")/../lib.sh"', 'source "$TESTS_DIR/lib.sh"');
  const file = join(dir, 'switch-ready.sh');
  writeFileSync(file, prefix + `
    calls="$1"; : >"$calls"
    pane() {
      printf 'x' >>"$calls"
      case "$(wc -c <"$calls" | tr -d ' ')" in
        1) printf '  Resuming session…\\n\\n› Ask Codex to do anything\\n\\n  ? for shortcuts\\n' ;;
        2) printf '› Ask Codex to do anything\\n\\n  ? for shortcuts\\n' ;;
        *) printf '› [[scenario:switch-codex]] remember codeword-fictional\\n• codeword-fictional\\n\\n› Ask Codex to do anything\\n' ;;
      esac
    }
    wait_composer codex codeword-fictional
  `);
  const calls = join(dir, 'calls');
  const result = shell('exec bash "$1" "$2"', [file, calls]);
  assert.equal(result.status, 0, JSON.stringify(result));
  assert.equal(readFileSync(calls, 'utf8').length, 3, 'the startup composer and a composer without turn 1 were rejected');
});

test('u-43 runs its environment audit as root and still completes both turns when the audit fails', t => {
  const dir = scratch(t);
  const source = readFileSync(join(tests, 'cases/u-43-driver.sh'), 'utf8');
  const prefix = source.slice(0, source.indexOf('mock="$(start_mock mock43)"'))
    .replace('source "$(dirname "$0")/../lib.sh"', 'source "$TESTS_DIR/lib.sh"');
  const file = join(dir, 'rotation-audit-failure.sh');
  writeFileSync(file, prefix + `
    c=fictional-container mock=fictional-mock url=http://mock.example
    docker() {
      if [ "$1 $2 $3 $4" = 'exec --privileged -u root' ]; then
        printf '%s\\n' 'root audit was invoked' >&2
        printf '%s\\n' '{"t":"test.agent_environment","ok":false,"errors":[{"code":"EACCES"}]}'
        return 1
      fi
      return 1
    }
    driver_run() {
      printf '%s\\n' '{"t":"test.driver_started","driver_pid":123}' >"$2"
      sleep 0.1
      printf '%s\\n' \\
        '{"t":"hello"}' '{"t":"session","session_id":"fictional-session"}' \\
        '{"t":"event","event":{"kind":"turn.completed","data":{"status":"done"}}}' \\
        '{"t":"event","event":{"kind":"tool.completed","data":{"family":"mcp","status":"ok","output":"@maya"}}}' \\
        '{"t":"test.token_rotated","requests":1}' \\
        '{"t":"event","event":{"kind":"turn.completed","data":{"status":"done"}}}' \\
        '{"t":"event","event":{"kind":"tool.completed","data":{"family":"mcp","status":"ok","output":"@maya"}}}' >>"$2"
      : >"$3"
    }
    mock_requests() {
      printf '%s\\n' \\
        '{"path":"/mcp","authorization_present":true,"authorization_test_token":"fictional-wrapt-agent-token","body":{"method":"tools/call"}}' \\
        '{"path":"/mcp","authorization_present":true,"authorization_test_token":"fictional-wrapt-agent-token-b","body":{"method":"tools/call"}}'
    }
    driver_diag() { :; }
    rotation_proof claude 0
    t_done
  `);
  const result = shell('export TMPDIR="$2"; exec bash -e "$1"', [file, dir]);
  assert.equal(result.status, 1, JSON.stringify(result));
  for (const label of ['rotation uses one clean driver process', 'rotation completes two turns',
    'every MCP request before rotation carries token A', 'every MCP request after rotation carries token B']) {
    assert.ok(result.stdout.includes(`ok   - claude ${label}`), result.stdout);
  }
  assert.match(result.stdout, /FAIL - claude root environment audit exits cleanly/);
  assert.match(result.stdout, /root audit was invoked/);
});

test('u-44 failures print the last 60 pane lines outside the normal evidence truncation', t => {
  const dir = scratch(t);
  const source = readFileSync(join(tests, 'cases/u-44-switch.sh'), 'utf8');
  const prefix = source.slice(0, source.indexOf('mock="$(start_mock mock44)"'))
    .replace('source "$(dirname "$0")/../lib.sh"', 'source "$TESTS_DIR/lib.sh"');
  const file = join(dir, 'switch-failure.sh');
  writeFileSync(file, prefix + `
    pane() { for ((n=1;n<=100;n++)); do printf 'pane line %s\\n' "$n"; done; }
    t_check 'fictional console failure' false
    t_done
  `);
  const result = shell('exec bash "$1"', [file]);
  assert.equal(result.status, 1, JSON.stringify(result));
  assert.match(result.stdout, /FAIL - fictional console failure/);
  assert.match(result.stdout, /last 60 pane lines/);
  const lines = result.stdout.split('\n').filter(line => line.startsWith('pane line'));
  assert.equal(lines.length, 60);
  assert.equal(lines[0], 'pane line 41');
  assert.equal(lines.at(-1), 'pane line 100');
});

for (const [name, expected] of [
  ['u-43-driver', ['claude stand-in exits cleanly', 'codex stand-in exits cleanly', 'Codex offered update_plan']],
  ['u-44-switch', ['claude session file has a numeric byte offset', 'codex session file has a numeric byte offset']],
]) {
  test(`${name} diagnoses failed commands and invalid evidence for both agents without aborting`, t => {
    const dir = scratch(t);
    mkdirSync(join(dir, 'cases'));
    mkdirSync(join(dir, 'driver'));
    copyFileSync(join(tests, 'cases', `${name}.sh`), join(dir, 'cases', `${name}.sh`));
    copyFileSync(join(tests, 'driver/mock-records.jq'), join(dir, 'driver/mock-records.jq'));
    writeFileSync(join(dir, 'lib.sh'), readFileSync(join(tests, 'lib.sh'), 'utf8') + `
      start_mock() { printf '%s\\n' fictional-mock; }
      mock_url() { printf '%s\\n' http://mock.example; }
      mock_requests() { printf '%s\\n' '{"method":"POST","path":"/v1/responses","body":{"tools":[{"type":"function","name":"exec_command"}]}}'; }
      docker() { printf '%s\\n' 'fictional Docker command failed' >&2; return 1; }
    `);
    writeFileSync(join(dir, 'driver/lib.sh'), readFileSync(join(tests, 'driver/lib.sh'), 'utf8') + `
      driver_prepare() { c=fictional-container; AGENT_ENV=(); }
      driver_exec() { printf '%s\\n' 'fictional driver launch failed' >&2; return 1; }
      driver_run() { printf '%s\\n' '{"t":"session","session_id":"00000000-0000-4000-8000-000000000044"}' >"$2"; return 1; }
    `);
    const result = shell('export TESTS_DIR="$1" TMPDIR="$1"; exec bash -e "$1/cases/$2.sh"', [dir, name], dir);
    const evidence = JSON.stringify(result);
    assert.equal(result.status, 1, evidence);
    for (const label of expected) assert.ok(result.stdout.includes(`FAIL - ${label}`), evidence);
    assert.match(result.stdout, /\(\d+ passed, \d+ failed\)/, evidence);
    assert.doesNotMatch(result.stderr, /syntax error|unbound variable/, evidence);
  });
}
