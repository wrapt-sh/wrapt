// Static check of the sccache setup in the CI workflows (the GitHub
// Actions cache backend, no S3). Node built-ins only. Run: node --test .github/tests/sccache.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const dir = join(dirname(fileURLToPath(import.meta.url)), '..', 'workflows');
const script = join(dir, '..', 'scripts', 'start-sccache.sh');
const read = (f) => readFileSync(join(dir, f), 'utf8');

// The jobs of the cheap tier, which run on every push and compile the same crates again. The build
// jobs of the full tier restore one packed entry instead (rust-deps.test.mjs): with sccache in each
// of them a run exceeded GitHub's 1,500 cache requests a minute.
const jobs = {
  'ci.yml': ['fast-lint', 'clippy'],
};

// The text of a top-level job: from `  <name>:` to the next job (two-space key) or the end.
function jobText(text, name) {
  const lines = text.split('\n');
  const start = lines.findIndex((l) => l === `  ${name}:`);
  if (start < 0) return null;
  let end = lines.length;
  for (let i = start + 1; i < lines.length; i += 1) {
    if (/^ {2}[A-Za-z0-9_-]+:\s*$/.test(lines[i])) {
      end = i;
      break;
    }
  }
  return lines.slice(start, end).join('\n');
}

// Steps of a job: `      - ` list items; each runs to the next item.
function steps(job) {
  const out = [];
  let cur = null;
  for (const line of job.split('\n')) {
    if (/^ {6}- /.test(line)) {
      cur = [];
      out.push(cur);
    }
    if (cur) cur.push(line);
  }
  return out.map((l) => l.join('\n'));
}

const installRe = /uses:\s*taiki-e\/install-action@([0-9a-f]{40})/;

