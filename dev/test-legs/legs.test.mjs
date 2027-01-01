// Unit tests for the test-leg selection.
// Node built-ins only. Run: node --test dev/test-legs/legs.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { LEGS, assign, coreArgs, legArgs, legNames } from './legs.mjs';

const script = join(dirname(fileURLToPath(import.meta.url)), 'legs.mjs');
const ROOT = '/ws';

const tgt = (kind, name, extra = {}) => ({ kind: [kind], name, test: true, ...extra });
const pkg = (name, dir, targets = [], extra = {}) => ({
  name,
  manifest_path: `${ROOT}/${dir}/Cargo.toml`,
  targets: [tgt('lib', name.replace(/-/g, '_')), ...targets],
  ...extra,
});
const appTests = ['analytics', 'api', 'auth', 'instance', 'integrations', 'mcp', 'modules', 'plugins', 'privacy', 'threads', 'web'];
const meta = (extra = []) => ({
  workspace_root: ROOT,
  packages: [
    pkg('wrapt-app', 'crates/apps/app', appTests.map((t) => tgt('test', t))),
    pkg('wrapt-cli', 'crates/apps/cli', [tgt('bin', 'wrapt'), tgt('bin', 'wp', { test: false }), tgt('test', 'cli')]),
    pkg('wrapt-kernel', 'crates/platform/kernel'),
    pkg('wrapt-threadd', 'crates/sandbox/threadd', [tgt('bin', 'wrapt-threadd')]),
    pkg('xtask', 'xtask', [tgt('bin', 'xtask')]),
    pkg('xtask-foo', 'xtask-foo'),
    pkg('wrapt-sdk', 'sdks/rust'),
    pkg('wrapt-fixtures', 'crates/fixtures/data'),
    pkg('wrapt-mail', 'crates/services/mail'),
    pkg('wrapt-integrations-zoom', 'crates/services/integrations-zoom', [tgt('test', 'zoom', { 'required-features': ['fake'] })]),
    pkg('wrapt-integrations-granola', 'crates/services/integrations-granola', [tgt('test', 'granola', { 'required-features': ['fake'] })]),
    pkg('wrapt-threads', 'crates/modules/threads/impl'),
    pkg('wrapt-crm', 'crates/modules/crm/impl'),
    pkg('wrapt-tasks', 'crates/modules/tasks/impl'),
    ...extra,
  ],
});
const args = (m, leg) => legArgs(m, leg).split(' ');
const dep = (name, kind = null) => ({ name, kind, req: '*' });
const server = () =>
  pkg('wrapt-server', 'crates/apps/server', [tgt('bin', 'wrapt-server'), tgt('test', 'server')], { dependencies: [dep('wrapt-app')] });
const worker = () => ({
  name: 'wrapt-worker',
  manifest_path: `${ROOT}/crates/apps/worker/Cargo.toml`,
  targets: [tgt('bin', 'wrapt-worker')],
  dependencies: [dep('wrapt-app', 'dev')],
});

test('the core build takes the app and every program made of it, without the plugins', () => {
  const features = { default: ['bundled-plugins'], 'bundled-plugins': [] };
  const app = pkg('wrapt-app', 'crates/apps/app', [], { features });
  const program = (name, onApp = {}, own = features) =>
    pkg(name, `crates/apps/${name}`, [tgt('bin', name)], {
      features: own,
      dependencies: [{ ...dep('wrapt-app'), uses_default_features: false, ...onApp }],
    });
  const of = (...packages) => ({ workspace_root: ROOT, packages: [app, pkg('wrapt-kernel', 'crates/platform/kernel'), ...packages] });
  assert.equal(
    coreArgs(of(program('wrapt-worker'), program('wrapt-server'))),
    '-p wrapt-app -p wrapt-server -p wrapt-worker --no-default-features --lib --bins --tests',
  );
  // A plugin that is tested in a server of the core.
  assert.match(coreArgs(of(program('wrapt-plugin-x', { kind: 'dev' }, {}))), /-p wrapt-app -p wrapt-plugin-x --no-default/);
  // A new program that takes the app with every plugin would escape the core build.
  assert.throws(() => coreArgs(of(program('wrapt-new', { uses_default_features: true }))), /wrapt-new depends on wrapt-app/);
  assert.throws(() => coreArgs(of(program('wrapt-new', {}, {}))), /wrapt-new depends on wrapt-app/);
  assert.doesNotThrow(() => coreArgs(of(program('wrapt-tool', { kind: 'dev', uses_default_features: true }, {}))));
  assert.throws(() => coreArgs(meta()), /has no feature "bundled-plugins"/);
});

