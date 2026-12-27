// Which jobs run on Arm. A binary built in one job runs only on
// a runner of the same architecture, and the jobs that must stay on x64 say so here.
// Node built-ins only. Run: node --test .github/tests/arm-runners.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const dir = join(dirname(fileURLToPath(import.meta.url)), '..', 'workflows');
const ARM = 'ubuntu-24.04-arm';

/** {job id: block without comment lines} of a workflow. */
function jobsOf(file) {
  const text = readFileSync(join(dir, file), 'utf8');
  const body = text.slice(text.indexOf('\njobs:\n') + 7).split('\n').filter((l) => !/^\s*#/.test(l)).join('\n');
  const out = {};
  for (const part of body.split(/^(?= {2}[A-Za-z0-9_-]+:\s*$)/m)) {
    const id = /^ {2}([A-Za-z0-9_-]+):/.exec(part)?.[1];
    if (id) out[id] = part;
  }
  return out;
}
const runner = (job) => /^ {4}runs-on:\s*(\S.*?)\s*$/m.exec(job)?.[1];

test('the jobs that run the test archives have the runner that built them', () => {
  const jobs = jobsOf('rust.yml');
  const users = Object.entries(jobs).filter(([, j]) => /nextest-archive-/.test(j) && /(up|down)load-artifact@/.test(j));
  assert.deepEqual(users.map(([id]) => id), ['build-tests', 'test']);
  for (const [id, j] of users) assert.equal(runner(j), ARM, id);
});

test('the journeys run on the runner that built their server', () => {
  const jobs = jobsOf('e2e.yml');
  assert.match(jobs.server, /name:\s*e2e-binaries/);
  assert.match(jobs.playwright, /name:\s*e2e-binaries/);
  assert.equal(runner(jobs.server), runner(jobs.playwright));
});

test('the expensive jobs run on Arm, and only the listed ones stay on x64', () => {
  const x64 = [];
  for (const f of ['ci.yml', 'rust.yml', 'web.yml', 'e2e.yml']) {
    for (const [id, j] of Object.entries(jobsOf(f))) {
      const r = runner(j);
      if (r && r !== ARM) x64.push(`${f}:${id}`);
    }
  }
  // fast-lint downloads x64 tools, browser fails on timing on Arm, visual compares linux/amd64 pixels;
  // scope and result take a minute.
  assert.deepEqual(x64, ['ci.yml:scope', 'ci.yml:fast-lint', 'ci.yml:result', 'web.yml:browser', 'web.yml:visual']);
});

// GNU ld, the Arm default, runs the 8 GB runner out of memory on the wrapt-app test binaries.
test('every Arm job that compiles Rust links with lld, set before its first cargo command', () => {
  const found = [];
  for (const f of ['ci.yml', 'rust.yml', 'e2e.yml', 'rust-deps.yml']) {
    for (const [id, j] of Object.entries(jobsOf(f))) {
      // Every such job restores the third-party crates, or packs them.
      if (runner(j) !== ARM || !j.includes('uses: ./.github/actions/rust-deps')) continue;
      found.push(`${f}:${id}`);
      const lld = j.indexOf('run: .github/scripts/use-lld.sh');
      const cargo = j.search(/(?:run: |^ {10})(?:args=\$\()?(?:cargo |\.github\/scripts\/rust-deps\.sh)/m);
      const toolchain = j.indexOf('rustup toolchain install');
      assert.ok(lld > 0, `${f}:${id} does not run use-lld.sh`);
      assert.ok(cargo > 0 && toolchain > 0 && toolchain < lld && lld < cargo, `${f}:${id}: toolchain, then use-lld.sh, then cargo`);
    }
  }
  assert.deepEqual(found, ['ci.yml:clippy', 'rust.yml:build-tests', 'rust.yml:doc-tests', 'rust.yml:drift', 'rust.yml:db', 'e2e.yml:server', 'rust-deps.yml:pack']);
});
