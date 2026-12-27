// Static check of the two CI tiers: ci.yml alone starts the heavy
// workflows, each behind its gate, and `result` sees every job. The decisions themselves are tested
// in dev/ci-scope. Node built-ins only. Run: node --test .github/tests/ci-tiers.test.mjs
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { PLAN } from '../../dev/ci-scope/result.mjs';
import { RELEASE_PATHS, THREAD_PATHS } from '../../dev/ci-scope/scope.mjs';

const dir = join(dirname(fileURLToPath(import.meta.url)), '..', 'workflows');
// Without comment lines, which may name anything.
const read = (f) => readFileSync(join(dir, f), 'utf8').split('\n').filter((l) => !/^\s*#/.test(l)).join('\n');
const ci = read('ci.yml');

/** `{ id: text }` of the jobs of a workflow. */
function jobsOf(text) {
  const out = {};
  let id = null;
  for (const line of text.slice(text.search(/^jobs:$/m)).split('\n').slice(1)) {
    const m = /^ {2}([A-Za-z0-9_-]+):\s*$/.exec(line);
    if (m) out[(id = m[1])] = '';
    else if (id) out[id] += `${line}\n`;
  }
  return out;
}
const jobs = jobsOf(ci);
const needsOf = (job) => {
  const m = /^ {4}needs: (?:\[([^\]]*)\]|(\S+))$/m.exec(job);
  return m ? (m[1] ?? m[2]).split(',').map((s) => s.trim()) : [];
};
const ifOf = (job) => /^ {4}if: (.*)$/m.exec(job)?.[1] ?? '';
const on = (text) => text.slice(text.search(/^on:$/m), text.search(/^permissions:$/m));
const triggers = (text) => [...on(text).matchAll(/^ {2}([a-z_]+):/gm)].map((m) => m[1]);
const all = readdirSync(dir).filter((f) => f.endsWith('.yml'));

// The heavy calls: the workflow, its `scope` output and the cheap jobs it waits for.
const HEAVY = {
  rust: { file: 'rust.yml', waits: ['fast-lint'] },
  web: { file: 'web.yml', waits: ['web-checks'] },
  e2e: { file: 'e2e.yml', waits: ['fast-lint', 'web-checks'] },
  selfhost: { file: 'selfhost-boot.yml', waits: ['fast-lint'] },
  thread: { file: 'images-thread.yml', waits: ['fast-lint'] },
};

test('every call of another workflow is a known heavy call', () => {
  const calls = Object.keys(jobs).filter((id) => /^ {4}uses:/m.test(jobs[id]));
  assert.deepEqual(calls.sort(), Object.keys(HEAVY).sort());
});

test('every heavy call runs only in the full tier, for its suite, after its cheap jobs', () => {
  for (const [id, { file, waits }] of Object.entries(HEAVY)) {
    assert.match(jobs[id], new RegExp(`^ {4}uses: \\./\\.github/workflows/${file}$`, 'm'));
    assert.deepEqual(needsOf(jobs[id]), ['scope', ...waits], id);
    // `!failure()` holds it back after a failed cheap job and lets it run after a skipped one.
    assert.equal(ifOf(jobs[id]), `\${{ !cancelled() && !failure() && needs.scope.outputs.full == 'true' && needs.scope.outputs.${id} == 'true' }}`);
  }
});

test('the heavy workflows do not start themselves on a pull request', () => {
  for (const { file } of Object.values(HEAVY)) {
    const t = triggers(read(file));
    assert.ok(t.includes('workflow_call'), file);
    assert.ok(!t.includes('pull_request') && !t.includes('merge_group'), file);
  }
  for (const f of ['rust.yml', 'web.yml', 'e2e.yml']) assert.deepEqual(triggers(read(f)), ['workflow_call'], f);
});

test('Rust, web and e2e have no conditional job, so a green call ran everything', () => {
  const conditional = ['rust.yml', 'web.yml', 'e2e.yml'].flatMap((f) => Object.entries(jobsOf(read(f))).filter(([, j]) => ifOf(j)).map(([id]) => `${f}:${id}`));
  // It deletes artifacts, and skips where the token is read-only.
  assert.deepEqual(conditional, ['rust.yml:archive-cleanup']);
});

test('the cheap jobs run for every change that can affect them', () => {
  assert.equal(ifOf(jobs['fast-lint']), "needs.scope.outputs.cheap == 'true'");
  assert.equal(ifOf(jobs.clippy), "needs.scope.outputs.cheap == 'true' && needs.scope.outputs.rust == 'true'");
  for (const id of ['web-checks', 'web-build']) assert.equal(ifOf(jobs[id]), "needs.scope.outputs.cheap == 'true' && needs.scope.outputs.web == 'true'", id);
});

test('result needs every job, and PLAN knows every job', () => {
  const others = Object.keys(jobs).filter((id) => id !== 'result');
  assert.deepEqual(needsOf(jobs.result).sort(), others.sort());
  assert.deepEqual(Object.keys(PLAN).sort(), others.filter((id) => id !== 'scope').sort());
  // It is the required check, and GitHub counts a skipped one as passed.
  assert.equal(ifOf(jobs.result), '${{ always() }}');
  assert.doesNotMatch(jobs.result, /^ {4}name:/m, 'branch protection knows it as "result"');
});

