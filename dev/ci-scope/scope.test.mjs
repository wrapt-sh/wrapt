// Run: node --test dev/ci-scope/scope.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { dirname, join, normalize, relative } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { needsRelease, scopeOf, suitesOf } from './scope.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const on = (...paths) => Object.entries(scopeOf(paths)).filter(([, v]) => v).map(([k]) => k);

test('a frontend change runs the web suite only', () => {
  assert.deepEqual(on('apps/web/src/modules/tasks/List.tsx', 'packages/ui/src/button.tsx'), ['web']);
});

test('a backend change runs the Rust suite, and the thread image check decides for itself', () => {
  assert.deepEqual(on('crates/modules/tasks/impl/src/service.rs'), ['rust', 'thread']);
  assert.deepEqual(on('xtask/src/main.rs'), ['rust']);
});

test('a docs-only change runs nothing', () => {
  assert.deepEqual(on('docs/dev-setup.md', 'README.md', 'AGENTS.md'), []);
});

const EVERY = ['rust', 'web', 'selfhost', 'thread'];

test('an unknown path runs every suite, the two images included', () => {
  // The three sdks/ crates, seed-packs/, fixtures/ and .dockerignore go into the images.
  for (const p of ['a-new-folder/x', 'pnpm-lock.yaml', 'compose.yaml', 'sdks/runner-sdk/src/lib.rs', 'sdks/runner-api/src/lib.rs', 'sdks/plugin-sdk/src/lib.rs', 'seed-packs/demo/pack.yaml', 'fixtures/people.json', '.dockerignore']) {
    assert.deepEqual(on(p), EVERY, p);
  }
});

test('one unknown path among docs still runs every suite', () => {
  assert.deepEqual(on('docs/dev-setup.md', 'a-new-folder/x'), EVERY);
});

test('CI, development scripts and the plugin lock run both sides but build no image', () => {
  for (const p of ['.github/workflows/ci.yml', '.github/tests/sccache.test.mjs', 'dev/ci-scope/scope.mjs', 'dev/e2e.sh', 'plugins.lock']) {
    assert.deepEqual(on(p), ['rust', 'web'], p);
  }
  assert.deepEqual(on('.github/workflows/selfhost-boot.yml'), ['rust', 'web', 'selfhost']);
  assert.deepEqual(on('dev/licences/images.json'), EVERY);
  assert.deepEqual(on('dev/test-legs/legs.mjs'), ['rust']);
});

test('files that both sides read run both suites', () => {
  for (const p of ['crates/apps/server/openapi.json', 'crates/modules/crm/wrapt-plugin.json', 'packages/editor/fixtures/markdown/a.md', 'apps/web/security-headers.json']) {
    assert.deepEqual([...suitesOf(p)].sort(), ['rust', 'web'], p);
  }
});

test('the event schemas run the Rust suite', () => {
  assert.deepEqual(on('docs/events/product.account.created.v1.json'), ['rust']);
});

test('the self-host and thread image inputs', () => {
  assert.ok(scopeOf(['compose.selfhost.yaml']).selfhost);
  assert.ok(scopeOf(['crates/apps/server/src/main.rs']).selfhost);
  assert.ok(scopeOf(['apps/web/THIRD_PARTY_NOTICES.md']).selfhost, '**/name matches in any folder');
  assert.ok(!scopeOf(['crates/modules/crm/impl/src/lib.rs']).selfhost);
  // Neither started the check before 2026-12-25.
  assert.ok(scopeOf(['rust-toolchain.toml']).selfhost);
  assert.ok(scopeOf(['crates/modules/crm/impl/Cargo.toml']).selfhost);
  assert.ok(scopeOf(['images/thread/Dockerfile']).thread);
  assert.ok(!scopeOf(['images/harness/Dockerfile']).thread);
});

