// p-20's control plane: Docker exec relay transport, no core server or third-party dependencies.
// Only fixed progress labels reach stdout; relay payloads, subprocess environments and tokens do not.
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { createServer } from 'node:net';
import { appendFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const TOKEN_A = 'fictional-wrapt-agent-token';
const TOKEN_B = 'fictional-wrapt-agent-token-b';
const SEAT = 'fictional-claude-oauth-G2-TEST';
const GENERATION = 7;
export const RUN_PROMPT_SEQ = 1;

// options (all optional; none gives p-20's interactive binding): kind, skills, repos (false: no
// repository), driver, agent, model, credential_type, session_id and resume (a threadd that starts
// again in a running thread). A loop run binds no repository here: the case has no origin to clone.
export function bindingEnvelope(options = {}) {
  const envelope = { t: 'binding', binding: {
    schema: 1, thread: 'TH-20', sandbox: 'sb-20', generation: GENERATION, resume: false,
    owner: { display_name: 'Example Builder', git_email: 'builder@wrapt.example' },
    agent: 'claude', model: 'claude-sonnet-5-5', autonomy: 'autonomous', driver: 'chat',
    session_id: null,
    repos: [{ repo: 'wrapt-example/p20', branch: 'th-20/contract', base_branch: 'main', created_branch: true }],
    context_md: 'Fictional p-20 contract thread. Use only the local mock services.',
    seat: { lease_id: 'lease-example', fence: 3, credential_type: 'claude_oauth_token' },
  }, repo_urls: { 'wrapt-example/p20': 'file:///tmp/p20-origin.git' } };
  const { binding } = envelope;
  if (options.kind !== undefined) binding.kind = options.kind;
  if (options.skills !== undefined) binding.skills = options.skills;
  for (const key of ['driver', 'agent', 'model', 'session_id', 'resume']) if (options[key] !== undefined) binding[key] = options[key];
  if (options.credential_type !== undefined) binding.seat.credential_type = options.credential_type;
  if (options.repos === false) { binding.repos = []; envelope.repo_urls = {}; }
  return envelope;
}

export function credentialEnvelope(token, now = Date.now()) {
  return { t: 'credentials', agent: {
    grant_id: '01920000-0000-7000-8000-0000000000a1', token,
    refresh_after: new Date(now + 15 * 60 * 1000).toISOString(),
    expires_at: new Date(now + 30 * 60 * 1000).toISOString(),
  } };
}

export function redact(text) {
  return String(text).replace(/Bearer\s+\S+/gi, 'Bearer [redacted]')
    .replace(/fictional-[A-Za-z0-9._~+/=-]+/g, '[redacted]');
}

export class ControlPlane {
  messages = [];
  events = [];
  token = TOKEN_A;
  #send;
  #eventIds = new Set();
  #archiveParts = new Map();
  #waiters = new Set();
  #error;
  #options;

  // options: binding (bindingEnvelope options), runPrompt (a send command delivered right behind
  // the binding, before start_agent can finish), tolerateDriverFailure (record driver_failed
  // instead of failing every wait: the unknown-skill case expects it).
  constructor(send, options = {}) { this.#send = send; this.#options = options; }

  accept(message) {
    if (['need_credentials', 'steps', 'repo_config'].includes(message.t) && message.generation !== GENERATION) {
      throw new Error('relay generation mismatch');
    }
    this.messages.push(message);
    switch (message.t) {
      case 'hello':
        this.#send({ t: 'hello_ack', generation: GENERATION });
        this.#send(bindingEnvelope(this.#options.binding));
        if (this.#options.runPrompt !== undefined) {
          this.#send({ t: 'commands', commands: [{ seq: RUN_PROMPT_SEQ, generation: GENERATION, kind: 'send',
            text: this.#options.runPrompt, refs: [], interrupt: false }] });
        }
        break;
      case 'need_seat':
        if (message.fence !== 3) throw new Error('seat fence mismatch');
        this.#send({ t: 'seat', delivery: { lease_id: 'lease-example', fence: 3,
          credential_id: 'credential-example', credential_type: this.#options.binding?.credential_type ?? 'claude_oauth_token', secret: SEAT } });
        break;
      case 'need_credentials':
        this.#send(credentialEnvelope(this.token));
        break;
      case 'events': {
        const ids = [];
        for (const event of message.events) {
          if (typeof event.event_id !== 'string') throw new Error('event identity missing');
          ids.push(event.event_id);
          if (!this.#eventIds.has(event.event_id)) {
            this.#eventIds.add(event.event_id);
            this.events.push(event);
          }
        }
        this.#send({ t: 'delivered', event_ids: ids });
        break;
      }
      case 'archive': {
        let parts = this.#archiveParts.get(message.id);
        if (!parts) this.#archiveParts.set(message.id, parts = new Set());
        parts.add(message.part);
        if (parts.size === message.parts) {
          this.#send({ t: 'archive_ack', id: message.id, result: 'stored' });
          this.#archiveParts.delete(message.id);
        }
        break;
      }
      case 'need_restore':
        this.#send({ t: 'restore_unavailable', agent: message.agent, session_id: message.session_id, reason: 'none' });
        break;
      case 'write_back':
        this.#send({ t: 'write_back_ack', id: message.id, result: 'stored' });
        break;
      case 'driver_failed':
        if (!this.#options.tolerateDriverFailure) this.fail(new Error('driver supervision failed'));
        break;
    }
    for (const wake of this.#waiters) wake();
  }

  fail(error) {
    this.#error = error;
    for (const wake of this.#waiters) wake();
  }

  waitFor(predicate, label, { after = 0, timeoutMs = 90000 } = {}) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => finish(new Error(`timed out: ${label}`)), timeoutMs);
      const finish = (error, value) => {
        clearTimeout(timer);
        this.#waiters.delete(wake);
        if (error) reject(error); else resolve(value);
      };
      const wake = () => {
        if (this.#error) return finish(this.#error);
        const found = this.messages.slice(after).find(predicate);
        if (found) finish(null, found);
      };
      this.#waiters.add(wake);
      wake();
    });
  }
}

function requireThat(condition, label) {
  if (!condition) throw new Error(label);
}

// Capture output only in memory; command failures intentionally omit argv, stderr and stdout.
function docker(args, input = '') {
  return new Promise((resolve, reject) => {
    const child = spawn('docker', args, { stdio: ['pipe', 'pipe', 'pipe'] });
    let output = '';
    child.stdout.setEncoding('utf8').on('data', data => { output += data; });
    child.stderr.resume();
    child.stdin.on('error', () => {});
    child.once('error', () => reject(new Error('Docker exec could not start')));
    const timer = setTimeout(() => { child.kill(); reject(new Error('Docker exec timed out')); }, 30000);
    child.once('close', code => {
      clearTimeout(timer);
      if (code === 0) resolve(output); else reject(new Error('container assertion command failed'));
    });
    child.stdin.end(input);
  });
}

// The image's tool environment every agent process gets from threadd (environment.base and the
// dev identity). TH-6 (2026-10-26): without MISE_DATA_DIR the node shim installed Node into the
// empty dev home and the driver missed its hello timeout.
const AGENT_BASE = { MISE_DATA_DIR: '/opt/mise', CARGO_HOME: '/opt/cargo', LANG: 'C.UTF-8', SHELL: '/bin/bash', HOME: '/data/home' };

// agents: 'driver' needs the one chat driver, 'none' no driver; consolePid is the agent window's
// native TUI (the tmux pane's process, which exec-agent replaced with the agent).
async function audit(container, agents, consolePid = '') {
  // p-20 is privileged, so root can inspect dev's /proc entries (u-43 needs CAP_SYS_PTRACE).
  const result = JSON.parse(await docker(['exec', '-u', 'root', '-e', `AUDIT_CONSOLE_PID=${consolePid}`, container, 'node', '-e', `
    const fs = require('node:fs');
    const result = {drivers: [], consoles: [], wrapt: false, seat: false, environments: [],
      mise_home: fs.existsSync('/data/home/.local/share/mise')};
    const keep = ['MISE_DATA_DIR', 'CARGO_HOME', 'LANG', 'SHELL', 'HOME', 'PATH'];
    for (const pid of fs.readdirSync('/proc').filter(p => /^\\d+$/.test(p))) {
      try {
        if (!/^Uid:\\s+1000\\s/m.test(fs.readFileSync('/proc/'+pid+'/status', 'utf8'))) continue;
        const argv = fs.readFileSync('/proc/'+pid+'/cmdline', 'utf8').split('\\0');
        const env = fs.readFileSync('/proc/'+pid+'/environ', 'utf8').split('\\0');
        const driver = argv.includes('/opt/wrapt/agent-driver/src/main.ts');
        const tui = pid === process.env.AUDIT_CONSOLE_PID;
        if (driver) {
          result.drivers.push(Number(pid));
          result.wrapt ||= env.some(e => e.startsWith('WRAPT_TOKEN='));
        }
        if (tui) result.consoles.push(Number(pid));
        if (driver || tui) {
          result.environments.push(Object.fromEntries(env.map(e => [e.slice(0, e.indexOf('=')), e.slice(e.indexOf('=') + 1)])
            .filter(([k]) => keep.includes(k))));
        }
        result.seat ||= env.some(e => e.startsWith('CLAUDE_CODE_OAUTH_TOKEN='));
      } catch (error) { if (error.code !== 'ENOENT' && error.code !== 'ESRCH') throw new Error('environment audit unreadable'); }
    }
    process.stdout.write(JSON.stringify(result));
  `]));
  requireThat(!result.wrapt, 'driver inherited WRAPT_TOKEN');
  if (agents === 'driver') {
    requireThat(result.drivers.length === 1, 'expected one live driver process');
    requireThat(result.seat, 'seat was not delivered to the agent');
  }
  if (consolePid) requireThat(result.consoles.length === 1, 'the console agent process is not readable');
  for (const environment of result.environments) {
    for (const [key, value] of Object.entries(AGENT_BASE)) {
      requireThat(environment[key] === value, `agent process has ${key}=${environment[key] ?? '(unset)'}, not the image's ${value}`);
    }
    requireThat((environment.PATH ?? '').split(':').includes('/opt/mise/shims'), 'agent PATH lacks the mise shims');
  }
  requireThat(!result.mise_home, 'mise installed a toolchain into the dev home');
  return result;
}

// The real threadd relay (docker exec as root) wired to a ControlPlane. close() ends the relay.
function openRelay(container, options = {}) {
  const relay = spawn('docker', ['exec', '-i', '-u', 'root', container, 'wrapt-threadd', 'relay'],
    { stdio: ['pipe', 'pipe', 'pipe'] });
  const send = message => relay.stdin.write(`${JSON.stringify(message)}\n`);
  const plane = new ControlPlane(send, options);
  relay.stdin.on('error', () => plane.fail(new Error('relay stdin closed')));
  relay.stderr.resume();
  relay.once('error', () => plane.fail(new Error('relay could not start')));
  const closed = new Promise(resolve => relay.once('close', () => {
    plane.fail(new Error('relay closed'));
    resolve();
  }));
  const lines = createInterface({ input: relay.stdout });
  lines.on('line', line => {
    try { plane.accept(JSON.parse(line)); }
    catch { plane.fail(new Error('invalid relay contract envelope')); }
  });
  const close = async () => {
    relay.stdin.end();
    const timer = setTimeout(() => relay.kill(), 3000);
    await closed;
    clearTimeout(timer);
    lines.close();
  };
  return { send, plane, close };
}

async function contract(container, mock) {
  const { send, plane, close } = openRelay(container);
  const exec = (args, input) => docker(['exec', '-i', container, ...args], input);
  const dev = (args, input) => docker(['exec', '-i', '-u', 'dev', '-w', '/data/workspace', container, ...args], input);
  const progress = label => process.stdout.write(`  ok   - p-20 ${label}\n`);
  const step = (key, state) => m => m.t === 'steps' && m.steps.some(s => s.key === key && s.state === state);
  const event = (kind, test = () => true) => m => m.t === 'events' && m.events.some(e => e.kind === kind && test(e));
  let seq = 0;
  async function command(body) {
    const current = ++seq;
    const after = plane.messages.length;
    send({ t: 'commands', commands: [{ seq: current, generation: GENERATION, ...body }] });
    const ack = await plane.waitFor(m => m.t === 'ack' && m.seq === current, `command ${body.kind}`, { after });
    requireThat(ack.outcome === 'ok', `command ${body.kind} was not acknowledged ok`);
    return after;
  }
  async function driverMode(mode) {
    const record = JSON.parse(await exec(['cat', '/run/wrapt/threadd/driver.json']));
    requireThat(record.driver === mode, `driver record did not settle to ${mode}`);
    return record;
  }
  try {
    await plane.waitFor(m => m.t === 'hello', 'hello');
    await plane.waitFor(step('fetch_repos', 'done'), 'repository clone');
    await plane.waitFor(m => m.t === 'repo_config', 'repository config');
    await plane.waitFor(step('run_repo_setup', 'running'), 'setup started');
    await plane.waitFor(step('start_agent', 'done'), 'agent started');
    await plane.waitFor(step('run_repo_setup', 'done'), 'setup finished');
    const order = [step('fetch_repos', 'done'), m => m.t === 'repo_config',
      step('run_repo_setup', 'running'), step('start_agent', 'running')].map(p => plane.messages.findIndex(p));
    requireThat(order.every((n, i) => n >= 0 && (i === 0 || n > order[i - 1])), 'start steps out of order');
    const repo = plane.messages.find(m => m.t === 'repo_config').repos[0];
    requireThat(repo.repo === 'wrapt-example/p20' && repo.egress.includes('api.wrapt.example'),
      'repository metadata differs');
    requireThat((await dev(['git', '-C', '/data/workspace/p20', 'branch', '--show-current'])).trim() === 'th-20/contract', 'branch not checked out');
    requireThat((await dev(['git', '-C', '/data/workspace/p20', 'remote', 'get-url', 'origin'])).trim() === 'file:///tmp/p20-origin.git', 'clone did not use file repository');
    requireThat((await exec(['cat', '/data/workspace/p20-setup.txt'])).trim() === 'setup as dev', 'setup did not run as dev');
    requireThat((await exec(['stat', '-c', '%U:%G', '/run/wrapt/tmux.sock'])).trim() === 'dev:dev', 'tmux server is not dev owned');
    await dev(['test', '-S', '/run/wrapt/threadd/threadd.sock']);
    await audit(container, 'driver');
    progress('binding, ordered steps, clone, dev setup, seat and isolated driver environment');

    const afterSend = await command({ kind: 'send', text: '[[scenario:p20]] Reply with the p20 response.', refs: [], interrupt: false });
    await plane.waitFor(event('message.agent', e => e.origin === 'chat' && e.data.text.includes('p20 agent response.')), 'real SDK message', { after: afterSend });
    await plane.waitFor(event('turn.completed', e => e.data.status === 'done'), 'chat turn completed', { after: afterSend });
    requireThat(plane.messages.some(m => m.t === 'need_seat') && plane.messages.some(m => m.t === 'need_credentials'), 'missing credential requests');
    progress('real driver and Claude SDK message.agent; events acknowledged with delivered');

    // Direct tool calls as dev exercise threadd's real forwarder. The supplied incoming bearer
    // is deliberately wrong: it must be replaced with the in-memory delivered credential.
    async function mcpCall(id, token) {
      const body = { jsonrpc: '2.0', id, method: 'tools/call', params: { name: 'wrapt_whoami', arguments: {} } };
      const answer = JSON.parse(await dev(['curl', '-fsS', '--max-time', '10', '-H', 'Content-Type: application/json',
        '-H', 'Accept: application/json, text/event-stream', '-H', 'MCP-Protocol-Version: 2025-11-25',
        '-H', 'Authorization: Bearer fictional-incoming-ignored', '--data-binary', '@-', 'http://127.0.0.1:874/mcp'], JSON.stringify(body)));
      requireThat(!answer.error && answer.result?.isError === false, 'MCP response was not successful');
      const records = (await docker(['exec', mock, 'curl', '-fsS', 'http://127.0.0.1:8080/_requests']))
        .trim().split('\n').filter(Boolean).map(line => JSON.parse(line));
      const request = records.find(r => r.path === '/mcp' && r.body?.id === id);
      requireThat(request && request.authorization_test_token === token && !request.rejected, 'MCP upstream bearer did not match current delivery');
    }
    await mcpCall('p20-a', TOKEN_A);
    plane.token = TOKEN_B;
    send(credentialEnvelope(TOKEN_B));
    // A pong is a barrier on the relay's ordered credential input, not a timing assumption.
    const rotated = plane.messages.length;
    send({ t: 'ping' });
    await plane.waitFor(m => m.t === 'pong', 'rotation barrier', { after: rotated });
    await mcpCall('p20-b', TOKEN_B);
    await audit(container, 'driver');
    progress('loopback MCP upstream sees bearer A then B without WRAPT_TOKEN in the driver');

    const switching = await command({ kind: 'switch_driver', to: 'console', interrupt: false });
    await plane.waitFor(event('system', e => e.data.code === 'driver.switched' && e.data.to === 'console'), 'console switch event', { after: switching });
    const record = await driverMode('console');
    requireThat(typeof record.session_id === 'string', 'console has no tracked session');
    const target = 'th-20:agent';
    // Wait for ticket redemption and the real TUI process, without asking it for a model turn.
    await dev(['timeout', '20', 'sh', '-c', `until tmux -S /run/wrapt/tmux.sock display-message -p -t ${target} '#{pane_current_command}' | grep -qE '^(claude|node)$'; do sleep 0.1; done`]);
    const pane = (await dev(['tmux', '-S', '/run/wrapt/tmux.sock', 'display-message', '-p', '-t', target, '#{pane_pid}'])).trim();
    await audit(container, 'none', pane);
    const hookMark = plane.messages.length;
    const hook = (name, payload) => dev(['wrapt-threadd', 'hook', name], JSON.stringify({ session_id: record.session_id, ...payload }));
    await hook('UserPromptSubmit', { prompt: 'p20 console hook' });
    await hook('Stop', { last_assistant_message: 'p20 console hook response.' });
    await plane.waitFor(event('message.agent', e => e.origin === 'console' && e.data.text === 'p20 console hook response.'), 'console hook message', { after: hookMark });
    const back = await command({ kind: 'switch_driver', to: 'chat', interrupt: true });
    await plane.waitFor(event('system', e => e.data.code === 'driver.switched' && e.data.to === 'chat'), 'chat switch event', { after: back });
    await driverMode('chat');
    const live = await audit(container, 'driver');
    progress('real TUI in tmux agent window, console hook events, and handback to chat');

    await command({ kind: 'scrub_credentials' });
    await driverMode('none');
    await exec(['test', '!', '-e', '/run/wrapt/agent-credentials.env']);
    await exec(['test', '!', '-e', '/run/wrapt/codex-auth/auth.json']);
    for (const pid of live.drivers) await exec(['test', '!', '-d', `/proc/${pid}`]);
    const scrubbed = await audit(container, 'none');
    requireThat(!scrubbed.seat && scrubbed.drivers.length === 0, 'seat remains in a live process after scrub');
    progress('scrub acknowledged after driver exit and removal of tmpfs credentials');

    await dev(['sh', '-c', 'printf "dirty fixture\\n" >> /data/workspace/p20/README.md']);
    send({ t: 'shutdown', deadline_ms: 10000 });
    const stopped = await plane.waitFor(m => m.t === 'stopped', 'shutdown stopped');
    requireThat(stopped.dirty === true && stopped.write_back_confirmed === true, 'shutdown lost dirty state or scrub confirmation');
    progress('shutdown reports stopped with dirty: true');
  } finally {
    await close();
  }
}

// ---- AG6e: a loop run on the real threadd, offline ------------------------------------------------

export const LOOP_RUN_PROMPT = '[[scenario:loop-run]] Reply with the loop run response.';

// The events of one kind in a plane's recorded events.
export const eventsOf = (plane, kind) => plane.events.filter(e => e.kind === kind);

// Checks over a finished plane; each throws a labelled error. Pure, so node --test can run them.
export function assertLoopRunDone(plane) {
  const started = eventsOf(plane, 'turn.started').length;
  requireThat(started === 1, `the run prompt started ${started} turns, not exactly one`);
  const completed = eventsOf(plane, 'turn.completed');
  requireThat(completed.length === 1 && completed[0].data.status === 'done', 'the turn did not complete done exactly once');
  requireThat(eventsOf(plane, 'message.agent').some(e => String(e.data.text).includes('loop run agent response.')),
    'no agent message with the scripted response');
  requireThat(eventsOf(plane, 'approval.requested').length === 0, 'an unattended run asked for an approval');
}

export function assertUnknownSkill(plane, skill, agent = 'Claude Code') {
  const detail = `unknown skill "${skill}": the image does not bundle it for ${agent}`;
  const failed = plane.messages.find(m => m.t === 'steps' &&
    m.steps.some(s => s.key === 'start_agent' && s.state === 'failed'));
  requireThat(failed, 'start_agent was not reported failed');
  requireThat(failed.steps.find(s => s.key === 'start_agent').detail === detail,
    `start_agent detail differs: ${redact(failed.steps.find(s => s.key === 'start_agent').detail)}`);
  requireThat(!plane.messages.some(m => m.t === 'steps' && m.steps.some(s => s.key === 'start_agent' && s.state === 'done')),
    'start_agent was also reported done');
  const report = plane.messages.find(m => m.t === 'driver_failed');
  requireThat(report && report.detail === detail, 'driver_failed is missing or differs');
  requireThat(eventsOf(plane, 'turn.started').length === 0, 'a turn started although the agent must not');
}

// outcome 'run': the run prompt runs to the end of its turn and a console switch is refused.
// outcome 'unknown-skill': start_agent fails and driver_failed is reported. skill: the bundled
// (or missing) skill the binding names. Only fixed labels reach stdout.
async function loopRun(container, outcome, skill) {
  const unknown = outcome === 'unknown-skill';
  const { send, plane, close } = openRelay(container, {
    binding: { kind: 'loop_run', skills: [skill], repos: false, driver: 'chat' },
    runPrompt: LOOP_RUN_PROMPT, tolerateDriverFailure: unknown });
  const progress = label => process.stdout.write(`  ok   - loop-run ${label}\n`);
  const step = (key, state) => m => m.t === 'steps' && m.steps.some(s => s.key === key && s.state === state);
  try {
    await plane.waitFor(m => m.t === 'hello', 'hello');
    if (unknown) {
      await plane.waitFor(step('start_agent', 'failed'), 'start_agent failed');
      await plane.waitFor(m => m.t === 'driver_failed', 'driver_failed report');
      // Nothing may start the agent afterwards; give a wrongly started one time to show itself.
      await new Promise(resolve => setTimeout(resolve, 3000));
      assertUnknownSkill(plane, skill);
      requireThat((await docker(['exec', container, 'sh', '-c',
        'for d in /proc/[0-9]*; do tr "\\0" " " <"$d/cmdline" 2>/dev/null; echo; done | grep -c "[a]gent-driver/src/main.ts" || true'])).trim() === '0',
      'an agent driver process is running');
      progress('unknown skill: start_agent failed, driver_failed reported, no driver process');
      return;
    }
    await plane.waitFor(step('start_agent', 'done'), 'start_agent done');
    progress('start_agent done for a loop run binding with a bundled skill');
    await plane.waitFor(m => m.t === 'ack' && m.seq === RUN_PROMPT_SEQ, 'run prompt acknowledgement');
    const ack = plane.messages.find(m => m.t === 'ack' && m.seq === RUN_PROMPT_SEQ);
    requireThat(ack.outcome === 'ok', `the run prompt was acknowledged ${ack.outcome}`);
    await plane.waitFor(m => m.t === 'events' && m.events.some(e => e.kind === 'turn.completed'), 'turn completed', { timeoutMs: 120000 });
    // A second delivery of the prompt would start a second turn; give it time to show itself.
    await new Promise(resolve => setTimeout(resolve, 3000));
    assertLoopRunDone(plane);
    progress('the run prompt ran once to turn.completed done with no approval request');
    const after = plane.messages.length;
    send({ t: 'commands', commands: [{ seq: 2, generation: GENERATION, kind: 'switch_driver', to: 'console', interrupt: false }] });
    const refused = await plane.waitFor(m => m.t === 'ack' && m.seq === 2, 'console switch acknowledgement', { after });
    requireThat(refused.outcome === 'failed', `the console switch was acknowledged ${refused.outcome}, not failed`);
    const record = JSON.parse(await docker(['exec', container, 'cat', '/run/wrapt/threadd/driver.json']));
    requireThat(record.driver === 'chat', `the driver is ${record.driver}, not chat, after the refused switch`);
    progress('the console switch is refused and the session stays in chat');
  } finally {
    await close();
  }
}

// ---- OS5c-2: the console of an OpenCode thread on the real threadd, offline ------------------------

// How often each text is in the thread, and how every turn ended. Pure, so node --test can run it.
export function assertOnce(events, texts) {
  const said = events.filter(e => e.kind === 'message.user' || e.kind === 'message.agent').map(e => e.data.text);
  for (const text of texts) {
    const count = said.filter(t => t === text).length;
    requireThat(count === 1, `"${text}" is ${count} times in the thread, not once`);
  }
  for (const { turn } of events.filter(e => e.kind === 'turn.started')) {
    const ends = events.filter(e => e.kind === 'turn.completed' && e.turn === turn).length;
    requireThat(ends === 1, `a turn has ${ends} ends, not one`);
  }
}

async function openCodeConsole(container) {
  const binding = { agent: 'opencode', model: 'anthropic/claude-sonnet-5-5', credential_type: 'anthropic_api_key', repos: false, driver: 'chat' };
  const stored = new Map(); // what the core keeps, over both connections
  const exec = args => docker(['exec', '-u', 'root', container, ...args]);
  const dev = args => docker(['exec', '-u', 'dev', '-w', '/data/workspace', container, ...args]);
  const progress = label => process.stdout.write(`  ok   - opencode-console ${label}\n`);
  const until = async (label, done, seconds = 60) => {
    for (const end = Date.now() + seconds * 1000; Date.now() < end; await new Promise(r => setTimeout(r, 250))) if (await done()) return;
    throw new Error(`timed out: ${label}`);
  };
  const tmux = (...args) => dev(['tmux', '-S', '/run/wrapt/tmux.sock', ...args]);
  const processes = async pattern => JSON.parse(await exec(['node', '-e', `
    const fs = require('node:fs');
    console.log(JSON.stringify(fs.readdirSync('/proc').filter(p => /^\\d+$/.test(p)).flatMap(pid => {
      try { return [[Number(pid), fs.readFileSync('/proc/' + pid + '/cmdline', 'utf8').replaceAll('\\0', ' ').trim()]]; } catch { return []; }
    })))`])).filter(([, line]) => pattern.test(line)).map(([pid]) => pid);
  const DRIVER = /agent-driver\/src\/main\.ts/;
  const OPENCODE = /^\S*opencode(\.exe)? /;

  let link, seq = 0;
  const connect = () => {
    link = openRelay(container, { binding });
    return link.plane.waitFor(m => m.t === 'hello', 'hello');
  };
  const events = () => {
    for (const event of link.plane.events) if (!stored.has(event.event_id)) stored.set(event.event_id, event);
    return [...stored.values()];
  };
  const has = (kind, test = () => true) => events().some(e => e.kind === kind && test(e));
  const answered = text => until(`the answer to "${text}"`, () => has('message.agent', e => e.data.text === `Answer to: ${text}`)
    && events().filter(e => e.kind === 'turn.started').every(s => has('turn.completed', e => e.turn === s.turn)));
  const command = async body => {
    const current = ++seq;
    link.send({ t: 'commands', commands: [{ seq: current, generation: GENERATION, ...body }] });
    const ack = await link.plane.waitFor(m => m.t === 'ack' && m.seq === current, `command ${body.kind}`);
    requireThat(ack.outcome === 'ok', `command ${body.kind} was not acknowledged ok`);
  };
  const say = async text => { await command({ kind: 'send', text, refs: [], interrupt: false }); await answered(text); };
  const record = async () => JSON.parse(await exec(['cat', '/run/wrapt/threadd/driver.json']));
  // Open: the terminal's own footer is there.
  const open = async () => {
    await command({ kind: 'switch_driver', to: 'console', interrupt: false });
    await until('the terminal', async () => /ctrl\+p/.test(await tmux('capture-pane', '-p', '-t', 'th-20:agent')), 90);
  };
  const type = async text => {
    await tmux('send-keys', '-t', 'th-20:agent', '-l', text);
    await new Promise(r => setTimeout(r, 400));
    await tmux('send-keys', '-t', 'th-20:agent', 'Enter');
    await until(`"${text}" in the thread`, () => has('message.user', e => e.origin === 'console' && e.data.text === text));
  };

  try {
    const hello = await connect();
    requireThat(hello.capabilities?.includes('opencode_console_v1'), 'the capability is not announced');
    // The console asked for in the machine's first moments: threadd waits until it can open it (OS5c-3 D5).
    await open();
    await command({ kind: 'switch_driver', to: 'chat', interrupt: false });
    await until('the chat has the agent', async () => (await record()).driver === 'chat');
    progress('a console asked for at once opens when the machine is ready');
    await link.plane.waitFor(m => m.t === 'steps' && m.steps.some(s => s.key === 'start_agent' && s.state === 'done'), 'agent started');
    // One tab at first: the agent's (OS5c-3 D3).
    const windows = (await tmux('list-windows', '-t', 'th-20', '-F', '#{window_name}')).trim().split('\n');
    requireThat(windows.join(',') === 'agent', `the windows at start are ${windows.join(', ')}, not only agent`);
    progress('the machine starts with the agent window only');
    await say('first from the chat');
    const conversation = (await record()).session_id;
    progress('the chat answers, and the machine says it has the console');

    await open();
    const pane = (await tmux('display-message', '-p', '-t', 'th-20:agent', '#{pane_pid}')).trim();
    const environment = (await dev(['cat', `/proc/${pane}/environ`])).split('\0').map(e => e.split('=')[0]);
    requireThat(environment.includes('OPENCODE_SERVER_PASSWORD') && !environment.some(e => /API_KEY|WRAPT_TOKEN|NONCE/.test(e)), 'the terminal has a secret of the account');
    await type('second from the console');
    await answered('second from the console');
    requireThat((await record()).session_id === conversation, 'the console has another conversation');
    progress('the terminal goes on with the conversation, without the account\'s key');

    await type('SLOW third');
    await command({ kind: 'switch_driver', to: 'chat', interrupt: true });
    requireThat(has('turn.completed', e => e.origin === 'console' && e.data.status === 'interrupted'), 'the turn was not interrupted');
    await say('fourth from the chat');
    progress('back to the chat in the middle of a turn');

    await open();
    await type('SLOW fifth');
    for (const pid of await processes(DRIVER)) await exec(['kill', '-9', String(pid)]);
    await until('the return to the chat', () => has('system', e => e.data.code === 'console.ended'));
    await say('sixth from the chat');
    progress('the driver killed in a turn: back to the chat');

    await open();
    await type('seventh from the console');
    await answered('seventh from the console');
    events();
    for (const pid of await processes(/^\S*wrapt-threadd serve/)) await exec(['kill', '-9', String(pid)]);
    await link.close();
    await exec(['rm', '-f', '/run/wrapt/threadd/control.sock']);
    await docker(['exec', '-d', '-u', 'root', '-e', 'LANG=C.UTF-8', container, 'sh', '-c', 'exec wrapt-threadd serve >>/tmp/threadd.log 2>&1']);
    await until('threadd is back', () => exec(['test', '-S', '/run/wrapt/threadd/control.sock']).then(() => true, () => false));
    Object.assign(binding, { driver: 'console', session_id: conversation, resume: true });
    await connect();
    await link.plane.waitFor(m => m.t === 'steps' && m.steps.some(s => s.key === 'start_agent' && s.state === 'done'), 'agent started again');
    requireThat((await record()).driver === 'chat', 'the chat has the agent after a restart, as for every agent');
    await open();
    await type('eighth from the console');
    await answered('eighth from the console');
    await command({ kind: 'switch_driver', to: 'chat', interrupt: false });
    await say('ninth from the chat');
    requireThat((await record()).session_id === conversation, 'the conversation changed');
    progress('threadd restarted while the console is open: the chat has the agent, the console opens again');

    // The core writes a message sent in the chat itself; threadd sends the answer.
    const answers = ['first from the chat', 'fourth from the chat', 'sixth from the chat', 'ninth from the chat', 'second from the console', 'seventh from the console', 'eighth from the console'];
    assertOnce(events(), answers.map(text => `Answer to: ${text}`).concat(answers.filter(text => text.endsWith('console')), 'SLOW third', 'SLOW fifth'));
    progress('every message is in the thread once, and every turn has one end');

    link.send({ t: 'shutdown', deadline_ms: 10000 });
    await link.plane.waitFor(m => m.t === 'stopped', 'shutdown stopped');
    await until('no process of OpenCode is left', async () => (await processes(OPENCODE)).length + (await processes(DRIVER)).length === 0, 20);
    progress('nothing is left after the end');
  } catch (error) {
    const said = events().slice(-15).map(e => `${e.origin} ${e.kind} ${e.data.code ?? e.data.status ?? ''} ${e.data.text ?? ''}`.trim().slice(0, 160));
    process.stderr.write(`the thread's last events:\n${redact(said.join('\n'))}\n`);
    throw error;
  } finally {
    await link?.close();
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  if (process.argv[2] === '--listen') {
    const port = Number(process.argv[3]);
    const path = process.argv[4];
    const server = createServer(socket => {
      appendFileSync(path, 'dial\n');
      socket.destroy();
    });
    server.listen(port, '127.0.0.1', () => writeFileSync(`${path}.ready`, 'ready\n'));
  } else if (process.argv[2] === '--loop-run') {
    try { await loopRun(process.argv[3], process.argv[4], process.argv[5]); }
    catch (error) { process.stderr.write(`loop-run: ${redact(error.message)}\n`); process.exitCode = 1; }
  } else if (process.argv[2] === '--opencode-console') {
    try { await openCodeConsole(process.argv[3]); }
    catch (error) { process.stderr.write(`opencode-console: ${redact(error.message)}\n`); process.exitCode = 1; }
  } else {
    try { await contract(process.argv[2], process.argv[3]); }
    catch (error) { process.stderr.write(`p-20: ${redact(error.message)}\n`); process.exitCode = 1; }
  }
}
