// Tests for the review of what the programs of the thread image contain. Run: node --test 'dev/licences/*.test.mjs'
// They use no network: the lookups and the downloads are passed in.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

import { cargoParts, cargoTree, collect, goModules, isFree, licenceTexts, makersPlace, pnpmParts, review, reviewedTexts, textsFile, yarnParts } from './parts.mjs';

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

test('yarn.lock: what the package itself needs when it runs, through the packages of the project', async () => {
  const lock = `__metadata:
  version: 8

"@x/cli@workspace:^, @x/cli@workspace:packages/cli":
  version: 0.0.0-use.local
  resolution: "@x/cli@workspace:packages/cli"
  dependencies:
    "@x/core": "workspace:^"
    both: "npm:^2.0.0"
    only-for-tests: "npm:^1.0.0"
  languageName: unknown

"@x/core@workspace:^, @x/core@workspace:packages/core":
  resolution: "@x/core@workspace:packages/core"
  dependencies:
    patched: "npm:^1.0.0"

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

"only-for-tests@npm:^1.0.0":
  resolution: "only-for-tests@npm:1.0.0"
`;
  const manifests = {
    '.': { resolutions: { 'patched@^1.0.0': 'patch:patched@npm%3A1.0.0#~/a.patch' } },
    'packages/cli': { dependencies: { '@x/core': 'workspace:^', both: '^2.0.0' }, devDependencies: { 'only-for-tests': '^1.0.0' } },
    'packages/core': { dependencies: { patched: '^1.0.0' } },
  };
  assert.deepEqual(names(await yarnParts(lock, '@x/cli', async (dir) => manifests[dir])), ['both 2.3.0', 'deep 3.0.1', 'patched 1.0.0']);
  // Nothing is left out in silence.
  await assert.rejects(yarnParts(lock.replace('"deep@npm:^3.0.0":', '"deep@npm:^4.0.0":'), '@x/cli', async (dir) => manifests[dir]), /deep@npm:\^3\.0\.0/);
});

test('licence texts: a crate that brings C code along has the licences of that code too', () => {
  const dir = mkdtempSync(join(tmpdir(), 'parts-'));
  mkdirSync(join(dir, 'x-1.0.0/vendor/lib'), { recursive: true });
  writeFileSync(join(dir, 'x-1.0.0/LICENSE'), 'the wrapper');
  writeFileSync(join(dir, 'x-1.0.0/vendor/lib/COPYING'), 'the library');
  execFileSync('tar', ['-czf', 'x.tgz', '-C', '.', 'x-1.0.0'], { cwd: dir });
  const bytes = readFileSync(join(dir, 'x.tgz'));
  assert.deepEqual(licenceTexts(bytes, 'https://x.example/x.crate'), ['the wrapper']);
  assert.deepEqual(licenceTexts(bytes, 'https://x.example/x.crate', undefined, true), ['the wrapper', 'the library']);
});

test('the place at the maker: the repository and the commit that a package names', () => {
  const crate = { 'Cargo.toml': 'repository = "https://github.com/example/forked/tree/main/sub"\n', '.cargo_vcs_info.json': '{"git":{"sha1":"abc123"},"path_in_vcs":"sub"}' };
  assert.deepEqual(makersPlace(crate), { repo: 'example/forked', commit: 'abc123', dir: 'sub' });
  assert.deepEqual(makersPlace({ 'package.json': '{"repository":{"url":"git+https://github.com/example/pkg.git","directory":"packages/a"}}' }, 'def456'), { repo: 'example/pkg', commit: 'def456', dir: 'packages/a' });
  assert.equal(makersPlace({ 'package.json': '{"repository":"https://git.example/pkg"}' }, 'def456'), null);
  assert.equal(makersPlace({ 'Cargo.toml': 'repository = "https://github.com/example/forked"\n' }), null);
});