test('scope publishes every output that ci.yml and PLAN read', () => {
  const published = new Set([...jobs.scope.matchAll(/^ {6}([a-z0-9]+): \$\{\{ steps\.decide\.outputs\.\1 \}\}$/gm)].map((m) => m[1]));
  const used = new Set([...ci.matchAll(/needs\.scope\.outputs\.([a-z0-9]+)/g)].map((m) => m[1]));
  for (const o of [...used, 'tree']) assert.ok(published.has(o), o);
});

test('every pull request runs, and a push to it cancels the run before', () => {
  assert.equal(ifOf(jobs.scope), '');
  assert.match(on(ci), /^ {2}pull_request:\n {2}merge_group:$/m);
  assert.match(ci, /^ {2}group: ci-\$\{\{ github\.ref \}\}$/m);
  assert.match(ci, /^ {2}cancel-in-progress: \$\{\{ github\.event_name == 'pull_request' \}\}$/m);
});

test('only result may write statuses', () => {
  assert.deepEqual(Object.keys(jobs).filter((id) => /statuses: write/.test(jobs[id])), ['result']);
});

// Anybody can open a pull request. Its code runs with a read-only token and without secrets, which
// GitHub guarantees for the event `pull_request` only.
test('no workflow gives a pull request secrets or a token that can write', () => {
  for (const f of all) {
    const text = read(f);
    assert.doesNotMatch(on(text), /pull_request_target|workflow_run|issue_comment/, f);
    assert.doesNotMatch(text, /\bsecrets\.|secrets: inherit/, f);
    const top = /^permissions:\n((?: {2}\S.*\n)*)/m.exec(text);
    assert.equal(top?.[1], '  contents: read\n', f);
  }
});

// GitHub refuses a call, before any job runs, when the called workflow asks for a permission that
// the calling job does not have.
test('every heavy call grants the permissions its workflow asks for', () => {
  const rank = { none: 0, read: 1, write: 2 };
  const perms = (text, indent) => {
    const m = new RegExp(`^ {${indent}}permissions:\\n((?: {${indent + 2}}\\S.*\\n)+)`, 'm').exec(text);
    return m ? Object.fromEntries(m[1].trim().split('\n').map((l) => l.trim().split(/:\s*/))) : {};
  };
  for (const [id, { file }] of Object.entries(HEAVY)) {
    const granted = { ...perms(ci, 0), ...perms(jobs[id], 4) };
    for (const [job, text] of Object.entries(jobsOf(read(file)))) {
      for (const [scope, level] of Object.entries(perms(text, 4))) {
        assert.ok(rank[granted[scope] ?? 'none'] >= rank[level], `${id} must grant ${scope}: ${level} for ${file}:${job}`);
      }
    }
  }
});

test('the self-host check gets its mode from scope, and its default is the release build', () => {
  assert.match(jobs.selfhost, /^ {4}with:\n {6}quick: \$\{\{ needs\.scope\.outputs\.quick == 'true' \}\}$/m);
  const text = read('selfhost-boot.yml');
  assert.match(on(text), /^ {6}quick:\n(?: {8}.*\n)*? {8}default: false$/m);
  const { build, 'build-cli': cli, boot, notices } = jobsOf(text);
  // An image runs only on the architecture it was built for.
  const runner = "${{ inputs.quick && 'ubuntu-24.04-arm' || 'ubuntu-24.04' }}";
  for (const job of [build, boot]) assert.equal(/^ {4}runs-on: (.*)$/m.exec(job)[1], runner);
  assert.equal(ifOf(cli), '${{ !inputs.quick }}');
  // A quick build does not sign in to the registry, and its layers are not the release build's.
  const caches = [...build.matchAll(/^ +cache-(?:from|to): (.*)$/gm)].map((m) => m[1]);
  assert.equal(caches.length, 6);
  for (const cache of caches) assert.match(cache, /^\$\{\{ !inputs\.quick && /);
  // Not `always()`: a failed build must not turn into a skipped, green check.
  assert.equal(ifOf(boot), '${{ !cancelled() && !failure() }}');
  assert.deepEqual([needsOf(boot), needsOf(notices)], [['build', 'build-cli'], ['build']]);
});

test('the path lists of scope.mjs are the push paths of the two image workflows', () => {
  const pushPaths = (f) => {
    const push = /^ {2}push:\n((?: {4}.*\n)+)/m.exec(on(read(f)))[1];
    return [...push.matchAll(/^ {6}- "?([^"\n]+)"?$/gm)].map((m) => m[1]);
  };
  assert.deepEqual(pushPaths('selfhost-boot.yml'), RELEASE_PATHS);
  assert.deepEqual(pushPaths('images-thread.yml'), THREAD_PATHS);
});

test('the thread image is built on main, except for a tree that passed on its pull request', () => {
  const { changes, 'build-test': build } = jobsOf(read('images-thread.yml'));
  assert.equal(ifOf(build), "needs.changes.outputs.build == 'true'");
  assert.match(changes, /if \[ "\$REUSED" = true \] && \[ "\$built" = true \]; then build=false; fi/);
  assert.match(changes, /if: github\.event_name == 'push'\n[\s\S]*run: node dev\/ci-scope\/decide\.mjs/);
});
