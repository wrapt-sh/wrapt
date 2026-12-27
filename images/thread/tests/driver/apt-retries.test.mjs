// Host tests for the apt retry behaviour of the thread image build (lib/common.sh apt_retry, apt_update,
// apt_install; the apt settings written by provision.d/00-base.sh). Needs bash only: a fake apt-get on PATH
// stands in for apt. Run: node --test images/thread/tests/driver/apt-retries.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const thread = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const common = join(thread, 'lib', 'common.sh');

// A fake apt-get that appends its arguments to a log and fails its first `failures` calls with `code`
// (exit code `code`).
function sandbox(t, { failures = 0, code = 100 } = {}) {
  const root = mkdtempSync(join(tmpdir(), 'apt-retries-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const calls = join(root, 'calls');
  writeFileSync(calls, '');
  const bin = join(root, 'bin');
  mkdirSync(bin);
  const fake = join(bin, 'apt-get');
  writeFileSync(
    fake,
    `#!/usr/bin/env bash
echo "$*" >>"${calls}"
n=$(wc -l <"${calls}")
if [ "$n" -le ${failures} ]; then echo "E: Failed to fetch snapshot 503 Service Unavailable" >&2; exit ${code}; fi
exit 0
`,
  );
  chmodSync(fake, 0o755);
  // Run a snippet with common.sh sourced, the fake apt-get first on PATH and no real sleeping.
  const run = (snippet, env = {}) =>
    spawnSync('bash', ['-c', `set -euo pipefail; source "${common}"; ${snippet}`], {
      encoding: 'utf8',
      timeout: 30000,
      env: { PATH: `${bin}:${process.env.PATH}`, HOME: root, WRAPT_LIB_DIR: root, APT_RETRY_PAUSE: '0', ...env },
    });
  const lines = () => readFileSync(calls, 'utf8').split('\n').filter(Boolean);
  return { run, lines };
}

test('apt_install succeeds after two failed attempts', (t) => {
  const s = sandbox(t, { failures: 2 });
  const r = s.run('apt_install git curl');
  assert.equal(r.status, 0, r.stderr);
  assert.equal(s.lines().length, 3);
  assert.match(r.stderr, /attempt 1 of 4 failed \(exit code 100\)/);
  assert.match(r.stderr, /attempt 2 of 4 failed/);
  assert.doesNotMatch(r.stderr, /attempt 3 of 4 failed/);
});

test('apt_install fails with the last exit code after 4 attempts', (t) => {
  const s = sandbox(t, { failures: 99, code: 100 });
  const r = s.run('apt_install git');
  assert.equal(r.status, 100);
  assert.equal(s.lines().length, 4);
  assert.match(r.stderr, /attempt 4 of 4 failed/);
});

test('apt_update asks for Error-Mode=any and retries; apt_install no longer overrides Acquire::Retries', (t) => {
  const s = sandbox(t, { failures: 1 });
  const r = s.run('apt_update; apt_install git');
  assert.equal(r.status, 0, r.stderr);
  const l = s.lines();
  assert.equal(l.length, 3);
  assert.equal(l[0], 'update -o APT::Update::Error-Mode=any');
  assert.equal(l[1], 'update -o APT::Update::Error-Mode=any');
  assert.equal(l[2], 'install -y --no-install-recommends git');
  assert.ok(!l.join('\n').includes('Acquire::Retries'));
});

test('apt_retry works for any command and honours APT_RETRY_ATTEMPTS', (t) => {
  const s = sandbox(t, { failures: 99, code: 7 });
  const r = s.run('apt_retry apt-get dist-upgrade -y', { APT_RETRY_ATTEMPTS: '2' });
  assert.equal(r.status, 7);
  assert.equal(s.lines().length, 2);
});

test('00-base.sh writes the longer apt retry settings', () => {
  const base = readFileSync(join(thread, 'provision.d', '00-base.sh'), 'utf8');
  const conf = base.match(/90-wrapt <<'CONF'\n([\s\S]*?)\nCONF/)[1];
  for (const line of [
    'Acquire::Retries "20";',
    'Acquire::Retries::Delay "true";',
    'Acquire::Retries::Delay::Maximum "60";',
    'Acquire::http::Timeout "60";',
    'Acquire::https::Timeout "60";',
  ]) assert.ok(conf.includes(line), `missing ${line}`);
  assert.ok(!conf.includes('Retries "5"'));
  // The bootstrap of ca-certificates rides the same retry loop.
  assert.match(base, /apt_retry apt-get update .*Verify-Peer=false/);
  assert.match(base, /apt_retry apt-get install .*ca-certificates/);
});
