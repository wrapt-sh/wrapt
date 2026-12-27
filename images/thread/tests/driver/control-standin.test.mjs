// Offline tests for p-20's scripted control plane and installed image contracts. No Docker.
import assert from 'node:assert/strict';
import { readFileSync, mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { test } from 'node:test';
import { ControlPlane, LOOP_RUN_PROMPT, RUN_PROMPT_SEQ, assertLoopRunDone, assertOnce, assertUnknownSkill, bindingEnvelope,
  credentialEnvelope, redact } from './control-standin.mjs';

const source = path => readFileSync(new URL(`../../${path}`, import.meta.url), 'utf8');
const fixture = () => {
  const sent = [];
  return { sent, plane: new ControlPlane(message => sent.push(message)) };
};

test('hello adopts the binding and file repository URL; seat and credentials keep their fences', () => {
  const { sent, plane } = fixture();
  plane.accept({ t: 'hello', boot_id: 'fictional-boot', version: '0.1.0' });
  assert.deepEqual(sent.slice(0, 2), [{ t: 'hello_ack', generation: 7 }, bindingEnvelope()]);
  assert.equal(sent[1].binding.owner.git_email, 'builder@wrapt.example');
  assert.equal(sent[1].repo_urls['wrapt-example/p20'], 'file:///tmp/p20-origin.git');
  plane.accept({ t: 'need_seat', fence: 3 });
  assert.equal(sent.at(-1).delivery.credential_type, 'claude_oauth_token');
  assert.equal(sent.at(-1).delivery.fence, 3);
  plane.accept({ t: 'need_credentials', generation: 7 });
  assert.equal(sent.at(-1).t, 'credentials');
  assert.ok(Date.parse(sent.at(-1).agent.refresh_after) < Date.parse(sent.at(-1).agent.expires_at));
  assert.throws(() => plane.accept({ t: 'need_credentials', generation: 6 }), /generation/);
  assert.throws(() => plane.accept({ t: 'need_seat', fence: 4 }), /fence/);
});

test('an OpenCode binding takes the API key of its vendor, and a second start names the conversation', () => {
  const options = { agent: 'opencode', model: 'anthropic/claude-sonnet-5-5', credential_type: 'anthropic_api_key', repos: false, driver: 'console', session_id: 'ses_example', resume: true };
  const { binding } = bindingEnvelope(options);
  assert.deepEqual([binding.agent, binding.model, binding.driver, binding.session_id, binding.resume, binding.seat.credential_type],
    ['opencode', 'anthropic/claude-sonnet-5-5', 'console', 'ses_example', true, 'anthropic_api_key']);
  const sent = [];
  new ControlPlane(message => sent.push(message), { binding: options }).accept({ t: 'need_seat', fence: 3 });
  assert.equal(sent[0].delivery.credential_type, 'anthropic_api_key');
});

test('a message that is missing or twice, and a turn without one end, fail the console run', () => {
  const message = (text, turn = 't1') => ({ kind: 'message.user', turn, data: { text } });
  const turn = (kind, id) => ({ kind: `turn.${kind}`, turn: id, data: {} });
  const good = [turn('started', 't1'), message('one'), turn('completed', 't1')];
  assertOnce(good, ['one']);
  assert.throws(() => assertOnce(good, ['two']), /0 times/);
  assert.throws(() => assertOnce([...good, message('one')], ['one']), /2 times/);
  assert.throws(() => assertOnce(good.slice(0, 2), ['one']), /0 ends/);
});

test('delivered acknowledges every batch, including replays, while events are deduplicated', () => {
  const { sent, plane } = fixture();
  const event = { event_id: 'evt-example', origin: 'chat', kind: 'message.agent', data: { text: 'hello' } };
  plane.accept({ t: 'events', events: [event] });
  plane.accept({ t: 'events', events: [event] });
  assert.equal(plane.events.length, 1);
  assert.deepEqual(sent, Array(2).fill({ t: 'delivered', event_ids: ['evt-example'] }));
});

test('buffered and future messages satisfy waits; timeouts and relay errors reject pending waits', async () => {
  const { plane } = fixture();
  plane.accept({ t: 'ack', seq: 1, outcome: 'ok' });
  assert.equal((await plane.waitFor(m => m.t === 'ack', 'ack')).seq, 1);
  const next = plane.waitFor(m => m.t === 'ack', 'next ack', { after: 1 });
  plane.accept({ t: 'ack', seq: 2, outcome: 'ok' });
  assert.equal((await next).seq, 2);
  await assert.rejects(plane.waitFor(() => false, 'missing step', { timeoutMs: 10 }), /missing step/);
  const pending = plane.waitFor(() => false, 'relay');
  plane.fail(new Error('relay closed'));
  await assert.rejects(pending, /relay closed/);
});

test('credential rotation changes the next reply, archive and restore envelopes get acknowledgements', () => {
  const { sent, plane } = fixture();
  plane.token = 'fictional-rotated-test-token';
  plane.accept({ t: 'need_credentials', generation: 7 });
  assert.ok(sent.at(-1).agent.token === plane.token, 'credential response uses the rotated bearer');
  const credential = credentialEnvelope(plane.token, 1000000000000);
  assert.equal(Date.parse(credential.agent.refresh_after), 1000000900000);
  plane.accept({ t: 'archive', id: 'archive-example', part: 0, parts: 2 });
  assert.notEqual(sent.at(-1).t, 'archive_ack');
  plane.accept({ t: 'archive', id: 'archive-example', part: 1, parts: 2 });
  assert.deepEqual(sent.at(-1), { t: 'archive_ack', id: 'archive-example', result: 'stored' });
  plane.accept({ t: 'need_restore', agent: 'claude', session_id: 'session-example' });
  assert.deepEqual(sent.at(-1), { t: 'restore_unavailable', agent: 'claude', session_id: 'session-example', reason: 'none' });
});

test('diagnostics redact fictional credentials and arbitrary bearer values', () => {
  const text = redact('Bearer arbitrary-secret fictional-wrapt-agent-token fictional-claude-oauth-G2-TEST');
  assert.ok(!text.includes('arbitrary-secret'));
  assert.ok(!text.includes('fictional-'));
});

test('image builds and installs the real daemon, with lazy settings and runtime ownership', () => {
  assert.match(source('Dockerfile'), /cargo build --locked --release -p wrapt-cli -p wrapt-threadd/);
  assert.match(source('Dockerfile'), /cp target\/release\/wrapt-threadd \/out\/wrapt-threadd/);
  assert.match(source('provision.d/60-wrapt.sh'), /install -m 0755 -o root -g root .*\/usr\/local\/bin\/wrapt-threadd/);
  assert.throws(() => source('files/usr/local/bin/wrapt-threadd'), /ENOENT/);
  const unit = source('files/etc/systemd/system/wrapt-threadd.service');
  for (const line of ['After=wrapt-data-init.service docker.service', 'Wants=docker.service',
    'ExecStart=/usr/local/bin/wrapt-threadd serve', 'Restart=always', 'RestartSec=1', 'WantedBy=multi-user.target']) {
    assert.ok(unit.split('\n').includes(line), line);
  }
  assert.doesNotMatch(unit, /EnvironmentFile/);
  assert.match(source('provision.d/90-config.sh'), /systemctl enable[^]*wrapt-threadd.service/);
  assert.match(source('files/etc/tmpfiles.d/wrapt.conf'), /^d \/run\/wrapt 1775 root dev -$/m);
  assert.match(source('files/etc/tmpfiles.d/wrapt.conf'), /^d \/run\/wrapt\/threadd 0750 root dev -$/m);
  // Ubuntu includes drop-ins before global-only directives (UsePAM, Subsystem). A Match block
  // cannot go in that early include, even with a later `Match all`.
  assert.doesNotMatch(source('files/etc/ssh/sshd_config.d/00-wrapt.conf'), /^Match /m);
  assert.match(source('provision.d/90-config.sh'), /cat >>\/etc\/ssh\/sshd_config <<'SSH'\n\nMatch User dev\n\s+ForceCommand \/usr\/local\/lib\/wrapt\/ssh-session\nSSH/);
});

test('SSH wrapper preserves exec/scp/sftp commands and attaches exactly the bound thread', t => {
  const dir = mkdtempSync('/tmp/wrapt-ssh-session-');
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const binding = join(dir, 'thread.json');
  const socket = join(dir, 'tmux.sock');
  const wrapper = join(dir, 'ssh-session');
  writeFileSync(wrapper, source('files/usr/local/lib/wrapt/ssh-session')
    .replaceAll('/run/wrapt/thread.json', binding).replaceAll('/run/wrapt/tmux.sock', socket));
  writeFileSync(join(dir, 'tmux'), '#!/bin/sh\ncase "$*" in *has-session*) exit "${NO_SESSION:-0}";; *list-sessions*) printf "th-12\\nth-12_v99\\n";; *) printf "<%s>\\n" "$@";; esac\n', { mode: 0o755 });
  writeFileSync(join(dir, 'login-shell'), '#!/bin/sh\nprintf "<%s>\\n" "$@"\n', { mode: 0o755 });
  const run = (extra = {}) => spawnSync('/bin/sh', [wrapper], { encoding: 'utf8', timeout: 30000, // macOS scans a fresh executable on first run
    env: { PATH: `${dir}:${process.env.PATH}`, SHELL: join(dir, 'login-shell'), ...extra } });
  for (const command of ['true', 'scp -t "/data/workspace/two words"', '/usr/lib/openssh/sftp-server', 'internal-sftp', 'printf "%s" "$HOME"; exit 7']) {
    const result = run({ SSH_ORIGINAL_COMMAND: command });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stdout, `<-lc>\n<${command}>\n`);
  }
  writeFileSync(binding, JSON.stringify({ thread: 'TH-20', sandbox: 'sb-20' }));
  assert.equal(run().stdout, `<-S>\n<${socket}>\n<attach>\n<-t>\n<=th-20>\n`);
  rmSync(binding);
  assert.match(run().stdout, /<=th-12>/);
  const fallback = run({ NO_SESSION: '1' });
  assert.equal(fallback.status, 0);
  assert.equal(fallback.stdout, '<-l>\n');
  assert.equal(fallback.stderr.trim().split('\n').length, 1);
});

