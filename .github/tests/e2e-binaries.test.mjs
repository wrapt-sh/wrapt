// dev/lib/e2e-binaries.sh: the journeys build only the binaries that were not handed to them. A
// build of both would replace a server without plugins in target/debug by the one with all of them.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const lib = fileURLToPath(new URL('../../dev/lib/e2e-binaries.sh', import.meta.url));

/** Sources the file with a cargo that only writes down its arguments. */
function run(env) {
  const dir = mkdtempSync(join(tmpdir(), 'e2e-binaries-'));
  const calls = join(dir, 'calls');
  writeFileSync(calls, '');
  writeFileSync(join(dir, 'cargo'), `#!/bin/sh\necho "$*" >> "${calls}"\n`);
  chmodSync(join(dir, 'cargo'), 0o755);
  try {
    const out = execFileSync(
      'bash',
      ['-euc', `root=/repo; . "$0"; e2e_binaries >&2; echo "$SERVER_BIN $CLI_BIN"`, lib],
      { env: { PATH: `${dir}:${process.env.PATH}`, ...env }, encoding: 'utf8', stdio: 'pipe' },
    );
    return { bins: out.trim().split(' '), calls: readFileSync(calls, 'utf8').trim() };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const SERVER = '/repo/target/debug/wrapt-server';
const CLI = '/repo/target/debug/wrapt';

test('builds both when none is named', () => {
  assert.deepEqual(run({}), {
    bins: [SERVER, CLI],
    calls: 'build --locked -p wrapt-server -p wrapt-cli',
  });
});

test('does not build a server that was handed over', () => {
  assert.deepEqual(run({ WRAPT_SERVER_BIN: SERVER }), {
    bins: [SERVER, CLI],
    calls: 'build --locked -p wrapt-cli',
  });
});

test('does not build a command line tool that was handed over', () => {
  assert.deepEqual(run({ WRAPT_CLI_BIN: '/bin/wrapt' }), {
    bins: [SERVER, '/bin/wrapt'],
    calls: 'build --locked -p wrapt-server',
  });
});

test('builds nothing when both are handed over', () => {
  assert.equal(run({ WRAPT_SERVER_BIN: SERVER, WRAPT_CLI_BIN: CLI }).calls, '');
});

test('the journeys of the core need the server they run on', () => {
  assert.throws(() => run({ WRAPT_E2E_CORE: '1' }), /WRAPT_SERVER_BIN/);
});
