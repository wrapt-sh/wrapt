// The packed entry of third-party crates: one job writes it on main,
// and every Arm job that compiles Rust restores it. Node built-ins only.
// Run: node --test .github/tests/rust-deps.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const github = join(dirname(fileURLToPath(import.meta.url)), '..');
// Without comment lines.
const read = (f) => readFileSync(join(github, f), 'utf8').split('\n').filter((l) => !/^\s*#/.test(l)).join('\n');
const action = read('actions/rust-deps/action.yml');
const pack = read('workflows/rust-deps.yml');
const script = join(github, 'scripts', 'rust-deps.sh');

/** The `path:` lists of the cache steps of a text, each as an array. */
const pathLists = (text) => [...text.matchAll(/^( *)path: \|\n((?:\1  .*\n)+)/gm)].map((m) => m[2].trim().split(/\s*\n\s*/));

test('the job that packs and the step that restores name the same paths, which GitHub compares', () => {
  const lists = [...pathLists(action), ...pathLists(pack)];
  assert.equal(lists.length, 4, 'three attempts to restore and one save');
  for (const l of lists) assert.deepEqual(l, lists[0]);
  assert.ok(lists[0].includes('target'));
});

test('only main writes the entry, and a save that did not work fails the job', () => {
  const on = pack.slice(pack.indexOf('\non:'), pack.indexOf('\npermissions:'));
  assert.match(on, /^ {4}branches: \[main\]$/m);
  assert.doesNotMatch(on, /pull_request/);
  const save = pack.indexOf('actions/cache/save@');
  assert.ok(save > 0 && pack.indexOf('id: saved') > save && pack.indexOf('exit 1', save) > save);
  const writers = readdirSync(join(github, 'workflows')).filter((f) => /key: .*rust-deps|steps\.entry\.outputs\.key/.test(read(`workflows/${f}`)));
  assert.deepEqual(writers, ['rust-deps.yml']);
});

test('the push paths of the job cover everything the key is made of', () => {
  const key = [...action.matchAll(/hashFiles\(([^)]*)\)/g)].flatMap((m) => [...m[1].matchAll(/'([^']+)'/g)].map((x) => x[1]));
  assert.ok(key.length >= 6);
  const paths = [...pack.matchAll(/^ {6}- (\S+)$/gm)].map((m) => m[1]);
  for (const f of key) {
    assert.ok(paths.includes(f), `${f} is part of the key and not a push path`);
    assert.ok(existsSync(join(github, '..', f)), `${f} does not exist`);
  }
});

test('the entry has the sqlx-cli that the db job installs', () => {
  const install = /cargo install .*/;
  assert.equal(install.exec(read('workflows/rust.yml'))[0], install.exec(readFileSync(script, 'utf8'))[0]);
});

// The script with a cargo that only answers `metadata`.
test('the script keeps third-party crates and the tools, and removes our own', () => {
  const dir = mkdtempSync(join(tmpdir(), 'rust-deps-'));
  const bin = join(dir, 'bin');
  mkdirSync(bin);
  const packages = [{ name: 'wrapt-http', targets: [{ name: 'wrapt_http' }] }, { name: 'xtask', targets: [{ name: 'xtask' }, { name: 'web' }] }];
  writeFileSync(join(bin, 'cargo'), `#!/usr/bin/env bash\n[ "$1" != metadata ] || echo '${JSON.stringify({ packages })}'\n`);
  chmodSync(join(bin, 'cargo'), 0o755);
  const debug = join(dir, 'target', 'debug');
  const file = (...p) => {
    mkdirSync(join(...p.slice(0, -1)), { recursive: true });
    writeFileSync(join(...p), 'x');
    return join(...p);
  };
  const ours = [
    file(debug, 'deps', 'libwrapt_http-0a0a0a0a0a0a0a0a.rlib'),
    file(debug, 'deps', 'wrapt_http-0a0a0a0a0a0a0a0a.d'),
    file(debug, 'deps', 'xtask-0b0b0b0b0b0b0b0b'),
    file(debug, '.fingerprint', 'wrapt-http-0a0a0a0a0a0a0a0a', 'invoked.timestamp'),
    file(debug, 'build', 'xtask-0b0b0b0b0b0b0b0b', 'output'),
    file(debug, 'incremental', 'a', 'b'),
    file(debug, 'wrapt-server'),
  ];
  const kept = [
    // `web` is one of our test targets, `web-sys` is not ours.
    file(debug, '.fingerprint', 'web-sys-0c0c0c0c0c0c0c0c', 'invoked.timestamp'),
    file(debug, 'deps', 'libhttp-0c0c0c0c0c0c0c0c.rlib'),
    file(debug, '.fingerprint', 'http-0c0c0c0c0c0c0c0c', 'invoked.timestamp'),
    file(debug, 'build', 'ring-0d0d0d0d0d0d0d0d', 'output'),
    file(dir, 'target', 'tools', 'bin', 'cargo-sqlx'),
  ];
  const r = spawnSync('bash', [script], { cwd: dir, encoding: 'utf8', env: { PATH: `${bin}:${process.env.PATH}` } });
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(ours.filter((f) => existsSync(f)), []);
  assert.deepEqual(kept.filter((f) => !existsSync(f)), []);
});

// Without the symbols of Go programs Grype reports advisories for functions they do not contain:
// 164 more findings and a failed gate on the image of 2026-12-26.
test('the thread image is catalogued once, with the symbols that Grype needs', () => {
  const text = read('actions/thread-image-scan/action.yml');
  for (const workflow of ['images-thread', 'thread-image']) {
    assert.match(read(`workflows/${workflow}.yml`), /uses: \.\/\.github\/actions\/thread-image-scan\n/, workflow);
  }
  assert.match(text, /SYFT_GOLANG_CAPTURE_SYMBOLS: all\n\s*shell: bash\n\s*run: \|\n\s*"\$RUNNER_TEMP\/scanners\/syft"[^\n]*\\\n[^\n]*-o "syft-json=\$RUNNER_TEMP\/wrapt-thread\.syft\.json"/);
  assert.match(text, /scanners\/grype" "sbom:\$RUNNER_TEMP\/wrapt-thread\.syft\.json"/);
  assert.equal(text.match(/docker-archive:/g).length, 1);
});