test('a loop run binding carries kind, skills and no repository; the default binding is unchanged', () => {
  const loop = bindingEnvelope({ kind: 'loop_run', skills: ['triage-errors'], repos: false, driver: 'chat' });
  assert.equal(loop.binding.kind, 'loop_run');
  assert.deepEqual(loop.binding.skills, ['triage-errors']);
  assert.deepEqual(loop.binding.repos, []);
  assert.deepEqual(loop.repo_urls, {});
  assert.equal(loop.binding.autonomy, 'autonomous');
  const plain = bindingEnvelope();
  assert.equal('kind' in plain.binding, false);
  assert.equal('skills' in plain.binding, false);
  assert.equal(plain.binding.repos.length, 1);
});

test('the run prompt is sent as an ordinary send command right behind the binding', () => {
  const sent = [];
  const plane = new ControlPlane(message => sent.push(message), {
    binding: { kind: 'loop_run', skills: [], repos: false }, runPrompt: LOOP_RUN_PROMPT });
  plane.accept({ t: 'hello', boot_id: 'fictional-boot', version: '0.1.0' });
  assert.deepEqual(sent.map(m => m.t), ['hello_ack', 'binding', 'commands']);
  assert.deepEqual(sent[2].commands, [{ seq: RUN_PROMPT_SEQ, generation: 7, kind: 'send',
    text: LOOP_RUN_PROMPT, refs: [], interrupt: false }]);
  assert.match(LOOP_RUN_PROMPT, /^\[\[scenario:loop-run\]\]/);
});

