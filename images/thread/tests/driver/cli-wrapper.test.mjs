import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';

function fixture(t) {
  const dir = mkdtempSync('/tmp/wrapt-cli-test-');
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const binary = join(dir, 'real-cli');
  writeFileSync(binary, '#!/bin/sh\nprintf "%s" "${WRAPT_SANDBOX-UNSET}" >"$0.sandbox"\nprintf "%s\\n" "${WRAPT_TOKEN-UNSET}" "$@"\n', { mode: 0o755 });
  // Execute the installed wrapper's exact parser. Relocate only its final executable: the fake
  // CLI is a generated script, so run its interpreter explicitly (direct script exec hangs on
  // the sandboxed macOS host). The image still execs the actual native CLI binary.
  const source = readFileSync(new URL('../../files/usr/local/bin/wrapt', import.meta.url), 'utf8');
  assert.match(source, /^#!\/bin\/sh\n/);
  assert.ok(source.includes('/usr/local/lib/wrapt/bin/wrapt'));
  const wrapper = join(dir, 'harness');
  writeFileSync(wrapper, source.replaceAll('/usr/local/lib/wrapt/bin/wrapt', `/bin/sh '${binary}'`), { mode: 0o755 });
  const file = join(dir, 'agent-credentials.env');
  const run = (credentials, token = 'fictional-env', args = [], sandbox = undefined) => {
    if (credentials === null) rmSync(file, { force: true });
    else writeFileSync(file, credentials, { mode: 0o600 });
    return spawnSync('/bin/sh', [wrapper, ...args], {
      cwd: dir, env: { PATH: '/usr/bin:/bin', WRAPT_AGENT_CREDENTIALS_FILE: file,
        ...(token === undefined ? {} : { WRAPT_TOKEN: token }),
        ...(sandbox === undefined ? {} : { WRAPT_SANDBOX: sandbox }) },
      encoding: 'utf8', timeout: 5000,
    });
  };
  const sandboxSeen = () => readFileSync(join(dir, 'real-cli.sandbox'), 'utf8');
  return { run, dir, sandboxSeen };
}

test('CLI reads the current file on each call, last exact key wins, padding and arguments survive', t => {
  const { run } = fixture(t);
  const first = run('WRAPT_TOKEN=fictional-old\nOTHER=ignored\nWRAPT_TOKEN=fictional-a._~+/=-==', 'fictional-stale', ['whoami', 'two words', '', '*']);
  assert.equal(first.status, 0, first.stderr);
  assert.equal(first.stdout, 'fictional-a._~+/=-==\nwhoami\ntwo words\n\n*\n');
  assert.equal(first.stderr, '');
  assert.equal(run('WRAPT_TOKEN=fictional-b\n').stdout, 'fictional-b\n');
  assert.equal(run(null).stdout, 'fictional-env\n');
  assert.equal(run('NO_TOKEN=fictional-other\n').stdout, 'fictional-env\n');
});
test('invalid or empty last value preserves the environment and emits one warning without the value', t => {
  const { run } = fixture(t);
  for (const value of ['', 'fictional token', '"fictional-quoted"', 'fictional\\token', 'fictional-é', 'fictional\r']) {
    const result = run(`WRAPT_TOKEN=fictional-valid\nWRAPT_TOKEN=${value}\n`);
    assert.equal(result.status, 0, JSON.stringify(result));
    assert.equal(result.stdout, 'fictional-env\n');
    assert.match(result.stderr, /^wrapt: .*invalid WRAPT_TOKEN.*\n$/);
    assert.equal(result.stderr.trim().split('\n').length, 1);
    if (value) assert.ok(!result.stderr.includes(value));
  }
});
test('credential shell substitutions, backticks and assignments are never evaluated', t => {
  const { run, dir } = fixture(t);
  for (const value of ['$(touch evaluated)', '`touch evaluated`', 'fictional;touch evaluated']) {
    const result = run(`PATH=/evil\nWRAPT_TOKEN=${value}\n`);
    assert.equal(result.status, 0, JSON.stringify(result));
    assert.equal(result.stdout, 'fictional-env\n');
    assert.ok(!existsSync(join(dir, 'evaluated')));
    assert.ok(!result.stderr.includes(value));
  }
});
test('WRAPT_SANDBOX is read from the credentials file with the same safe parsing as the token', t => {
  const { run, sandboxSeen } = fixture(t);
  // The file value wins over a stale environment value and the last assignment wins.
  assert.equal(run('WRAPT_TOKEN=fictional-a\nWRAPT_SANDBOX=th-1\nWRAPT_SANDBOX=th-12\n', 'fictional-env', [], 'th-stale').status, 0);
  assert.equal(sandboxSeen(), 'th-12');
  // Absent in the file: the environment value stays; absent in both: unset.
  run('WRAPT_TOKEN=fictional-a\n', 'fictional-env', [], 'th-env');
  assert.equal(sandboxSeen(), 'th-env');
  run('WRAPT_TOKEN=fictional-a\n');
  assert.equal(sandboxSeen(), 'UNSET');
  // Invalid values (outside [A-Za-z0-9._~-], empty, too long) keep the environment value and
  // warn once without echoing the value.
  for (const value of ['', 'th 12', 'th;touch evaluated', '$(touch evaluated)', 'th/12', 'x'.repeat(129)]) {
    const result = run(`WRAPT_TOKEN=fictional-a\nWRAPT_SANDBOX=${value}\n`, 'fictional-env', [], 'th-env');
    assert.equal(result.status, 0, JSON.stringify(result));
    assert.equal(sandboxSeen(), 'th-env');
    assert.match(result.stderr, /^wrapt: .*invalid WRAPT_SANDBOX.*\n$/);
    if (value) assert.ok(!result.stderr.includes(value));
  }
});