test('every repository file that the self-host workflow runs or uses starts the check', () => {
  const text = readFileSync(join(root, '.github/workflows/selfhost-boot.yml'), 'utf8');
  const steps = text.slice(text.indexOf('\njobs:')).replace(/^\s*#.*$/gm, '');
  const files = [...steps.matchAll(/(?:\.github|dev|images)\/[\w./-]+/g)].map(([p]) => p);
  const used = [...new Set(files)].filter((p) => existsSync(join(root, p)));
  for (const file of ['dev/ci-scope/image-sources.mjs', '.github/actions/rust-deps', 'dev/selfhost-boot-check.sh'])
    assert.ok(used.includes(file), `the test finds ${file}`);
  for (const file of used) {
    const path = statSync(join(root, file)).isDirectory() ? `${file}/action.yml` : file;
    assert.ok(scopeOf([path]).selfhost, `${path} must be in SELFHOST_PATHS`);
  }
});

test('the forwarding rules of the setup start the self-host check, which tries them', () => {
  const rules = 'apps/web/src/shell/plugin-setup/forwarding.ts';
  assert.ok(readFileSync(join(root, 'dev/selfhost-site-rules-check.sh'), 'utf8').includes(rules));
  assert.ok(scopeOf([rules]).selfhost);
});

test('the release build runs for packaging, dependencies and the toolchain only', () => {
  for (const p of ['images/harness/Dockerfile', 'Cargo.toml', 'crates/modules/crm/impl/Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.github/workflows/selfhost-boot.yml']) {
    assert.ok(needsRelease(['docs/a.md', p]), p);
    assert.ok(scopeOf([p]).selfhost, `${p} starts the check`);
  }
  assert.ok(!needsRelease(['crates/apps/server/src/main.rs', 'compose.selfhost.yaml', 'config/default.toml']));
});

test('an empty change runs nothing', () => {
  assert.deepEqual(on(), []);
});

// The two tests below find new cross-reads: a source file on one side that names an existing file
// on the other side. A name that is assembled from parts is not found, so prefer whole paths.
function gitFiles(...patterns) {
  const r = spawnSync('git', ['ls-files', '-z', '--', ...patterns], { cwd: root, encoding: 'utf8', maxBuffer: 1 << 28 });
  assert.equal(r.status, 0, r.stderr);
  return r.stdout.split('\0').filter(Boolean);
}
const code = (text) => text.replace(/^\s*(\/\/|\*|\/\*).*$/gm, '');
// A folder is checked through a file inside it that no more specific rule names.
const probe = (path) => (statSync(join(root, path)).isDirectory() ? `${path.replace(/\/$/, '')}/any-file` : path);

// Names that are not reads of an unlisted file.
const RUST_ALLOWED = new Set([
  'crates/apps/app/tests/web/web_headers_file.rs apps/web', // joins security-headers.json, which is listed
  'crates/platform/testkit/src/url.rs docs/dev-setup.md', // text of an error message
  'crates/platform/testkit/tests/testkit/test_db.rs docs/dev-setup.md', // the same text, asserted
]);

test('every frontend or docs file that Rust code names is in the Rust scope', () => {
  const missing = [];
  let seen = 0;
  // xtask reads the whole repository; its checks run in `fast-lint`, which is never scoped.
  for (const file of gitFiles('crates/**/*.rs')) {
    const text = code(readFileSync(join(root, file), 'utf8'));
    for (const m of text.matchAll(/"\/?(?:\.\.\/)*((?:apps|packages|docs)\/[A-Za-z0-9_./-]+)"/g)) {
      const path = normalize(m[1]);
      if (!existsSync(join(root, path)) || RUST_ALLOWED.has(`${file} ${path}`)) continue;
      seen += 1;
      if (!suitesOf(probe(path)).includes('rust')) missing.push(`${path} (read by ${file})`);
    }
  }
  assert.ok(seen >= 10, `the scan found only ${seen} references; is the pattern still right?`);
  assert.deepEqual(missing, [], `add these to RULES in dev/ci-scope/scope.mjs:\n${missing.join('\n')}`);
});

test('every file outside the frontend that frontend code names is in the web scope', () => {
  const missing = [];
  let seen = 0;
  for (const file of gitFiles('apps/web/**/*.ts', 'apps/web/**/*.tsx', 'apps/web/**/*.mjs', 'packages/**/*.ts', 'packages/**/*.tsx', 'packages/**/*.mjs')) {
    const text = code(readFileSync(join(root, file), 'utf8'));
    for (const m of text.matchAll(/['"`]((?:\.\.\/)+[A-Za-z0-9_./-]+)['"`]/g)) {
      // Relative to the file or, for scripts that resolve from their package, to the package root.
      for (const base of [dirname(file), file.split('/').slice(0, 2).join('/')]) {
        const path = relative(root, join(root, base, m[1]));
        if (path.startsWith('..') || !path.includes('/') || /^(apps|packages)\//.test(path)) continue;
        if (!existsSync(join(root, path))) continue;
        seen += 1;
        if (!suitesOf(probe(path)).includes('web')) missing.push(`${path} (read by ${file})`);
      }
    }
  }
  assert.ok(seen >= 10, `the scan found only ${seen} references; is the pattern still right?`);
  assert.deepEqual([...new Set(missing)], [], `add these to RULES in dev/ci-scope/scope.mjs:\n${missing.join('\n')}`);
});
