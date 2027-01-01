// The terminal of a thread, as the page uses it: opens one, types and reads the answers, also of a
// command that prints a lot. Then it kills the gateway of the server, lets the next one hang, restarts
// the server, and opens the terminal again each time: the shell in the thread's machine is still there.
// At last a second session of the same person is revoked while its terminal is open.
// Runs on the computer with Wrapt, for the step `terminal` of person.sh.
// Usage: WRAPT=<address> node terminal.mjs <TH-n> <folder>
//   <folder>/cookies, csrf      the session of the person: the cookie jar of curl and the CSRF token
//   <folder>/cookies-2, csrf-2  another session of the same person. It is revoked
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { setTimeout as sleep } from 'node:timers/promises';

const [thread, folder] = process.argv.slice(2);
const base = process.env.WRAPT ?? 'http://localhost:8080';
const session = (suffix) => ({
  Origin: base,
  'X-CSRF-Token': readFileSync(`${folder}/csrf${suffix}`, 'utf8').trim(),
  Cookie: readFileSync(`${folder}/cookies${suffix}`, 'utf8')
    .split('\n')
    .map((line) => line.replace(/^#HttpOnly_/, '').split('\t'))
    .filter((fields) => fields.length === 7)
    .map((fields) => `${fields[5]}=${fields[6]}`)
    .join('; '),
});
const [mine, other] = [session(''), session('-2')];
const PATIENCE = 120_000;

function fail(message) {
  console.error(`FAIL: ${message}`);
  process.exit(1);
}

const ask = (path, headers, options = {}) =>
  fetch(`${base}${path}`, {
    ...options,
    headers: { ...headers, 'Content-Type': 'application/json' },
  });
const askForTicket = (headers) =>
  ask(`/api/v1/threads/${thread}/console/ticket`, headers, {
    method: 'POST',
    body: '{"kind":"console"}',
  });

/** As the page: it asks again while the server or its gateway starts. */
async function ticket(headers) {
  for (const end = Date.now() + PATIENCE; ; await sleep(1000)) {
    const answer = await askForTicket(headers).catch((cause) => cause);
    if (answer.ok) return answer.json();
    const why = answer instanceof Error ? answer : `${answer.status} ${await answer.text()}`;
    if (answer.status < 500 || Date.now() > end) fail(`no ticket: ${why}`);
  }
}

class Terminal {
  text = '';
  frames = [];
  closed = false;

  /** As the page: it tries again while the machine of the thread is not connected yet. */
  static async open(headers = mine) {
    for (const end = Date.now() + PATIENCE; ; await sleep(500)) {
      const terminal = await Terminal.attempt(headers);
      const mode = () => terminal.frames.find((frame) => frame.t === 'mode');
      while (!terminal.closed && !mode() && Date.now() < end) await sleep(50);
      if (mode()?.readOnly) fail('the owner can only watch');
      if (mode()) {
        console.log('ok: the terminal is open');
        return terminal;
      }
      if (Date.now() > end) fail(`no terminal: ${JSON.stringify(terminal.frames)}`);
    }
  }

  static async attempt(headers) {
    const { url, ticket: value } = await ticket(headers);
    if (new URL(url).host !== new URL(base).host)
      fail(`the terminal is at another address: ${url}`);
    const terminal = new Terminal();
    const socket = new WebSocket(`${url}?ticket=${value}`, {
      protocols: ['harness.console.v1'],
      headers,
    });
    socket.binaryType = 'arraybuffer';
    terminal.socket = socket;
    socket.onmessage = ({ data }) => {
      if (typeof data === 'string') terminal.frames.push(JSON.parse(data));
      else terminal.text += new TextDecoder().decode(data);
    };
    socket.onopen = () => terminal.send({ t: 'resize', cols: 100, rows: 30 });
    socket.onclose = () => (terminal.closed = true);
    return terminal;
  }

  send(frame) {
    this.socket.send(JSON.stringify(frame));
  }

  type(text) {
    this.socket.send(new TextEncoder().encode(text));
  }

  async until(what, done) {
    for (const end = Date.now() + PATIENCE; !done(); await sleep(50)) {
      if (this.closed || Date.now() > end)
        fail(
          `not: ${what}. Frames: ${JSON.stringify(this.frames)}. Text: ${JSON.stringify(this.text.slice(-500))}`,
        );
    }
    console.log(`ok: ${what}`);
  }

  async frame(kind) {
    await this.until(`"${kind}" came`, () => this.frames.some((f) => f.t === kind));
    return this.frames.find((f) => f.t === kind);
  }
}

/** Ends the terminal from the outside and says how long the person still had it. */
async function ends(terminal, what, act) {
  const start = Date.now();
  act();
  while (!terminal.closed) {
    if (Date.now() - start > PATIENCE) fail(`the terminal stays open: ${what}`);
    await sleep(20);
  }
  console.log(`ok: ${what}, and the terminal ended after ${Date.now() - start} ms`);
}

let terminal = await Terminal.open();
terminal.send({ t: 'window_open' });
const { window } = await terminal.frame('selected');
terminal.type('echo "the answer is $((6 * 7))"\r');
await terminal.until('a command answers', () => terminal.text.includes('the answer is 42'));
terminal.type('seq 1000000; echo "printed $((1000 * 1000)) lines"\r');
await terminal.until('a command prints a lot', () => terminal.text.includes('printed 1000000'));

const sudo = (...command) =>
  execFileSync('sudo', command, { stdio: ['ignore', 'pipe', 'inherit'] });
let turn = 0;
async function comesBack() {
  turn += 1;
  terminal = await Terminal.open();
  terminal.send({ t: 'window', name: window });
  await terminal.until('the same shell is there', () => terminal.text.includes('printed 1000000'));
  terminal.type(`echo "again $((${turn} * 111))"\r`);
  await terminal.until('it answers', () => terminal.text.includes(`again ${turn * 111}`));
}
await ends(terminal, 'the gateway was killed', () => sudo('pkill', '-KILL', '-x', 'wrapt-gateway'));
if (!(await ask('/api/health/ready', {})).ok) fail('Wrapt went down with the gateway');
await comesBack();
await ends(terminal, 'the gateway hung', () => sudo('pkill', '-STOP', '-x', 'wrapt-gateway'));
await comesBack();
await ends(terminal, 'the server restarted', () =>
  sudo('docker', 'compose', '-p', 'workplace', 'restart', 'server'),
);
await comesBack();

const second = await Terminal.open(other);
const { items } = await (await ask('/api/v1/me/sessions', other)).json();
const { id } = items.find((item) => item.current);
let revoked;
await ends(second, 'the session was revoked', () => {
  revoked = ask(`/api/v1/me/sessions/${id}`, mine, { method: 'DELETE' });
});
if (!(await revoked).ok) fail('the session could not be revoked');
const refused = (await askForTicket(other)).status;
if (refused !== 401) fail(`a revoked session gets a ticket: ${refused}`);
terminal.type('echo "still $((3 * 333))"\r');
await terminal.until('the other session goes on', () => terminal.text.includes('still 999'));
terminal.socket.close();