test('a text from the reviewed list: the bytes have to be the reviewed ones', async () => {
  const pages = { 'https://x.example/LICENSE': 'the text', 'https://x.example/README.md': '# A\nabout\n## License\nthe terms\n### More\nstill the terms\n## Next\nother\n', 'https://x.example/MIT.txt': 'MIT License\n\nCopyright (c) <year> <copyright holders>\n\nPermission is granted\n' };
  const bytes = async (url) => Buffer.from(pages[url]);
  const from = (url) => ({ url, sha256: sha(pages[url]) });
  assert.deepEqual(await reviewedTexts({ from: [from('https://x.example/LICENSE')] }, { bytes }), ['the text']);
  assert.deepEqual(await reviewedTexts({ from: [{ ...from('https://x.example/README.md'), heading: 'License' }] }, { bytes }), ['## License\nthe terms\n### More\nstill the terms\n']);
  // The standard text says that it is one, and names the authors.
  const [standard] = await reviewedTexts({ from: [{ ...from('https://x.example/MIT.txt'), standard: 'MIT', authors: 'Maya Lind' }] }, { bytes });
  assert.match(standard, /no text .* standard text of MIT.*Maya Lind/s);
  assert.match(standard, /Copyright \(c\) Maya Lind\n/);
  await assert.rejects(reviewedTexts({ from: [{ url: 'https://x.example/LICENSE', sha256: 'a'.repeat(64) }] }, { bytes }), /checksum/);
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

test('cargo tree: the crates in the program, not what only builds it', () => {
  const list = 'tool v1.0.0 (/work/tool)\nboth v2.0.0\nforked v0.5.0 (https://github.com/example/forked.git?rev=abc#abcdef01)\nmacros v1.0.0 (proc-macro)\nboth v2.0.0 (*)\n';
  assert.deepEqual([...cargoTree(list)], ['both 2.0.0', 'forked 0.5.0']);
});

test('the file of a program: every part, a text that is the same only once, and none without a text', () => {
  const part = (name, texts) => ({ name, version: '1.0', licence: 'MIT', in: ['tool'], url: `https://x.example/${name}`, texts });
  const text = textsFile({ name: 'Tool', partsReviewed: { 'tools.tool.version': '1.0.0' } }, [part('a', ['MIT text\n']), part('b', ['MIT text  \r\n', 'notice']), { ...part('c', ['notice']), note: 'the version itself has none' }]);
  assert.match(text, /Tool/);
  assert.match(text, /tools\.tool\.version 1\.0\.0/);
  assert.match(text, /^a 1\.0, MIT: text 1$/m);
  assert.match(text, /^b 1\.0, MIT: text 1, text 2$/m);
  assert.match(text, /^c 1\.0, MIT: text 2 \(the version itself has none\)$/m);
  assert.throws(() => textsFile({ name: 'Tool', partsReviewed: {} }, [part('d', [])]), /d 1\.0/);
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
  own: async (p) => ({ texts: [`the licence of ${p.name}`], place: null }),
  atMaker: async () => [],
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
  assert.deepEqual((await review(doc, VERSIONS, net(), { write: true })).problems, []);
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
  assert.match(r.texts.get('tool'), /tools\.tool\.version 1\.0\.0/);
  assert.match(r.texts.get('tool'), /^github\.com\/Example\/Indirect\/v2 v2\.0\.0, MIT: text 1$/m);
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

const NO_TEXT = 'github.com/Example/Indirect/v2';
const withoutText = (over = {}) => ({ ...net(), own: async (p) => ({ texts: p.name === NO_TEXT ? [] : ['its text'], place: { repo: 'example/indirect', commit: 'abc', dir: '' } }), ...over });
const LICENCE = { url: 'https://raw.example/indirect/abc/LICENSE', sha256: sha('from the maker') };
const reads = { bytes: async (url) => (url === LICENCE.url ? Buffer.from('from the maker') : archive(url)) };

test('review: a part without a licence text is a finding, and no file is written for its program', async () => {
  const r = await review({ components: [component()] }, VERSIONS, withoutText(), { write: true });
  assert.match(r.problems.join('\n'), /tool: no licence text: github\.com\/Example\/Indirect\/v2 v2\.0\.0 \(MIT\).*example\/indirect.*parts-texts\.json/);
  assert.equal(r.texts.size, 0);
});

test('review: a text from the reviewed list, for this version only', async () => {
  const list = [{ parts: [`${NO_TEXT} v2.0.0`], from: [LICENCE], note: 'added to the repository later' }];
  const r = await review({ components: [component()] }, VERSIONS, withoutText(reads), { write: true, list });
  assert.deepEqual(r.problems, []);
  assert.match(r.texts.get('tool'), /v2 v2\.0\.0, MIT: text \d \(added to the repository later\)$/m);
  assert.match(r.texts.get('tool'), /^from the maker$/m);
  // What a person wrote down for another version is not taken over, and nothing is looked up instead.
  const old = [{ ...list[0], parts: [`${NO_TEXT} v1.0.0`] }];
  const r2 = await review({ components: [component()] }, VERSIONS, withoutText({ ...reads, atMaker: async () => [LICENCE] }), { write: true, list: old });
  assert.match(r2.problems.join('\n'), /no licence text: .*v2\.0\.0.*for v1\.0\.0: added to the repository later/);
  assert.deepEqual(r2.list, old);
});

test('review --write: looks at the maker, at the commit of the version, and writes down address and checksum', async () => {
  const net2 = withoutText({ ...reads, atMaker: async (place) => (place.commit === 'abc' ? [LICENCE] : []) });
  const r = await review({ components: [component()] }, VERSIONS, net2, { write: true, list: [{ parts: ['gone 1.0.0'], from: [LICENCE] }] });
  assert.deepEqual(r.problems, []);
  assert.deepEqual(r.list, [{ parts: [`${NO_TEXT} v2.0.0`], from: [LICENCE] }]);
  // Without --write it is a finding: the list is reviewed by a person who reads the diff.
  assert.match((await review({ components: [component()] }, VERSIONS, net2)).problems.join('\n'), /no licence text/);
});

test("review: the language's own library, which no lock file names", async () => {
  const doc = { components: [component({ partsAlso: [{ name: "Go's standard library", version: '(any)', licence: 'BSD-3-Clause' }] })] };
  const r = await review(doc, VERSIONS, { ...net(), bytes: reads.bytes }, { write: true, list: [{ parts: ["Go's standard library (any)"], from: [LICENCE], note: 'the version is the choice of the maker' }] });
  assert.deepEqual(r.problems, []);
  assert.match(r.texts.get('tool'), /^Go's standard library \(any\), BSD-3-Clause: text \d \(the version/m);
});

test('review: the committed file with the texts has to be the current one', async () => {
  const doc = { components: [component()] };
  const text = (await review(doc, VERSIONS, net(), { write: true })).texts.get('tool');
  assert.deepEqual((await review(doc, VERSIONS, net(), { current: () => text })).problems, []);
  assert.match((await review(doc, VERSIONS, net(), { current: () => null })).problems.join('\n'), /tool: PARTS\.txt/);
});

test('review: a crate that is only in the lock file is not in the program', async () => {
  const from = { in: 'tool', kind: 'cargo', versionKey: 'tools.tool.version', url: 'https://raw.example/tool/v{version}/Cargo.lock', roots: ['tool'], source: { url: 'https://raw.example/tool/v{version}.tar.gz', manifest: 'Cargo.toml' } };
  const doc = { components: [component({ parts: [], partsFrom: [from] })] };
  const cargo = (crates) => ({ ...net(), text: async () => LOCK, crates: async () => new Set(crates) });
  const r = await review(doc, VERSIONS, cargo(['both 2.0.0']), { write: true });
  assert.match(r.texts.get('tool'), /^both 2\.0\.0, MIT: text 1$/m);
  assert.doesNotMatch(r.texts.get('tool'), /helper|forked/);
  // A crate that the lock file does not have means that the two are not of the same version.
  await assert.rejects(review(doc, VERSIONS, cargo(['both 2.0.0', 'other 1.0.0'])), /other 1\.0\.0/);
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
