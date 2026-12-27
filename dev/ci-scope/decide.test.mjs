// Run: node --test dev/ci-scope/decide.test.mjs
import assert from 'node:assert/strict';
import { test } from 'node:test';

import { decide, passedFor, treeHash } from './decide.mjs';
import { PLAN, describe, verdict, writeStatus } from './result.mjs';

const TREE = 'a'.repeat(40);
const OTHER = 'b'.repeat(40);
const status = (context, state, tree = TREE, login = 'github-actions[bot]') => ({ context, state, description: `tree:${tree} passed`, creator: { login } });
const pr = (o) => decide({ event: 'pull_request', files: ['crates/a/src/lib.rs'], tree: TREE, statuses: null, ...o });
const push = (o) => decide({ event: 'push', files: ['crates/a/src/lib.rs'], tree: TREE, statuses: [], ...o });
const flags = (d) => Object.keys(d).filter((k) => d[k] === true).sort();

test('a pull request runs both tiers for what it can affect', () => {
  assert.deepEqual(flags(pr()), ['cheap', 'e2e', 'full', 'rust', 'thread']);
  assert.deepEqual(flags(pr({ files: ['apps/web/src/a.ts'] })), ['cheap', 'e2e', 'full', 'web']);
});

test('a docs-only pull request runs no suite', () => {
  assert.deepEqual(flags(pr({ files: ['docs/a.md'] })), ['cheap', 'full']);
});

test('changed files that cannot be read turn every suite on', () => {
  assert.deepEqual(flags(pr({ files: null })), ['cheap', 'e2e', 'full', 'rust', 'selfhost', 'thread', 'web']);
});

test('the self-host check boots a debug build unless the release build can change', () => {
  const server = ['crates/apps/server/src/main.rs'];
  assert.ok(pr({ files: server }).quick);
  assert.ok(!pr({ files: [...server, 'Cargo.lock'] }).quick);
  assert.ok(pr({ files: [...server, 'Cargo.lock'] }).selfhost);
  assert.ok(!pr().quick, 'no self-host check at all');
  assert.ok(decide({ event: 'merge_group', files: server }).quick);
  assert.ok(!decide({ event: 'merge_group', files: ['rust-toolchain.toml'] }).quick);
});

test('main runs the self-host check for an untested tree, except when its own trigger does', () => {
  const on = (files, statuses) => (({ selfhost, quick }) => ({ selfhost, quick }))(push({ files, statuses }));
  assert.deepEqual(on(['config/default.toml'], []), { selfhost: true, quick: true });
  assert.deepEqual(on(['config/default.toml', 'Cargo.lock'], []), { selfhost: false, quick: false });
  assert.deepEqual(on(['crates/modules/crm/impl/src/lib.rs'], []), { selfhost: false, quick: false });
  assert.deepEqual(on(['config/default.toml'], [status('full-suite', 'success')]), { selfhost: false, quick: false });
  assert.deepEqual(on(null, []), { selfhost: true, quick: false }, 'unknown files');
});

const ALL_ON_MAIN = ['cheap', 'e2e', 'full', 'rust', 'web'];

test('main runs nothing when the identical tree passed on its pull request', () => {
  assert.deepEqual(flags(push({ statuses: [status('full-suite', 'success')] })), ['reused']);
});

test('main runs everything, unscoped, in every other case', () => {
  const cases = {
    'a different tree': [status('full-suite', 'success', OTHER)],
    'no status, as after a pull request from a fork': [],
    'a failed suite': [status('full-suite', 'failure')],
    'a suite that never finished': [status('full-suite', 'pending'), status('full-suite', 'success')],
    'a status by somebody else': [status('full-suite', 'success', TREE, 'somebody')],
    'an API error': null,
  };
  for (const [name, statuses] of Object.entries(cases)) {
    assert.deepEqual(flags(push({ statuses, files: ['docs/a.md'] })), ALL_ON_MAIN, name);
  }
  assert.deepEqual(flags(push({ tree: null, statuses: [status('full-suite', 'success')] })), ALL_ON_MAIN, 'no tree hash');
});

test('main runs only the lint jobs for new dependencies when the tree passed', () => {
  for (const files of [['Cargo.lock'], ['rust-toolchain.toml'], null]) {
    assert.deepEqual(flags(push({ files, statuses: [status('full-suite', 'success')] })), ['cheap', 'rust']);
  }
});

test('a merge queue runs everything', () => {
  assert.deepEqual(flags(decide({ event: 'merge_group' })), ['cheap', 'e2e', 'full', 'rust', 'selfhost', 'thread', 'web']);
});

test('a run by hand does not start the two image workflows, which have their own', () => {
  assert.deepEqual(flags(decide({ event: 'workflow_dispatch' })), ['cheap', 'e2e', 'full', 'rust', 'web']);
});

// The tree hash.
const entries = (o = {}) => Object.entries({ 'Cargo.toml': '1', 'docs/dev-setup.md': '2', ...o }).map(([p, id]) => `100644 blob ${id}\t${p}\n`).join('');

test('every change of a file changes the tree hash, and the same tree keeps it', () => {
  const base = treeHash(entries());
  assert.match(base, /^[0-9a-f]{40}$/);
  assert.equal(treeHash(entries()), base);
  assert.notEqual(treeHash(entries({ 'Cargo.toml': '10' })), base, 'other content');
  assert.notEqual(treeHash(entries({ 'new.txt': '3' })), base, 'a new file');
  assert.notEqual(treeHash(entries().replace('100644', '100755')), base, 'another mode');
});

