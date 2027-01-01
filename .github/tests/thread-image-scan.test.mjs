// The gate of the thread image's scan for what we pin ourselves (.github/actions/thread-image-scan/high-gate.sh).
// Node built-ins and jq only. Run: node --test .github/tests/thread-image-scan.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const github = join(import.meta.dirname, '..');
const read = (path) => readFileSync(join(github, path), 'utf8');

const match = (name, type, path, over = {}) => ({
  vulnerability: { id: 'CVE-2099-0001', severity: 'High', fix: { state: 'fixed', versions: ['2.0'] }, ...over },
  artifact: { name, type, version: '1.0', locations: [{ path }] },
});
const ubuntu = (over) => match('libexample1', 'deb', '/var/lib/dpkg/status', over);
const gate = (t, matches) => {
  const dir = mkdtempSync(join(tmpdir(), 'gate-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const report = join(dir, 'grype.json');
  writeFileSync(report, typeof matches === 'string' ? matches : JSON.stringify({ matches }));
  const r = spawnSync('bash', [join(github, 'actions/thread-image-scan/high-gate.sh'), report], { encoding: 'utf8' });
  return { code: r.status, out: r.stdout, err: r.stderr };
};

test('a High with a fix in an Ubuntu package stops, the same in git-lfs does not', (t) => {
  const lfs = match('golang.org/x/net', 'go-module', '/usr/local/bin/git-lfs');
  const stops = gate(t, [lfs, ubuntu()]);
  assert.equal(stops.code, 1, stops.err);
  assert.equal(stops.out, 'CVE-2099-0001  libexample1 1.0  fix 2.0  /var/lib/dpkg/status\n');
  assert.deepEqual(gate(t, [lfs]), { code: 0, out: '', err: '' });
});

test('Node and Go stop as Ubuntu does, and other programs and their parts do not', (t) => {
  for (const name of ['node', 'go']) assert.equal(gate(t, [match(name, 'binary', `/opt/mise/installs/${name}`)]).code, 1, name);
  const others = [
    match('bun', 'binary', '/usr/local/bin/bun'),
    match('tar', 'npm', '/opt/mise/installs/node/1.0/lib/node_modules/npm/node_modules/tar/package.json'),
    match('stdlib', 'go-module', '/usr/libexec/docker/cli-plugins/docker-buildx'),
    match('example', 'rust-crate', '/opt/mise/installs/uv/uv'),
  ];
  assert.equal(gate(t, others).code, 0);
});

test('without a fix, or below High, nothing stops', (t) => {
  assert.equal(gate(t, [ubuntu({ fix: { state: 'not-fixed', versions: [] } }), ubuntu({ severity: 'Medium' })]).code, 0);
  assert.equal(gate(t, [ubuntu({ severity: 'Critical' })]).code, 1);
});

test('a report that cannot be read stops', (t) => {
  for (const broken of ['', '{}', '{"matches": [']) assert.notEqual(gate(t, broken).code, 0, JSON.stringify(broken));
});

test('the step says what it found, and only `report` lets it pass', (t) => {
  const text = read('actions/thread-image-scan/action.yml').split('- name: Vulnerability gate (high')[1];
  const script = /\n      run: \|\n((?:        .*\n)+)/.exec(text)[1].replace(/^ {8}/gm, '');
  const step = (high, report) => {
    const dir = mkdtempSync(join(tmpdir(), 'step-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    if (report) writeFileSync(join(dir, 'grype.json'), JSON.stringify(report));
    const env = { ...process.env, ARCH: 'arm64', HIGH: high, RUNNER_TEMP: dir, GITHUB_ACTION_PATH: join(github, 'actions/thread-image-scan'), GITHUB_STEP_SUMMARY: join(dir, 'summary.md') };
    const r = spawnSync('bash', ['--noprofile', '--norc', '-eo', 'pipefail', '-c', script], { encoding: 'utf8', env });
    return [r.status === 0, /^```\n(.*)\n```$/m.exec(readFileSync(env.GITHUB_STEP_SUMMARY, 'utf8'))[1]];
  };
  const row = 'CVE-2099-0001  libexample1 1.0  fix 2.0  /var/lib/dpkg/status';
  assert.deepEqual(step('stop', { matches: [ubuntu()] }), [false, row]);
  assert.deepEqual(step('report', { matches: [ubuntu()] }), [true, row]);
  assert.deepEqual(step('stop', { matches: [] }), [true, 'none']);
  // Reporting is for findings: a scan that did not work is never fine.
  for (const high of ['stop', 'report']) assert.deepEqual(step(high), [false, 'The report could not be read.'], high);
});

// A weakness that becomes known overnight is not the fault of a pull request about something else.
test('the image that is published stops, and the nightly run; a pull request only reports', () => {
  const action = read('actions/thread-image-scan/action.yml');
  assert.match(action, /\n  high:\n(?:    .*\n)*    default: stop\n/);
  assert.match(action, /high-gate\.sh" "\$RUNNER_TEMP\/grype\.json"/);
  const uses = (workflow) => /uses: \.\/\.github\/actions\/thread-image-scan\n\s+with:\n((?:\s+(?:#|[\w-]+:) .*\n)+)/.exec(read(`workflows/${workflow}.yml`))[1];
  assert.doesNotMatch(uses('thread-image'), /high:/);
  assert.match(uses('images-thread'), /high: \$\{\{ github\.event_name == 'schedule' && 'stop' \|\| 'report' \}\}\n/);
});