test('leg names in order', () => {
  assert.deepEqual(legNames(), ['app-1', 'app-2', 'app-3', 'platform', 'services', 'modules']);
  assert.deepEqual(LEGS.map((l) => l.name), legNames());
});

test('app-1 and app-2 name their wrapt-app test targets, sorted', () => {
  assert.equal(legArgs(meta(), 'app-1'), '-p wrapt-app --test api --test mcp --test privacy --test threads --test web');
  assert.equal(legArgs(meta(), 'app-2'), '-p wrapt-app --test analytics --test auth --test integrations --test modules --test plugins');
});

test('app-3 takes instance, wrapt-app lib, all of wrapt-cli', () => {
  assert.equal(
    legArgs(meta(), 'app-3'),
    '-p wrapt-app -p wrapt-cli --lib --bins --test cli --test instance',
  );
});

test('a new wrapt-app test target lands in app-3', () => {
  const m = meta();
  m.packages[0].targets.push(tgt('test', 'zzz_new'));
  assert.ok(args(m, 'app-3').includes('zzz_new'));
  assert.ok(!args(m, 'app-1').includes('zzz_new'));
});

test('path legs list matching packages, sorted, with default targets', () => {
  assert.equal(legArgs(meta(), 'platform'), '-p wrapt-fixtures -p wrapt-kernel -p wrapt-sdk -p wrapt-threadd -p xtask');
  assert.equal(
    legArgs(meta(), 'services'),
    '-p wrapt-crm -p wrapt-integrations-granola -p wrapt-integrations-zoom -p wrapt-mail -p wrapt-threads --features wrapt-integrations-granola/fake,wrapt-integrations-zoom/fake',
  );
});

test('catch-all excludes every package of the other legs', () => {
  const m = meta();
  assert.equal(
    legArgs(m, 'modules'),
    '--workspace --exclude wrapt-app --exclude wrapt-cli --exclude wrapt-crm --exclude wrapt-fixtures --exclude wrapt-integrations-granola --exclude wrapt-integrations-zoom --exclude wrapt-kernel --exclude wrapt-mail --exclude wrapt-sdk --exclude wrapt-threadd --exclude wrapt-threads --exclude xtask',
  );
});

test('xtask prefix does not match xtask-foo', () => {
  const a = assign(meta());
  assert.ok(a.platform.includes('xtask'));
  assert.ok(!a.platform.includes('xtask-foo'));
  assert.ok(a.modules.includes('xtask-foo'));
});

test('every package is in exactly one leg (wrapt-app in the three app legs)', () => {
  const m = meta();
  const a = assign(m);
  for (const p of m.packages) {
    const legs = Object.entries(a).filter(([, ps]) => ps.includes(p.name)).map(([l]) => l);
    if (p.name === 'wrapt-app') assert.deepEqual(legs, ['app-1', 'app-2', 'app-3']);
    else assert.equal(legs.length, 1, `${p.name}: ${legs}`);
  }
});

test('a duplicated or stale wrapt-app target name errors', () => {
  const stale = meta();
  stale.packages[0].targets = stale.packages[0].targets.filter((t) => t.name !== 'web');
  assert.throws(() => legArgs(stale, 'app-1'), /web/);
  assert.throws(() => assign(stale), /web/);
});

test('a path leg with no package errors', () => {
  const m = meta();
  m.packages = m.packages.filter((p) => !p.manifest_path.includes('/crates/fixtures/') && !p.manifest_path.includes('/sdks/') && !p.manifest_path.includes('/crates/platform/') && !p.manifest_path.includes('/crates/sandbox/') && p.name !== 'xtask');
  assert.throws(() => legArgs(m, 'platform'), /platform/);
});