test('driver_failed fails the plane unless the case expects it', async () => {
  const strict = new ControlPlane(() => {});
  strict.accept({ t: 'driver_failed', detail: 'x' });
  await assert.rejects(strict.waitFor(() => false, 'anything'), /driver supervision failed/);
  const tolerant = new ControlPlane(() => {}, { tolerateDriverFailure: true });
  tolerant.accept({ t: 'driver_failed', detail: 'x' });
  assert.equal((await tolerant.waitFor(m => m.t === 'driver_failed', 'report')).detail, 'x');
});

const event = (kind, data = {}, n = Math.random()) => ({ event_id: `evt-${n}`, origin: 'chat', kind, data });
const doneRun = () => {
  const plane = new ControlPlane(() => {});
  plane.accept({ t: 'events', events: [event('turn.started'), event('message.agent', { text: 'loop run agent response.' }),
    event('turn.completed', { status: 'done' })] });
  return plane;
};

test('the loop run checks accept one completed turn and refuse duplicates, failures and approvals', () => {
  assert.doesNotThrow(() => assertLoopRunDone(doneRun()));
  const twice = doneRun();
  twice.accept({ t: 'events', events: [event('turn.started')] });
  assert.throws(() => assertLoopRunDone(twice), /not exactly one/);
  const approval = doneRun();
  approval.accept({ t: 'events', events: [event('approval.requested')] });
  assert.throws(() => assertLoopRunDone(approval), /approval/);
  const failed = new ControlPlane(() => {});
  failed.accept({ t: 'events', events: [event('turn.started'), event('turn.completed', { status: 'failed' })] });
  assert.throws(() => assertLoopRunDone(failed), /did not complete done/);
});

test('the unknown skill checks need the failed step, the exact detail and the driver_failed report', () => {
  const detail = 'unknown skill "no-such-skill": the image does not bundle it for Claude Code';
  const plane = new ControlPlane(() => {}, { tolerateDriverFailure: true });
  assert.throws(() => assertUnknownSkill(plane, 'no-such-skill'), /not reported failed/);
  plane.accept({ t: 'steps', generation: 7, steps: [{ key: 'start_agent', state: 'failed', detail }] });
  assert.throws(() => assertUnknownSkill(plane, 'no-such-skill'), /driver_failed is missing/);
  plane.accept({ t: 'driver_failed', detail });
  assert.doesNotThrow(() => assertUnknownSkill(plane, 'no-such-skill'));
  assert.throws(() => assertUnknownSkill(plane, 'no-such-skill', 'Codex'), /detail differs/);
  plane.accept({ t: 'events', events: [event('turn.started')] });
  assert.throws(() => assertUnknownSkill(plane, 'no-such-skill'), /turn started/);
});
