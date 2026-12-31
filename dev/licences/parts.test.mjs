// Tests for the review of what the programs of the thread image contain. Run: node --test 'dev/licences/*.test.mjs'
// They use no network: the lookups and the downloads are passed in.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { cargoParts, collect, goModules, isFree, review } from './parts.mjs';

const sha = (text) => createHash('sha256').update(text).digest('hex');
const names = (list) => list.map((p) => `${p.name} ${p.version}`);

const GO_MOD = `module example.com/tool

go 1.27

require (
	github.com/example/direct v1.2.3
	github.com/Example/Indirect/v2 v2.0.0 // indirect
)

require github.com/example/single v0.1.0

replace github.com/example/single => github.com/example/fork v0.1.1

replace github.com/example/direct => ./local
`;

const LOCK = `version = 4

[[package]]
name = "tool"
version = "1.0.0"
dependencies = [
 "both 2.0.0",
 "helper",
]

[[package]]
name = "helper"
version = "0.3.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "both"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "both"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "forked",
]

[[package]]
name = "forked"
version = "0.5.0"
source = "git+https://github.com/example/forked.git?rev=abc#abcdef0123"

[[package]]
name = "xtask"
version = "0.0.0"
dependencies = [
 "both 1.0.0",
]
`;

test('go.mod: every required module, with replacements applied', () => {
  assert.deepEqual(names(goModules(GO_MOD)), ['github.com/Example/Indirect/v2 v2.0.0', 'github.com/example/fork v0.1.1']);
  assert.equal(goModules(GO_MOD)[0].url, 'https://proxy.golang.org/github.com/!example/!indirect/v2/@v/v2.0.0.zip');
});

test('Cargo.lock: what the program itself needs, not the rest of the workspace', () => {
  const parts = cargoParts(LOCK, ['tool']);
  assert.deepEqual(names(parts), ['both 2.0.0', 'forked 0.5.0', 'helper 0.3.0']);
  assert.equal(parts[0].url, 'https://static.crates.io/crates/both/both-2.0.0.crate');
  assert.equal(parts[1].url, 'https://codeload.github.com/example/forked/tar.gz/abcdef0123');
  assert.throws(() => cargoParts(LOCK, ['absent']), /absent/);
});

test('a licence is free of obligations when every part of it has a permissive choice', () => {
  for (const l of ['MIT', 'Apache-2.0 OR MIT', 'MIT AND BSD-3-Clause', '(MIT OR GPL-2.0-only) AND ISC', 'Apache-2.0 WITH LLVM-exception', '0BSD', 'CDLA-Permissive-2.0', 'BlueOak-1.0.0']) assert.ok(isFree(l), l);
  for (const l of ['MPL-2.0', 'MIT AND MPL-2.0', 'LGPL-3.0-or-later OR MPL-2.0', 'GPL-3.0-only', 'non-standard', 'unknown', '']) assert.ok(!isFree(l), l);
  assert.ok(isFree('LGPL-3.0-or-later OR MPL-2.0', ['MPL-2.0']));
  assert.ok(!isFree('MIT AND LGPL-3.0-or-later', ['MPL-2.0']));
});

// One component whose go.mod has one MPL module among permissive ones.
const LICENCES = { 'github.com/Example/Indirect/v2': 'MIT', 'github.com/example/fork': 'MPL-2.0', helper: 'MIT', both: 'MIT', forked: 'MIT' };
const net = (over = {}) => ({
  text: async (url) => {
    if (url === 'https://raw.example/tool/v1.0.0/go.mod') return GO_MOD;
    throw new Error(`unexpected ${url}`);
  },
  licence: async (kind, name) => ({ ...LICENCES, ...over })[name] ?? 'unknown',
  bytes: async (url) => Buffer.from(url),
});
const FORK_URL = 'https://proxy.golang.org/github.com/example/fork/@v/v0.1.1.zip';
const FORK = { name: 'github.com/example/fork', version: 'v0.1.1', licence: 'MPL-2.0', in: ['tool'], url: FORK_URL, sha256: sha(FORK_URL), text: 'licences/MPL-2.0.txt' };
const component = (over = {}) => ({
  id: 'tool', versionKey: 'tools.tool.version', partsReviewed: { 'tools.tool.version': '1.0.0' },
  partsFrom: [{ in: 'tool', kind: 'go', versionKey: 'tools.tool.version', url: 'https://raw.example/tool/v{version}/go.mod' }],
  parts: [FORK], ...over,
});
const VERSIONS = { 'tools.tool.version': '1.0.0' };