test('a package matching two path legs errors', () => {
  const m = meta([pkg('wrapt-both', 'crates/services/x'), pkg('wrapt-both2', 'crates/sandbox/y')]);
  const ok = assign(m);
  assert.ok(ok.platform.includes('wrapt-both2'));
  // Overlapping prefixes in the config are caught the same way.
  const saved = LEGS.find((l) => l.name === 'services').paths;
  saved.push('crates/sandbox/');
  try {
    assert.throws(() => assign(m), /matches legs platform and services/);
  } finally {
    saved.pop();
  }
});

test('unknown leg errors', () => {
  assert.throws(() => legArgs(meta(), 'nope'), /nope/);
});

test('required-features become one sorted --features', () => {
  assert.match(legArgs(meta(), 'services'), /--features wrapt-integrations-granola\/fake,wrapt-integrations-zoom\/fake$/);
  assert.ok(!legArgs(meta(), 'platform').includes('--features'));
});

test('CLI: names, args and failures', () => {
  const names = spawnSync('node', [script, 'names'], { encoding: 'utf8' });
  assert.equal(names.status, 0);
  assert.equal(names.stdout, 'app-1\napp-2\napp-3\nplatform\nservices\nmodules\n');
  const ok = spawnSync('node', [script, 'args', 'app-1'], { input: JSON.stringify(meta()), encoding: 'utf8' });
  assert.equal(ok.status, 0);
  assert.equal(ok.stdout, '-p wrapt-app --test api --test mcp --test privacy --test threads --test web\n');
  const bad = spawnSync('node', [script, 'args', 'nope'], { input: JSON.stringify(meta()), encoding: 'utf8' });
  assert.equal(bad.status, 1);
  assert.match(bad.stderr, /nope/);
});

test('packages that depend on wrapt-app land in app-3 and are excluded from the catch-all', () => {
  const m = meta([server(), worker()]);
  assert.equal(
    legArgs(m, 'app-3'),
    '-p wrapt-app -p wrapt-cli -p wrapt-server -p wrapt-worker --lib --bins --test cli --test instance --test server',
  );
  assert.match(legArgs(m, 'modules'), /--exclude wrapt-server /);
  assert.match(legArgs(m, 'modules'), /--exclude wrapt-worker /);
  assert.ok(!assign(m).modules.includes('wrapt-server'));
  assert.deepEqual(assign(m)['app-3'], ['wrapt-app', 'wrapt-cli', 'wrapt-server', 'wrapt-worker']);
});

test('a package under a path leg that depends on wrapt-app lands in app-3, not the path leg', () => {
  const m = meta([pkg('wrapt-dep-svc', 'crates/services/dep-svc', [], { dependencies: [dep('wrapt-app', 'build')] })]);
  const a = assign(m);
  assert.ok(a['app-3'].includes('wrapt-dep-svc'));
  assert.ok(!a.services.includes('wrapt-dep-svc'));
  assert.ok(!args(m, 'services').includes('wrapt-dep-svc'));
  assert.ok(args(m, 'modules').includes('wrapt-dep-svc'));
});

test('a dependent test target named like a wrapt-app group of another app leg errors', () => {
  const m = meta([pkg('wrapt-dep', 'crates/apps/dep', [tgt('test', 'api')], { dependencies: [dep('wrapt-app')] })]);
  assert.throws(() => legArgs(m, 'app-3'), /"api".*(app-1|wrapt-app)/);
  assert.throws(() => assign(m), /api/);
});

test('an extra package test target named like a wrapt-app group of another app leg errors', () => {
  const m = meta();
  m.packages.find((p) => p.name === 'wrapt-cli').targets.push(tgt('test', 'web'));
  assert.throws(() => assign(m), /web/);
});

test('dependents needs lib and exactly one app leg', () => {
  const app3 = LEGS.find((l) => l.name === 'app-3');
  const app1 = LEGS.find((l) => l.name === 'app-1');
  app1.dependents = true;
  try {
    assert.throws(() => assign(meta()), /dependents/);
  } finally {
    delete app1.dependents;
  }
  const { lib, extra } = app3;
  app3.lib = false;
  delete app3.extra;
  try {
    assert.throws(() => assign(meta()), /dependents.*lib/);
  } finally {
    app3.lib = lib;
    app3.extra = extra;
  }
});
