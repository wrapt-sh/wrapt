// Tests for the review of what the programs of the thread image contain. Run: node --test 'dev/licences/*.test.mjs'
// They use no network: the lookups and the downloads are passed in.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { cargoParts, collect, goModules, isFree, licenceTexts, pnpmParts, review, textsFile, yarnParts } from './parts.mjs';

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

test('pnpm: the packages that the comments in its bundle name', () => {
  const bundle = '// ../store/v11/links/@/plain/1.0.0/aa11/node_modules/plain/index.js\nx();\n// ../store/v11/links/@scope/pkg/2.0.0/bb22/node_modules/@scope/pkg/lib/a.js\n// ../store/v11/links/@/plain/1.0.0/aa11/node_modules/plain/b.js\n';
  const parts = pnpmParts(bundle);
  assert.deepEqual(names(parts), ['@scope/pkg 2.0.0', 'plain 1.0.0']);
  assert.equal(parts[0].url, 'https://registry.npmjs.org/@scope/pkg/-/pkg-2.0.0.tgz');
});

test('yarn.lock: what the package itself needs, through the packages of the project', () => {
  const lock = `__metadata:
  version: 8

"@x/cli@workspace:^, @x/cli@workspace:packages/cli":
  version: 0.0.0-use.local
  resolution: "@x/cli@workspace:packages/cli"
  dependencies:
    "@x/core": "workspace:^"
    both: "npm:^2.0.0"
  languageName: unknown

"@x/core@workspace:^, @x/core@workspace:packages/core":
  resolution: "@x/core@workspace:packages/core"
  dependencies:
    patched: "patch:patched@npm%3A1.0.0#~/a.patch"

"both@npm:^1.0.0":
  resolution: "both@npm:1.5.0"

"both@npm:^2.0.0, both@npm:^2.1.0":
  resolution: "both@npm:2.3.0"

"patched@npm:1.0.0":
  resolution: "patched@npm:1.0.0"

"patched@patch:patched@npm%3A1.0.0#~/a.patch":
  resolution: "patched@patch:patched@npm%3A1.0.0#~/a.patch::version=1.0.0&hash=abc"
  dependencies:
    deep: "npm:^3.0.0"

"deep@npm:^3.0.0":
  resolution: "deep@npm:3.0.1"
`;
  assert.deepEqual(names(yarnParts(lock, '@x/cli')), ['both 2.3.0', 'deep 3.0.1', 'patched 1.0.0']);
});

test('licence texts: the files at the top of an archive, tar and zip', () => {
  const dir = mkdtempSync(join(tmpdir(), 'parts-'));
  const top = 'example.com/mod@v1.0.0';
  mkdirSync(join(dir, top, 'internal'), { recursive: true });
  for (const [f, text] of [['LICENSE', 'the licence'], ['NOTICE.md', 'the notice'], ['licence.go', 'package x'], ['internal/LICENSE', 'not at the top'], ['main.go', 'package main']]) writeFileSync(join(dir, top, f), text);
  execFileSync('python3', ['-c', 'import shutil;shutil.make_archive("m","zip",".","example.com")'], { cwd: dir });
  assert.deepEqual(licenceTexts(readFileSync(join(dir, 'm.zip')), 'https://x.example/m.zip', `${top}/`), ['the licence', 'the notice']);
  execFileSync('tar', ['-czf', 'm.tgz', '-C', 'example.com', 'mod@v1.0.0'], { cwd: dir });
  assert.deepEqual(licenceTexts(readFileSync(join(dir, 'm.tgz')), 'https://x.example/m.tgz'), ['the licence', 'the notice']);
});

test('the file of a program: every part, a text that is the same only once, an address when there is none', () => {
  const part = (name, texts) => ({ name, version: '1.0', licence: 'MIT', in: ['tool'], url: `https://x.example/${name}`, texts });
  const text = textsFile({ name: 'Tool', partsReviewed: { 'tools.tool.version': '1.0.0' } }, [part('a', ['MIT text\n']), part('b', ['MIT text  \r\n', 'notice']), part('c', [])]);
  assert.match(text, /Tool/);
  assert.match(text, /tools\.tool\.version 1\.0\.0/);
  assert.match(text, /^a 1\.0, MIT: text 1$/m);
  assert.match(text, /^b 1\.0, MIT: text 1, text 2$/m);
  assert.match(text, /^c 1\.0, MIT: no text of its own, https:\/\/x\.example\/c$/m);
  assert.equal(text.match(/MIT text/g).length, 1);
  // The Apache licence ends with a copyright line of each project: the long part is there once.
  const apache = (who) => `Apache License\n  many terms\nEND OF TERMS AND CONDITIONS\n\nCopyright ${who}\n`;
  const two = textsFile({ name: 'Tool', partsReviewed: {} }, [part('a', [apache('A')]), part('b', [apache('B')])]);
  assert.equal(two.match(/many terms/g).length, 1);
  assert.match(two, /^b 1\.0, MIT: text 1, text 3$/m);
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
  bytes: async (url) => archive(url),
});
// An empty zip archive behind the address, so that every download has other bytes.
const archive = (url) => Buffer.concat([Buffer.from(url), Buffer.from('504b0506', 'hex'), Buffer.alloc(18)]);
const FORK_URL = 'https://proxy.golang.org/github.com/example/fork/@v/v0.1.1.zip';
const FORK = { name: 'github.com/example/fork', version: 'v0.1.1', licence: 'MPL-2.0', in: ['tool'], url: FORK_URL, sha256: sha(archive(FORK_URL)), text: 'licences/MPL-2.0.txt' };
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
  // The licence texts are written when the version moves or the file is missing, and not otherwise.
  assert.match(r.texts.get('tool'), /tools\.tool\.version 1\.0\.0/);
  assert.match(r.texts.get('tool'), /^github\.com\/Example\/Indirect\/v2 v2\.0\.0, MIT: no text of its own, https:/m);
  assert.equal((await review(doc, VERSIONS, net(), { write: true })).texts.size, 0);
  assert.equal((await review(doc, VERSIONS, net(), { write: true, hasTexts: () => false })).texts.size, 1);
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

test('review: a part that was entered by hand is not missing when the lock file names it too', async () => {
  const doc = { components: [component({ parts: [{ ...FORK, licence: 'LGPL-3.0-or-later', byHand: true }] })] };
  assert.deepEqual((await review(doc, VERSIONS, net({ 'github.com/example/fork': 'LGPL-3.0+' }))).problems, []);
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
  const plan = { files: [{ file: 'parts/a.zip', url: 'https://x.example/a.zip', sha256: sha(archive('https://x.example/a.zip')) }] };
  await collect(plan, out, net());
  assert.deepEqual(readFileSync(join(out, 'parts/a.zip')), archive('https://x.example/a.zip'));
  const bad = { files: [{ file: 'parts/b.zip', url: 'https://x.example/b.zip', sha256: '0'.repeat(64) }] };
  await assert.rejects(collect(bad, out, net()), /b\.zip.*checksum/);
  assert.ok(!existsSync(join(out, 'parts/b.zip')));
});