test('a tree hash is needed to reuse anything', () => {
  assert.ok(!passedFor([status('full-suite', 'success', '')], 'full-suite', ''));
});

// The result. `needs` for a decision in which every job did as planned, then changed.
const needsFor = (d, o = {}) => ({
  scope: { result: 'success', outputs: { ...Object.fromEntries(Object.entries(d).map(([k, v]) => [k, String(v)])), tree: TREE } },
  ...Object.fromEntries(Object.entries(PLAN).map(([job, p]) => [job, { result: p.when(d) ? 'success' : 'skipped' }])),
  ...o,
});
const green = pr({ files: ['a-new-folder/x'] });

test('a green run writes the status', () => {
  assert.deepEqual(verdict(needsFor(green)), { problems: [], state: 'success' });
  assert.deepEqual(verdict(needsFor(pr({ files: ['docs/a.md'] }))), { problems: [], state: 'success' }, 'docs only');
});

test('a failed, cancelled, missing or wrongly skipped job fails the run', () => {
  for (const job of Object.keys(PLAN)) {
    for (const result of ['failure', 'cancelled', 'skipped', undefined]) {
      const v = verdict(needsFor(green, { [job]: result && { result } }));
      // `green` changes nothing that PLAN would skip, except that every job is planned.
      assert.equal(v.state, 'failure', `${job} ${result}`);
      assert.equal(v.problems.length, 1);
    }
  }
});

test('a job that ran without being planned, or that PLAN does not know, is a problem', () => {
  assert.equal(verdict(needsFor(pr({ files: ['docs/a.md'] }), { rust: { result: 'success' } })).problems.length, 1);
  assert.equal(verdict(needsFor(pr(), { extra: { result: 'success' } })).problems.length, 1);
});

test('a scope job that failed or was cancelled fails the run and writes nothing', () => {
  for (const result of ['failure', 'cancelled']) assert.deepEqual(verdict({ scope: { result, outputs: {} } }), { problems: [`scope: ${result}`], state: null });
});

test('a plan that is empty, incomplete or not a boolean fails the run, also when every job was skipped', () => {
  const skipped = needsFor(pr({ files: ['docs/a.md'] }));
  const withPlan = (outputs) => ({ ...skipped, 'fast-lint': { result: 'skipped' }, scope: { result: 'success', outputs } });
  assert.equal(verdict(withPlan({})).problems.length, 1);
  for (const flag of ['cheap', 'full', 'rust', 'web', 'e2e', 'selfhost', 'thread']) {
    for (const value of [undefined, '', 'TRUE']) {
      const v = verdict({ ...skipped, scope: { result: 'success', outputs: { ...skipped.scope.outputs, [flag]: value } } });
      assert.deepEqual(v, { problems: [`scope: no true or false for ${flag}`], state: null });
    }
  }
});

test('a pull request that does not plan both tiers fails the run; main may skip them', () => {
  const nothing = needsFor(push({ statuses: [status('full-suite', 'success')] }));
  assert.deepEqual(verdict(nothing, 'pull_request'), { problems: ['scope: a pull request has to plan both tiers'], state: null });
  assert.deepEqual(verdict(nothing, 'push').problems, []);
  assert.deepEqual(verdict(needsFor(green), 'pull_request').problems, []);
});

test('main with a reused tree is green', () => {
  assert.deepEqual(verdict(needsFor(push({ statuses: [status('full-suite', 'success')] }))), { problems: [], state: null });
});

test('decide accepts the description that result writes', () => {
  const written = { context: 'full-suite', state: 'success', description: describe(TREE, []), creator: { login: 'github-actions[bot]' } };
  assert.ok(passedFor([written], 'full-suite', TREE));
  assert.ok(describe(TREE, Array.from({ length: 30 }, () => 'a-long-job-name: failure')).length <= 140);
});

// The status. A fork's pull request has a read-only token: GitHub answers 403.
const env = { HEAD_SHA: OTHER, GH_TOKEN: 't', GITHUB_API_URL: 'https://api.example', GITHUB_REPOSITORY: 'o/r', GITHUB_SERVER_URL: 'https://example', GITHUB_RUN_ID: '1' };
const write = (send, o = {}) => writeStatus({ state: 'success', tree: TREE, problems: [], env, fetch: send, ...o });

test('the status goes to the head commit of the pull request', async () => {
  const calls = [];
  const send = async (url, init) => (calls.push([url, JSON.parse(init.body)]), { ok: true, status: 201 });
  assert.equal(await write(send), null);
  assert.equal(calls[0][0], `https://api.example/repos/o/r/statuses/${OTHER}`);
  assert.deepEqual([calls[0][1].context, calls[0][1].state, calls[0][1].description], ['full-suite', 'success', `tree:${TREE} passed`]);
});

test('a read-only token or a network error is a warning, not a failure', async () => {
  assert.match(await write(async () => ({ ok: false, status: 403 })), /403.*main will run the suite again/);
  assert.match(await write(async () => { throw new Error('offline'); }), /offline/);
});

test('nothing is written on main or when the suite was not planned', async () => {
  const never = () => assert.fail('no request');
  assert.equal(await write(never, { env: { ...env, HEAD_SHA: '' } }), null);
  assert.equal(await write(never, { state: null }), null);
});