test('review: a list that is right gives no finding', async () => {
  const doc = { components: [component()] };
  assert.deepEqual((await review(doc, VERSIONS, net())).problems, []);
});

test('review: a part that is not listed, one that is gone and an old review are findings', async () => {
  const gone = { ...FORK, name: 'github.com/example/old' };
  const r = await review({ components: [component({ parts: [gone], partsReviewed: { 'tools.tool.version': '0.9.0' } })] }, VERSIONS, net());
  assert.equal(r.problems.length, 3);
  assert.match(r.problems.join('\n'), /tool: not listed: github\.com\/example\/fork v0\.1\.1 \(MPL-2\.0\) in tool/);
  assert.match(r.problems.join('\n'), /tool: listed, but no longer in it: github\.com\/example\/old v0\.1\.1/);
  assert.match(r.problems.join('\n'), /tool: tools\.tool\.version is 1\.0\.0, reviewed for 0\.9\.0/);
});

test('review --write: adds what has an MPL licence, drops what is gone and records the version', async () => {
  const doc = { components: [component({ parts: [{ ...FORK, name: 'github.com/example/old' }], partsReviewed: { 'tools.tool.version': '0.9.0' } })] };
  const r = await review(doc, VERSIONS, net(), { write: true });
  assert.deepEqual(r.problems, []);
  assert.deepEqual(doc.components[0], component());
});

test('review --write: a licence that asks for more is a decision for a person, and nothing is recorded', async () => {
  for (const licence of ['LGPL-3.0-or-later', 'GPL-3.0-only', 'unknown']) {
    const doc = { components: [component({ parts: [], partsReviewed: { 'tools.tool.version': '0.9.0' } })] };
    const r = await review(doc, VERSIONS, net({ 'github.com/example/fork': licence }), { write: true });
    assert.equal(r.problems.length, 2, licence);
    assert.match(r.problems.join('\n'), /needs a decision/);
    assert.deepEqual(doc.components[0].parts, []);
    assert.equal(doc.components[0].partsReviewed['tools.tool.version'], '0.9.0');
  }
});

test('review: a part that was cleared with a reason is no finding, in the named programs only', async () => {
  const cleared = (where) => ({ partsCleared: [{ match: 'github.com/example/fork', in: [where], reason: 'only in its tests' }], components: [component({ parts: [] })] });
  assert.deepEqual((await review(cleared('tool'), VERSIONS, net())).problems, []);
  assert.equal((await review(cleared('another'), VERSIONS, net())).problems.length, 1);
});

test('review: what a person looked at by hand is due again when the version moves, also with --write', async () => {
  const byHand = component({ partsFrom: undefined, partsNote: 'its own list of licences', parts: [{ ...FORK, byHand: true }], partsReviewed: { 'tools.tool.version': '0.9.0' } });
  for (const write of [false, true]) {
    const r = await review({ components: [structuredClone(byHand)] }, VERSIONS, net(), { write });
    assert.equal(r.problems.length, 1);
    assert.match(r.problems[0], /by hand.*its own list of licences/);
  }
  // Parts found by hand next to a lock file: the lock file's parts are written, the version is not.
  const mixed = { components: [component({ parts: [{ ...FORK, name: 'libc', byHand: true }], partsReviewed: { 'tools.tool.version': '0.9.0' } })] };
  const r = await review(mixed, VERSIONS, net(), { write: true });
  assert.equal(r.problems.length, 1);
  assert.deepEqual(mixed.components[0].parts.map((p) => p.name), ['github.com/example/fork', 'libc']);
  assert.equal(mixed.components[0].partsReviewed['tools.tool.version'], '0.9.0');
});

test('collect: downloads every archive of the plan and checks it', async () => {
  const out = mkdtempSync(join(tmpdir(), 'parts-'));
  const plan = { files: [{ file: 'parts/a.zip', url: 'https://x.example/a.zip', sha256: sha('https://x.example/a.zip') }] };
  await collect(plan, out, net());
  assert.equal(readFileSync(join(out, 'parts/a.zip'), 'utf8'), 'https://x.example/a.zip');
  const bad = { files: [{ file: 'parts/b.zip', url: 'https://x.example/b.zip', sha256: '0'.repeat(64) }] };
  await assert.rejects(collect(bad, out, net()), /b\.zip.*checksum/);
  assert.ok(!existsSync(join(out, 'parts/b.zip')));
});