for (const [file, names] of Object.entries(jobs)) {
  for (const name of names) {
    test(`${file} ${name} uses sccache with the GitHub Actions cache`, () => {
      const job = jobText(read(file), name);
      assert.ok(job, `job ${name} not found`);
      assert.match(job, /^ {6}RUSTC_WRAPPER: sccache$/m, 'RUSTC_WRAPPER: sccache in the job env');
      assert.match(job, /^ {6}SCCACHE_GHA_ENABLED: "true"$/m, 'SCCACHE_GHA_ENABLED: "true" in the job env');
      // The server exits after 10 idle minutes and its statistics reset; the test jobs idle in tests after compiling.
      assert.match(job, /^ {6}SCCACHE_IDLE_TIMEOUT: "0"$/m, 'SCCACHE_IDLE_TIMEOUT: "0" so --show-stats reports the whole job');

      const all = steps(job);
      const idx = all.findIndex((s) => installRe.test(s) && /tool:\s*sccache@\d+\.\d+\.\d+\s*$/m.test(s));
      assert.ok(idx >= 0, 'sccache@x.y.z install step');
      const [first, pause, final] = [all[idx], all[idx + 1], all[idx + 2]];
      const id = /^\s*(?:- )?id:\s*(\S+)/m.exec(first)?.[1];
      assert.ok(id, 'first install has an id');
      assert.match(first, /continue-on-error:\s*true/, 'first install has continue-on-error');
      const guard = `if: steps.${id}.outcome == 'failure'`;
      assert.ok(pause?.includes(guard) && /run:\s*sleep\s+\d+/.test(pause), 'step 2 is a sleep under the failure guard');
      assert.ok(final && installRe.test(final) && final.includes(guard), 'step 3 is the final install under the failure guard');
      assert.ok(!/continue-on-error/.test(final), 'the final install has no continue-on-error');
      assert.equal(/tool:\s*(\S+)/.exec(first)[1], /tool:\s*(\S+)/.exec(final)[1], 'same tool');

      const exportIdx = all.findIndex((s) => /ACTIONS_CACHE_URL/.test(s) && /ACTIONS_RESULTS_URL/.test(s) && /ACTIONS_RUNTIME_TOKEN/.test(s) && /exportVariable/.test(s));
      assert.match(all[exportIdx] ?? '', /exportVariable\('ACTIONS_CACHE_SERVICE_V2', 'true'\)/, 'the Actions cache service v2 is enabled (the v1 endpoint is gone)');
      assert.ok(exportIdx > idx + 2, 'the Actions cache credentials are exported after the install');

      const firstCargo = all.findIndex((s, i) => i !== idx && /(^|\s)cargo\s/.test(s.replace(/^\s*#.*$/gm, '')));
      assert.ok(firstCargo < 0 || firstCargo > exportIdx, 'no cargo command runs before sccache is set up');

      // A failed start is not a build failure: the server starts explicitly, with a retry, before the first compile;
      // when it cannot start the script warns and blanks RUSTC_WRAPPER for the later steps.
      const startIdx = all.findIndex((s) => /bash \.github\/scripts\/start-sccache\.sh/.test(s.replace(/^\s*#.*$/gm, '')));
      assert.ok(startIdx > exportIdx, 'the guarded sccache start step runs after the credentials export');
      assert.ok(firstCargo < 0 || firstCargo > startIdx, 'no cargo command runs before the sccache start step');
      const startId = /^\s*(?:- )?id:\s*(\S+)/m.exec(all[startIdx])?.[1];
      assert.ok(startId, 'the start step has an id');
      assert.ok(!/continue-on-error/.test(all[startIdx]), 'the start step handles its own failure');

      const stats = all.find((s) => /sccache --show-stats/.test(s));
      assert.ok(stats, 'a statistics step');
      assert.match(stats, new RegExp(`^\\s*(?:- )?if:\\s*always\\(\\) && steps\\.${startId}\\.outputs\\.enabled != 'false'\\s*$`, 'm'), 'sccache --show-stats runs under always() unless the start step turned sccache off');
      assert.match(stats, /sccache --show-stats \|\| /, 'the statistics step does not fail the job');
    });
  }
}

test('every job that sets RUSTC_WRAPPER is in the checked list', () => {
  const listed = new Set(Object.entries(jobs).flatMap(([f, ns]) => ns.map((n) => `${f}:${n}`)));
  const found = [];
  for (const f of readdirSync(dir).filter((x) => x.endsWith('.yml'))) {
    let current = null;
    for (const line of read(f).split('\n')) {
      const m = /^ {2}([A-Za-z0-9_-]+):\s*$/.exec(line);
      if (m) current = m[1];
      if (/^\s*RUSTC_WRAPPER:/.test(line) && current) found.push(`${f}:${current}`);
    }
  }
  assert.deepEqual(found.filter((x) => !listed.has(x)), [], 'jobs with RUSTC_WRAPPER missing from the check');
});

test('no workflow uses an S3 sccache backend', () => {
  const bad = [];
  for (const f of readdirSync(dir).filter((x) => x.endsWith('.yml'))) {
    read(f).split('\n').forEach((line, i) => {
      if (/^\s*#/.test(line)) return;
      if (/SCCACHE_(BUCKET|REGION|ENDPOINT|S3_\w+|AWS_\w+)/.test(line)) bad.push(`${f}:${i + 1}: ${line.trim()}`);
    });
  }
  assert.deepEqual(bad, []);
});

test('the e2e playwright job has a 25-minute safety limit', () => {
  const job = jobText(read('e2e.yml'), 'playwright');
  assert.match(job, /^ {4}timeout-minutes: 25$/m);
});

// The start script, run against a fake `sccache` on PATH.
function runStart(fakeBody, extraEnv = {}) {
  const tmp = mkdtempSync(join(tmpdir(), 'sccache-start-'));
  const bin = join(tmp, 'bin');
  spawnSync('mkdir', ['-p', bin]);
  writeFileSync(join(bin, 'sccache'), `#!/usr/bin/env bash\n${fakeBody}\n`);
  chmodSync(join(bin, 'sccache'), 0o755);
  const envFile = join(tmp, 'github_env');
  const outFile = join(tmp, 'github_output');
  writeFileSync(envFile, '');
  writeFileSync(outFile, '');
  const r = spawnSync('bash', [script], {
    encoding: 'utf8',
    timeout: 20000, // the script's own bounds are far shorter; a hang fails the test (status null)
    env: { PATH: `${bin}:${process.env.PATH}`, GITHUB_ENV: envFile, GITHUB_OUTPUT: outFile, SCCACHE_START_PAUSE: '0', ...extraEnv, CALLS: join(tmp, 'calls') },
  });
  const calls = readFileSync(join(tmp, 'calls'), 'utf8').split('\n').filter(Boolean);
  return { r, calls, env: readFileSync(envFile, 'utf8'), out: readFileSync(outFile, 'utf8') };
}

test('start-sccache.sh: a start that always fails warns, retries, and blanks RUSTC_WRAPPER', () => {
  const { r, calls, env, out } = runStart('echo "$1" >> "$CALLS"; [ "$1" = "--stop-server" ] && exit 0; exit 1');
  assert.equal(r.status, 0, r.stderr);
  assert.equal(calls.filter((c) => c === '--start-server').length, 3, 'three start attempts');
  assert.match(r.stdout, /^::warning::sccache could not start/m);
  assert.match(env, /^RUSTC_WRAPPER=$/m);
  assert.match(out, /^enabled=false$/m);
});

test('start-sccache.sh: a start that works once is kept, and RUSTC_WRAPPER stays', () => {
  const { r, calls, env, out } = runStart('echo "$1" >> "$CALLS"; exit 0');
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(calls, ['--start-server']);
  assert.doesNotMatch(r.stdout, /::warning::/);
  assert.doesNotMatch(env, /RUSTC_WRAPPER/);
  assert.match(out, /^enabled=true$/m);
});

test('start-sccache.sh: a start that fails once and then works is kept', () => {
  const { r, calls, env, out } = runStart('echo "$1" >> "$CALLS"; [ "$1" = "--start-server" ] && [ "$(grep -c -- --start-server "$CALLS")" = 1 ] && exit 1; exit 0');
  assert.equal(r.status, 0, r.stderr);
  assert.equal(calls.filter((c) => c === '--start-server').length, 2);
  assert.doesNotMatch(env, /RUSTC_WRAPPER/);
  assert.match(out, /^enabled=true$/m);
});

test('start-sccache.sh: a stop-server that stalls does not stop the fallback', () => {
  const { r, calls, env, out } = runStart('echo "$1" >> "$CALLS"; [ "$1" = "--stop-server" ] && exec sleep 30; exit 1', { SCCACHE_STOP_TIMEOUT: '1' });
  assert.equal(r.status, 0, r.stderr);
  assert.equal(calls.filter((c) => c === '--start-server').length, 3);
  assert.match(env, /^RUSTC_WRAPPER=$/m);
  assert.match(out, /^enabled=false$/m);
});
