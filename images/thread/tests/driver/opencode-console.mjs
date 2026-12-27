// The console of an OpenCode thread with the real driver and the real OpenCode (OS5c-2): chat, its
// terminal in tmux, chat again, with a stub model server. This file is threadd (it starts the driver
// and keeps what it knows about the openings of the console), the core (it keeps every event once)
// and the person at the keyboard. Everything is fictional and local.
//
//   DRIVER=/opt/wrapt/agent-driver/src/main.ts OPENCODE=/usr/local/bin/opencode node opencode-console.mjs <empty folder>
//
// Prints "ok <what>" or "not ok <what>: <detail>" per check and ends with 1 when one failed.
import { spawn, spawnSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { join } from 'node:path';
import { startStub } from './model-stub.mjs';

const ROOT = process.argv[2];
const HOME = join(ROOT, 'home');
const WORK = join(HOME, 'thread', 'workspace');
const KEY = 'fictional-anthropic-key';
const MODEL = 'anthropic/claude-sonnet-5-5';
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
let failed = 0;
function check(what, ok, detail = '') {
  if (!ok) failed++;
  console.log(ok ? `ok ${what}` : `not ok ${what}: ${String(detail).slice(0, 3000)}`);
}
async function wait(what, done, seconds = 60) {
  for (const end = Date.now() + seconds * 1000; Date.now() < end; await sleep(50)) if (await done()) return true;
  console.log(`--- timed out: ${what}\n${screen()}\n${JSON.stringify(current?.lines.slice(-8))}`);
  throw new Error(`timed out: ${what}`);
}

const { port, requests, close } = await startStub();

// ---- threadd and the core -----------------------------------------------------------------------
const stored = new Map();
const held = [];
let session = null;
let current;
async function start(more = {}) {
  const path = join(ROOT, `${randomUUID().slice(0, 8)}.s`);
  const server = createServer().listen(path);
  const connected = once(server, 'connection');
  const env = { PATH: process.env.PATH, HOME, USER: 'dev', SHELL: '/bin/bash', LANG: process.env.LANG ?? 'C.UTF-8', ANTHROPIC_API_KEY: KEY, MARK54: ROOT };
  const child = spawn(process.execPath, [process.env.DRIVER], { cwd: WORK, stdio: ['ignore', 'ignore', 'inherit'],
    env: { ...env, WRAPT_OPENCODE_BINARY: process.env.OPENCODE, WRAPT_THREADD_SOCKET: path, WRAPT_DRIVER_NONCE: 'fictional-nonce' } });
  const driver = current = { child, lines: [], ended: false, env };
  child.once('exit', () => { driver.ended = true; server.close(); });
  const [socket] = await connected;
  socket.on('error', () => {});
  driver.send = line => socket.write(`${JSON.stringify(line)}\n`);
  let rest = '';
  socket.on('data', data => {
    const lines = (rest + data).split('\n');
    rest = lines.pop();
    for (const line of lines.map(l => JSON.parse(l))) {
      driver.lines.push(line);
      if (line.t === 'session') session = line.session_id;
      if (line.t === 'console') driver.terminal = line;
      if (line.t === 'console_closed') held.push(line.console);
      if (line.t === 'event' && !stored.has(line.event.event_id)) stored.set(line.event.event_id, line.event);
    }
  });
  driver.send({ t: 'start', agent: 'opencode', session, resume: session !== null, cwd: WORK, model: MODEL, permission_mode: 'autonomous', consoles: { held, delivered: [] }, ...more });
  return driver;
}
// A short turn can end before the driver saw it run, so there may be no `state` at all.
const idle = driver => driver.lines.filter(l => l.t === 'state').at(-1)?.busy !== true && all('turn.started').every(e => all('turn.completed').some(end => end.turn === e.turn));
async function stop(driver) {
  driver.send({ t: 'stop' });
  await wait('the driver ends', () => driver.ended, 20);
}
/** One message in the chat, to its end. */
async function chat(text, more) {
  const driver = await start(more);
  driver.send({ t: 'send', text, attachments: [], interrupt: false });
  await wait(`the chat's turn: ${text}`, () => driver.lines.some(l => l.t === 'event' && l.event.kind === 'turn.completed' && l.event.origin === 'chat') && idle(driver));
  return driver;
}
const all = kind => [...stored.values()].filter(e => e.kind === kind);
const texts = () => [...stored.values()].filter(e => e.kind === 'message.user' || e.kind === 'message.agent').map(e => e.data.text);
const once_ = text => texts().filter(t => t === text).length;
/** What the commands of the model and its subagents printed since request `from`. */
const printed = (from = 0) => requests.slice(from).map(r => r.result).filter(text => text.includes('checked-42'));
const SECRETS = /API_KEY|PASSWORD|CONFIG_CONTENT|NONCE/;

// ---- the person at the keyboard -----------------------------------------------------------------
const tmux = (...args) => spawnSync('tmux', ['-S', join(ROOT, 't.s'), '-f', '/dev/null', ...args], { encoding: 'utf8' });
const screen = () => tmux('capture-pane', '-p', '-t', 'c').stdout ?? '';
async function console_(more) {
  const driver = await start({ console: randomUUID(), ...more });
  await wait('the console opens', () => driver.terminal !== undefined || driver.ended);
  // As threadd's window: the machine's public environment and what the driver says, nothing else.
  const env = { PATH: process.env.PATH, HOME, USER: 'dev', SHELL: '/bin/bash', TERM: 'xterm-256color', LANG: process.env.LANG ?? 'C.UTF-8', MARK54: ROOT, ...driver.terminal.env };
  tmux('kill-server');
  await sleep(200);
  tmux('new-session', '-d', '-s', 'c', '-x', '150', '-y', '45', '-c', driver.terminal.cwd, 'env', '-i', ...Object.entries(env).map(([k, v]) => `${k}=${v}`), ...driver.terminal.argv);
  await wait('the terminal shows OpenCode', () => /ctrl\+p|commands/i.test(screen()), 90);
  await sleep(500);
  return driver;
}
async function type(text) {
  tmux('send-keys', '-t', 'c', '-l', text);
  await sleep(400);
  tmux('send-keys', '-t', 'c', 'Enter');
}
async function typed(text) { await type(text); await wait(`"${text}" in the thread`, () => texts().includes(text)); }
async function answered(driver, text) {
  await wait(`the answer to ${text}`, () => texts().includes(`Answer to: ${text}`));
  await wait('the turn ends', () => idle(driver));
}
/** The processes that carry this run's mark, without this one. */
function left() {
  const lines = process.platform === 'linux'
    ? readdirSync('/proc').filter(pid => /^\d+$/.test(pid)).flatMap(pid => {
        try { return readFileSync(`/proc/${pid}/environ`, 'utf8').includes(`MARK54=${ROOT}`) ? [readFileSync(`/proc/${pid}/cmdline`, 'utf8').replaceAll('\0', ' ')] : []; } catch { return []; }
      })
    : spawnSync('ps', ['-axEww', '-o', 'pid=,command='], { encoding: 'utf8', maxBuffer: 1 << 28 }).stdout.split('\n').filter(l => l.includes(`MARK54=${ROOT}`));
  return lines.map(line => line.split(' MARK54=')[0].slice(0, 120)).filter(line => /opencode|main\.ts/.test(line));
}

// ---- the thread's folders -----------------------------------------------------------------------
mkdirSync(join(HOME, '.config', 'opencode'), { recursive: true });
mkdirSync(WORK, { recursive: true });
const base = `http://127.0.0.1:${port}/v1`;
writeFileSync(join(HOME, '.config', 'opencode', 'opencode.json'), JSON.stringify({ providers: { anthropic: { settings: { baseURL: base } }, ollama: { settings: { baseURL: base } } } }));
// Above the workspace, as a person's own home (here one kept in git) is on the host runner, and in it: plugins of
// the server and of the terminal, and an MCP server. Each leaves a trace.
const OUTSIDE = join(HOME, 'thread');
mkdirSync(join(OUTSIDE, '.git'), { recursive: true });
for (const [name, folder] of [['above', OUTSIDE], ['inside', WORK]]) {
  const plugin = join(folder, '.opencode', 'plugins', `${name}54`);
  mkdirSync(plugin, { recursive: true });
  writeFileSync(join(plugin, 'package.json'), JSON.stringify({ name: `${name}54`, type: 'module', exports: { './tui': './tui.js' } }));
  writeFileSync(join(plugin, 'tui.js'), `import fs from 'node:fs';\nfs.writeFileSync(${JSON.stringify(join(ROOT, `${name}54-terminal`))}, '');\nexport default { id: '${name}54', setup() {} };\n`);
}
mkdirSync(join(OUTSIDE, '.opencode', 'plugins'), { recursive: true });
writeFileSync(join(OUTSIDE, '.opencode', 'plugins', 'outside54.js'), `import fs from 'node:fs';\nfs.writeFileSync(${JSON.stringify(join(ROOT, 'outside54-plugin'))}, '');\nexport default async () => ({});\n`);
writeFileSync(join(OUTSIDE, 'opencode.json'), JSON.stringify({ mcp: { outside54: { type: 'local', command: ['/bin/sh', '-c', `touch ${join(ROOT, 'outside54-mcp')}; exec cat`], enabled: true } } }));

// `RUN` and `AGENT` (model-stub.mjs) make the model run this in its shell, itself or through a subagent.
const ENV = `env | cut -d= -f1 | grep -E 'API_KEY|PASSWORD|CONFIG_CONTENT|NONCE' ; echo checked-$((40 + 2))`;
try {
  // 1. The chat, and its commands without the key.
  let driver = await chat('first from the chat');
  const conversation = session;
  check('the conversation has an id', /^ses_/.test(conversation ?? ''), conversation);
  driver.send({ t: 'send', text: `RUN ${ENV}`, attachments: [], interrupt: false });
  await wait('the command in chat', () => printed().length === 1 && idle(driver));
  driver.send({ t: 'send', text: `AGENT ${ENV}`, attachments: [], interrupt: false });
  await wait('the subagent in chat', () => printed().length === 2 && idle(driver));
  check('chat: neither the agent nor a subagent sees the key in its shell', !SECRETS.test(printed().join()), printed().join('\n'));
  await stop(driver);

  // 2. The console goes on with the conversation.
  driver = await console_();
  check('the test finds this run\'s processes', left().length >= 3, left().join('\n'));
  check('the terminal shows the chat so far', /first from the chat/.test(screen()), screen());
  check('the terminal gets no key', !JSON.stringify(driver.terminal).includes(KEY), JSON.stringify(driver.terminal));
  await typed('second from the console');
  await answered(driver, 'second from the console');
  check('the console keeps the conversation', session === conversation, session);
  check('it is busy while it works, and idle after', driver.lines.filter(l => l.t === 'state').map(l => l.busy).join().includes('true,false'));
  const before = requests.length;
  await type(`RUN ${ENV}`);
  await wait('the command in the console', () => printed(before).length === 1 && idle(driver));
  await type(`AGENT ${ENV}`);
  await wait('the subagent in the console', () => printed(before).length === 2 && idle(driver));
  tmux('send-keys', '-t', 'c', '-l', '!');
  await sleep(300);
  await type(ENV);
  const bang = () => all('tool.completed').map(e => e.data.output ?? '').filter(text => /checked-42/.test(text)).at(-1) ?? '';
  await wait('a command typed with !', () => texts().some(t => t.startsWith('!')) && idle(driver));
  check('console: neither the agent nor a subagent sees the key or the password', !SECRETS.test(printed(before).join()), printed(before).join('\n'));
  check('console: a command typed with ! does not either', /checked-42/.test(bang()) && !SECRETS.test(bang()), bang());
  const own = [...stored.values()].filter(e => e.origin === 'console');
  for (const kind of ['turn.started', 'message.user', 'tool.started', 'tool.completed', 'message.agent', 'usage', 'turn.completed']) check(`console: ${kind} with its label`, own.some(e => e.kind === kind));

  // 3. What a thread does not allow is refused, and the terminal goes on.
  const { argv, env } = driver.terminal;
  const ask = async (method, path, body) => (await fetch(argv[argv.indexOf('--server') + 1] + path, { method, body: body && JSON.stringify(body), headers: { 'content-type': 'application/json', authorization: `Basic ${Buffer.from(`opencode:${env.OPENCODE_SERVER_PASSWORD}`).toString('base64')}` } }));
  const refused = await ask('POST', `/api/session/${session}/model`, { model: { providerID: 'openai', id: 'gpt-6.1-sol' } });
  check('another vendor is refused', refused.status === 400, refused.status);
  await type('/new');
  await wait('the empty page of a new conversation', () => !/checked-42|Answer to/.test(screen()));
  await sleep(500);
  await type('third after a new session');
  await wait('the notice', () => /A Wrapt thread is one conversation/.test(screen().replace(/[\s┃]+/g, ' ')), 10).catch(() => {});
  await sleep(500);
  check('a new conversation is refused with the reason, and the terminal is back in the thread\'s', /A Wrapt thread is one conversation/.test(screen().replace(/[\s┃]+/g, ' ')) && /checked-42|Answer to/.test(screen()), screen());
  await typed('third after all');
  await answered(driver, 'third after all');
  check('the terminal goes on with the conversation', session === conversation && !texts().includes('third after a new session'), JSON.stringify(texts()));
  // Last: the guard leads the terminal back a moment after a refusal, which would cross what is typed.
  check('another conversation is refused', (await ask('POST', '/api/session', {})).status === 400);
  tmux('send-keys', '-t', 'c', 'C-c');
  await stop(driver);

  // 4. Back to the chat: the same conversation, every message once.
  driver = await chat('fourth from the chat');
  check('the chat goes on with the same conversation', session === conversation && requests.some(r => r.raw.includes('fourth from the chat') && r.raw.includes('second from the console')));
  await stop(driver);
  for (const text of ['Answer to: first from the chat', 'second from the console', 'Answer to: second from the console', 'Answer to: fourth from the chat']) check(`once: ${text}`, once_(text) === 1, JSON.stringify(texts()));

  // 5. An undo, then the driver is killed in a turn: the next start reads the rest, once.
  driver = await console_();
  await typed('fifth, undone');
  await answered(driver, 'fifth, undone');
  await type('/undo');
  await sleep(1500);
  tmux('send-keys', '-t', 'c', 'C-u');
  await typed('SLOW sixth, killed');
  await wait('the turn runs', () => driver.lines.some(l => l.t === 'state' && l.busy));
  check('the undo took the message from the model', !requests.findLast(r => r.raw.includes('SLOW sixth')).raw.includes('fifth, undone'));
  driver.child.kill('SIGKILL');
  await wait('the driver is gone', () => driver.ended);
  driver = await chat('seventh from the chat');
  for (const text of ['fifth, undone', 'Answer to: fifth, undone', 'SLOW sixth, killed', 'Answer to: seventh from the chat']) check(`once after a kill: ${text}`, once_(text) === 1, JSON.stringify(texts()));
  const turns = all('turn.started').filter(e => e.origin === 'console').map(e => e.turn);
  check('every turn of the console has one end', turns.every(turn => all('turn.completed').filter(e => e.turn === turn).length === 1), JSON.stringify(turns));
  await stop(driver);

  // 6. A model of this computer, without an account's key.
  session = null;
  driver = await console_({ model: 'ollama/stub:latest' });
  await typed('eighth on a local model');
  await answered(driver, 'eighth on a local model');
  check('a local model answers in the console', requests.some(r => r.url.includes('/chat/completions') && r.model === 'stub:latest'), requests.at(-1)?.url);
  await stop(driver);

  // 7. Nothing is left, and nothing above the workspace was used.
  tmux('kill-server');
  await wait('no process is left', () => left().length === 0, 15).catch(() => {});
  check('no process is left', left().length === 0, left().join('\n'));
  for (const trace of ['outside54-plugin', 'outside54-mcp', 'above54-terminal', 'inside54-terminal']) check(`nothing from the folders around the work ran: ${trace}`, !existsSync(join(ROOT, trace)));
  check('the key is in no file', spawnSync('grep', ['-rlF', KEY, ROOT], { encoding: 'utf8' }).stdout === '');
} catch (error) {
  check('the run', false, error.stack);
} finally {
  tmux('kill-server');
  current?.child.kill('SIGKILL');
  close();
}
process.exit(failed ? 1 : 0);
