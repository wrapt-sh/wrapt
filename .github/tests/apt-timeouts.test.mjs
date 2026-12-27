// Static check that every apt-get step on a GitHub-hosted runner is time-bounded and retried,
// plus a unit test of the retry script with fake sudo, apt-get and
// dpkg. Node built-ins only. Run: node --test .github/tests/apt-timeouts.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { accessSync, chmodSync, constants, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const dir = join(root, 'workflows');
const script = join(root, 'scripts', 'apt-retry.sh');
// images-thread.yml and the image Dockerfiles have their own apt retry loop.
const files = readdirSync(dir).filter((f) => f.endsWith('.yml') && f !== 'images-thread.yml').sort();

// Steps of a workflow: `      - ` list items under a job's `steps:`; each runs to the next item.
function steps(text) {
  const out = [];
  let cur = null;
  let inSteps = false;
  for (const line of text.split('\n')) {
    if (/^ {4}steps:\s*$/.test(line)) inSteps = true;
    else if (/^ {0,4}\S/.test(line) && !/^ {0,4}#/.test(line)) inSteps = false;
    if (inSteps && /^ {6}- /.test(line)) {
      cur = [];
      out.push(cur);
    } else if (!inSteps) {
      cur = null;
    }
    if (cur) cur.push(line);
  }
  return out.map((l) => l.join('\n'));
}
const code = (s) => s.split('\n').filter((l) => !/^\s*(#|(- )?name:)/.test(l));
const apt = /(^|[\s;&|("])apt(-get)?\s|apt-retry\.sh/;

for (const f of files) {
  test(`${f}: every apt step has a step timeout, and downloads go through apt-retry.sh`, () => {
    for (const s of steps(readFileSync(join(dir, f), 'utf8'))) {
      const lines = code(s);
      if (!lines.some((l) => apt.test(l))) continue;
      const name = /name:\s*(.+)/.exec(s)?.[1] ?? s.slice(0, 60);
      assert.match(lines.join('\n'), /^\s+timeout-minutes:\s*\d+\s*$/m, `${f}: step "${name}" has no timeout-minutes`);
      for (const l of lines) {
        assert.ok(!/\bapt(-get)?\s+(-o\s+\S+\s+|-\S+\s+)*(update|install)\b/.test(l), `${f}: step "${name}" calls apt directly: ${l.trim()}`);
      }
    }
  });
}

test('threads-remote lint job budget covers its apt steps', () => {
  const text = readFileSync(join(dir, 'threads-remote.yml'), 'utf8');
  const m = /^ {2}lint:\n(?:.*\n)*?\s+timeout-minutes:\s*(\d+)/m.exec(text);
  assert.ok(m && Number(m[1]) >= 55, 'lint job timeout-minutes is at least two worst-case apt steps');
});

test('workflows that call apt-retry.sh list it in their pull_request and push path filters', () => {
  for (const f of ['desktop.yml', 'threads-remote.yml']) {
    const text = readFileSync(join(dir, f), 'utf8');
    for (const ev of ['pull_request', 'push']) {
      const m = new RegExp(`^  ${ev}:\\n(?:(?!^  \\S).*\\n)*`, 'm').exec(text);
      assert.ok(m, `${f}: ${ev} trigger`);
      assert.match(m[0], /\.github\/scripts\/apt-retry\.sh/, `${f}: ${ev} paths name the script`);
    }
  }
});

test('the direct-apt check catches the original commands with option values', () => {
  const orig = 'sudo apt-get -o Acquire::Retries=5 install -y -q tmux openssh-server';
  assert.ok(/\bapt(-get)?\s+(-o\s+\S+\s+|-\S+\s+)*(update|install)\b/.test(orig));
});

test('apt-retry.sh keeps apt retries, sets stall limits and wraps attempts in timeout', () => {
  accessSync(script, constants.X_OK);
  const t = readFileSync(script, 'utf8');
  assert.match(t, /Acquire::Retries=5/);
  assert.match(t, /Acquire::http::Timeout=/);
  assert.match(t, /Acquire::https::Timeout=/);
  assert.match(t, /Dpkg::Use-Pty=0/, 'dpkg stays in the timeout process group');
  assert.match(t, /timeout --kill-after=\S+ .*apt-get/);
});

// Fake sudo (runs its arguments), apt-get and dpkg that log calls. FAKE_MODE: ok | fail | failtwice | hang.
function run(args, env = {}) {
  const bin = mkdtempSync(join(tmpdir(), 'apt-retry-'));
  const log = join(bin, 'calls.log');
  const mk = (name, body) => {
    writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`);
    chmodSync(join(bin, name), 0o755);
  };
  mk('sudo', 'exec "$@"');
  mk(
    'apt-get',
    `echo "apt-get $*" >> "${log}"
n=$(grep -c '^apt-get' "${log}")
case "$FAKE_MODE" in
  ok) exit 0 ;;
  fail) exit 100 ;;
  failtwice) [ "$n" -ge 3 ] && exit 0 || exit 100 ;;
  hang) [ "$n" -ge 3 ] && exit 0 || exec sleep 30 ;;
  child) if [ "$n" -ge 3 ]; then exit 0; fi; sh -c 'echo $$ >> "'"${log}"'.child; exec sleep 30' & wait ;;
esac`,
  );
  mk('dpkg', `echo "dpkg $*" >> "${log}"\n[ "$FAKE_DPKG" = hang ] && exec sleep 30\nexit 0`);
  const r = spawnSync('bash', [script, ...args], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, APT_RETRY_PAUSE: '0', APT_RETRY_TIMEOUT_UNIT: 's', ...env },
    encoding: 'utf8',
    timeout: 60000,
  });
  let calls = [];
  try {
    calls = readFileSync(log, 'utf8').trim().split('\n').filter(Boolean);
  } catch {
    /* no calls */
  }
  let leftover = 0;
  try {
    for (const pid of readFileSync(`${log}.child`, 'utf8').trim().split('\n').filter(Boolean)) {
      try {
        process.kill(Number(pid), 0);
        leftover += 1;
      } catch {
        /* gone */
      }
    }
  } catch {
    /* no children */
  }
  return { status: r.status, calls, leftover, out: r.stdout + r.stderr };
}
const aptCalls = (r) => r.calls.filter((c) => c.startsWith('apt-get'));

test('apt-retry.sh: first attempt succeeds, one call with stall limits and retries', () => {
  const r = run(['2', 'update', '-q'], { FAKE_MODE: 'ok' });
  assert.equal(r.status, 0);
  assert.equal(aptCalls(r).length, 1);
  assert.match(r.calls[0], /Acquire::Retries=5 .*Acquire::http::Timeout=\d+ .*Acquire::https::Timeout=\d+ .*Dpkg::Use-Pty=0 update -q/);
});

test('apt-retry.sh: fails twice, succeeds on the third attempt', () => {
  const r = run(['2', 'install', '-y', 'tmux'], { FAKE_MODE: 'failtwice' });
  assert.equal(r.status, 0);
  assert.equal(aptCalls(r).length, 3);
});

test('apt-retry.sh: always failing stops after 3 attempts with the last status', () => {
  const r = run(['2', 'install', '-y', 'nosuchpackage'], { FAKE_MODE: 'fail' });
  assert.equal(r.status, 100);
  assert.equal(aptCalls(r).length, 3);
});

test('apt-retry.sh: a hanging apt-get is cut by the timeout and retried', () => {
  const r = run(['1', 'update'], { FAKE_MODE: 'hang', APT_RETRY_KILL_AFTER: '1s' });
  assert.equal(r.status, 0);
  assert.equal(aptCalls(r).length, 3);
});

test('apt-retry.sh: a timed-out install recovers dpkg under its own timeout, and a hanging dpkg does not block the retry', () => {
  const r = run(['1', 'install', '-y', 'tmux'], { FAKE_MODE: 'hang', FAKE_DPKG: 'hang', APT_RETRY_KILL_AFTER: '1s', APT_RETRY_RECOVERY: '1' });
  assert.equal(r.status, 0);
  assert.equal(aptCalls(r).length, 3);
  assert.ok(r.calls.some((c) => c.startsWith('dpkg --configure -a')), 'dpkg --configure -a ran');
});

test('apt-retry.sh: a hanging installer child dies with the timed-out apt-get and releases the lock', () => {
  const r = run(['1', 'install', '-y', 'tmux'], { FAKE_MODE: 'child', APT_RETRY_KILL_AFTER: '1s' });
  assert.equal(r.status, 0);
  assert.ok(aptCalls(r).every((c) => c.includes('Dpkg::Use-Pty=0')), 'every attempt disables the dpkg pty');
  assert.equal(r.leftover, 0, 'no installer child survives');
});
