// Unit tests for the third-party notices generator (OS1c). Run: node --test dev/licences/
import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, statSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  buildArtifact,
  checkOutputs,
  readCargo,
  parsePnpmJson,
  mergeGoReports,
  readGoCsv,
  readNpmLock,
  readPnpm,
  renderNotices,
  renderRoot,
  resolveTexts,
} from './notices.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, '..', '..');
const fx = join(here, 'fixtures', 'notices');
const json = (name) => JSON.parse(readFileSync(join(fx, name), 'utf8'));
const supplementalDir = join(fx, 'supplemental');
const cargo = (pkg = 'app', extra = {}) =>
  readCargo(json('cargo.json'), { package: pkg, baseDir: fx, skip: [], ...extra });
const names = (entries) => entries.map((e) => `${e.name}@${e.version}`);

test('the Cargo closure keeps normal dependencies and drops dev and build ones', () => {
  assert.deepEqual(names(cargo()), ['dep-a@1.0.0', 'dep-nolic@0.3.0', 'shared-d@2.0.0']);
});

test('a workspace crate of ours is excluded from the list but its dependencies stay', () => {
  const list = names(cargo());
  assert.ok(!list.some((n) => n.startsWith('ours@') || n.startsWith('app@')));
  assert.ok(list.includes('dep-nolic@0.3.0'));
});

test('a package named in skip is not traversed', () => {
  assert.deepEqual(names(cargo('app', { skip: ['dep-a'] })), ['dep-nolic@0.3.0']);
});

test('the pnpm reader flattens versions and paths and drops our own packages', () => {
  const entries = readPnpm(json('pnpm.json'), { baseDir: fx, own: ['@wrapt/*'] });
  assert.deepEqual(names(entries), [
    'dual-example@2.1.0',
    'dual-example@2.2.0',
    'left-pad-example@1.0.0',
  ]);
  assert.equal(entries[2].licence, 'MIT');
  assert.equal(entries[2].source, 'https://example.test/left-pad');
  assert.ok(entries[0].dir.endsWith('js/dual-example'));
});

test('the Go reader parses the extended CSV and drops our own modules', () => {
  const entries = readGoCsv(readFileSync(join(fx, 'go-notices.csv'), 'utf8'), {
    baseDir: fx,
    own: ['github.com/wrapt-example/*'],
  });
  assert.deepEqual(names(entries), ['example.test/mod-a@v1.2.3', 'example.test/mod-b@v0.4.0']);
  assert.equal(entries[1].licence, 'BSD-3-Clause');
  assert.deepEqual(entries[0].files, [join(fx, 'go/mod-a-LICENSE')]);
});

test('texts come from licence files, with CRLF normalised, or from the supplemental file', () => {
  const list = cargo();
  const byName = Object.fromEntries(
    list.map((e) => [e.name, resolveTexts(e, { supplementalDir })]),
  );
  assert.equal(byName['dep-a'].length, 2);
  assert.ok(!byName['shared-d'][0].includes('\r'));
  assert.equal(byName['dep-nolic'][0], 'Zlib fictional text for dep-nolic');
});

test('texts in a LICENSES directory (REUSE style) are read too', () => {
  const entry = {
    ecosystem: 'rust',
    name: 'dep-reuse',
    version: '1.0.0',
    licence: 'MIT',
    dir: join(fx, 'crates/dep-reuse'),
  };
  assert.deepEqual(resolveTexts(entry, { supplementalDir }), ['Reuse style MIT text']);
});

test('a package with no licence text and no supplemental file is an error naming it', () => {
  const [entry] = cargo().filter((e) => e.name === 'dep-nolic');
  assert.throws(
    () => resolveTexts(entry, { supplementalDir: join(fx, 'nowhere') }),
    /dep-nolic 0\.3\.0/,
  );
});

const render = () => {
  const entries = cargo().map((e) => ({ ...e, texts: resolveTexts(e, { supplementalDir }) }));
  return renderNotices({ title: 'app', entries, extra: [] });
};

test('identical licence texts are grouped once, listing every package', () => {
  const out = render();
  const mit = 'Copyright (c) 2026 Example Holder';
  assert.equal(out.split(mit).length - 1, 1);
  assert.match(out, /Applies to: dep-a 1\.0\.0, shared-d 2\.0\.0/);
});

test('the fence is longer than any backtick run in a licence text', () => {
  assert.match(render(), /````text\nApache fictional text with ``` fence inside\n````/);
});

test('output is sorted, byte-identical on a second run, with no absolute paths or timestamps', () => {
  const a = render();
  assert.equal(a, render());
  const rows = a.split('\n').filter((l) => l.startsWith('| dep-') || l.startsWith('| shared-'));
  assert.deepEqual(
    rows.map((r) => r.split(' | ')[0]),
    ['| dep-a', '| dep-nolic', '| shared-d'],
  );
  assert.ok(!a.includes(fx) && !a.includes('/Users/'));
  assert.ok(!/\b20\d\d-\d\d-\d\dT/.test(a));
  assert.ok(a.endsWith('\n') && !a.endsWith('\n\n'));
});

const config = () => ({
  ownPackages: ['@wrapt/*'],
  skipRustPackages: [],
  artifacts: [
    { id: 'app', ecosystem: 'rust', package: 'app', output: 'out/app.md', vendored: ['vend'] },
    {
      id: 'webby',
      ecosystem: 'js',
      filter: 'webby',
      output: 'out/webby.md',
      vendored: [],
      fonts: ['fnt'],
    },
  ],
  fonts: [
    {
      id: 'fnt',
      name: 'Fnt',
      version: '1.0.0',
      licence: 'OFL-1.1',
      source: 'https://example.test/fnt',
      text: 'vendor/LICENSE',
    },
  ],
  root: 'INDEX.md',
});
const vendored = () => ({
  items: [
    {
      id: 'vend',
      name: 'Vend',
      version: '1',
      licence: 'MIT',
      holder: 'H',
      source: 'https://example.test/v',
      path: 'vendor',
      licencePath: 'vendor/LICENSE',
      shipped: true,
    },
  ],
});
const inputs = () => ({ cargo: json('cargo.json'), pnpm: { webby: json('pnpm.json') } });
const ctx = (dir) => ({
  repoRoot: fx,
  outRoot: dir,
  supplementalDir,
  config: config(),
  vendored: vendored(),
  inputs: inputs(),
});

test('a vendored item is listed with its licence text; fonts go with the artifact that names them', () => {
  const app = buildArtifact(config().artifacts[0], ctx(fx));
  assert.match(app, /Vend \(vendored\)/);
  assert.match(app, /Vendored fictional MIT text/);
  const web = buildArtifact(config().artifacts[1], ctx(fx));
  assert.match(web, /Fnt \(font\)/);
});

test('a vendored item whose licence path is missing is an error', () => {
  const c = ctx(fx);
  c.vendored = { items: [{ ...vendored().items[0], licencePath: 'vendor/NOPE' }] };
  assert.throws(() => buildArtifact(config().artifacts[0], c), /vendor\/NOPE/);
});

test('the root index lists every artifact, the vendored material and the fonts', () => {
  const out = renderRoot(config(), vendored());
  for (const needle of ['out/app.md', 'out/webby.md', 'Vend', 'Fnt', 'https://example.test/fnt']) {
    assert.ok(out.includes(needle), needle);
  }
});

test('the root index names data an image fetches, with its licence, link and attribution', () => {
  const data = [
    {
      name: 'Atlas by Example',
      licence: 'CC-BY-4.0',
      licenceUrl: 'https://licence.example.test/by',
      source: 'https://atlas.example.test',
      attribution: 'Places by Example',
      image: 'server',
      path: '/app/atlas.db',
    },
  ];
  const out = renderRoot({ ...config(), data }, vendored());
  for (const needle of [
    '## Data in our images',
    'Atlas by Example',
    '[CC-BY-4.0](https://licence.example.test/by)',
    'https://atlas.example.test',
    'Places by Example',
    '`/app/atlas.db`',
  ]) {
    assert.ok(out.includes(needle), needle);
  }
  assert.ok(!renderRoot(config(), vendored()).includes('## Data'), 'no empty section');
});

test('the country table: the image has it where the notices say, and its own notice names it', () => {
  const cfg = JSON.parse(readFileSync(join(here, 'notices.json'), 'utf8'));
  const images = JSON.parse(readFileSync(join(here, 'images.json'), 'utf8')).images;
  const table = cfg.data.find((d) => d.id === 'dbip-country-lite');
  assert.equal(table.licence, 'CC-BY-4.0');
  const image = images[table.image];
  const dockerfile = readFileSync(join(root, image.dockerfile), 'utf8');
  assert.ok(dockerfile.includes(`COUNTRY_DB=${table.path}`), table.path);
  const notice = readFileSync(join(root, 'images', table.image, 'SOURCE-NOTICE.txt'), 'utf8');
  for (const needle of [table.path, table.source, table.licenceUrl, table.attribution]) {
    assert.ok(notice.includes(needle), `SOURCE-NOTICE.txt: ${needle}`);
  }
  assert.match(readFileSync(join(root, 'LICENSES.md'), 'utf8'), /DB-IP.*CC BY 4\.0/);
});

test('check passes when files are equal and fails naming a stale or missing file', () => {
  const dir = mkdtempSync(join(tmpdir(), 'notices-'));
  const expected = new Map([['out/app.md', 'hello\n']]);
  assert.deepEqual(checkOutputs(expected, dir), ['out/app.md']);
  mkdirSync(join(dir, 'out'));
  writeFileSync(join(dir, 'out/app.md'), 'stale\n');
  assert.deepEqual(checkOutputs(expected, dir), ['out/app.md']);
  writeFileSync(join(dir, 'out/app.md'), 'hello\n');
  assert.deepEqual(checkOutputs(expected, dir), []);
});

test('the committed configuration is consistent: outputs are unique, vendored ids and fonts exist', () => {
  const cfg = JSON.parse(readFileSync(join(here, 'notices.json'), 'utf8'));
  const vend = JSON.parse(readFileSync(join(here, 'vendored.json'), 'utf8'));
  const outputs = [...cfg.artifacts.map((a) => a.output), cfg.root];
  assert.equal(new Set(outputs).size, outputs.length);
  const ids = new Set(vend.items.map((i) => i.id));
  const fonts = new Set(cfg.fonts.map((f) => f.id));
  for (const a of cfg.artifacts) {
    for (const v of a.vendored) assert.ok(ids.has(v), `${a.id}: ${v}`);
    for (const f of a.fonts ?? []) assert.ok(fonts.has(f), `${a.id}: ${f}`);
  }
  const needed = [
    'desktop',
    'toolchain',
    'wrapt-server',
    'wrapt-worker',
    'wrapt-collect',
    'wrapt',
    'wrapt-sandbox',
    'wrapt-threadd',
    'web',
  ];
  for (const id of needed)
    assert.ok(
      cfg.artifacts.some((a) => a.id === id),
      id,
    );
});

test('vendored.json: every path exists and is annotated in REUSE.toml with the same licence', () => {
  const vend = JSON.parse(readFileSync(join(here, 'vendored.json'), 'utf8'));
  const reuse = readFileSync(join(root, 'REUSE.toml'), 'utf8');
  const blocks = reuse
    .split('[[annotations]]')
    .slice(1)
    .map((b) => ({
      paths: [...(b.match(/^path\s*=\s*(.+)$/m)?.[1].matchAll(/"([^"]+)"/g) ?? [])].map(
        (m) => m[1],
      ),
      licence: b.match(/SPDX-License-Identifier\s*=\s*"([^"]+)"/)?.[1],
    }));
  const globToRe = (g) =>
    new RegExp(
      `^${g
        .replace(/[.+^${}()|[\]\\]/g, '\\$&')
        .replace(/\*\*/g, '\u0000')
        .replace(/\*/g, '[^/]*')
        .replaceAll('\u0000', '.*')}$`,
    );
  // A directory path counts as annotated when a file inside it would match.
  const annotation = (path) => {
    const probes = statSync(join(root, path)).isDirectory() ? [`${path}/LICENSE`] : [path];
    let found;
    for (const b of blocks)
      if (b.paths.some((g) => probes.some((p) => globToRe(g).test(p)))) found = b.licence;
    return found;
  };
  for (const item of vend.items) {
    assert.ok(existsSync(join(root, item.path)), `${item.id}: ${item.path} exists`);
    assert.ok(existsSync(join(root, item.licencePath)), `${item.id}: ${item.licencePath} exists`);
    assert.equal(annotation(item.path), item.licence, `${item.id}: REUSE licence of ${item.path}`);
    assert.equal(
      annotation(item.licencePath),
      item.licence,
      `${item.id}: REUSE licence of ${item.licencePath}`,
    );
  }
});

test('the web bundle names the vendored agent logos (TC1): Lobe Icons, MIT, with the upstream text', () => {
  const cfg = JSON.parse(readFileSync(join(here, 'notices.json'), 'utf8'));
  const vend = JSON.parse(readFileSync(join(here, 'vendored.json'), 'utf8'));
  const item = vend.items.find((i) => i.id === 'lobe-icons');
  assert.ok(item, 'vendored.json lists lobe-icons');
  assert.equal(item.licence, 'MIT');
  assert.equal(item.path, 'packages/ui/src/glyphs/agent-logos');
  assert.equal(item.shipped, true);
  const text = readFileSync(join(root, item.licencePath), 'utf8');
  assert.match(text, /^MIT License\n\nCopyright \(c\) 2023 LobeHub\n/);
  assert.equal(item.holder, 'Copyright (c) 2023 LobeHub');
  const web = cfg.artifacts.find((a) => a.id === 'web');
  assert.ok(web.vendored.includes('lobe-icons'), 'the web artifact carries the notice');
});

test('the font licence texts exist, name their holders and are annotated OFL-1.1 in REUSE.toml', () => {
  const cfg = JSON.parse(readFileSync(join(here, 'notices.json'), 'utf8'));
  const reuse = readFileSync(join(root, 'REUSE.toml'), 'utf8');
  assert.ok(existsSync(join(root, 'LICENSES', 'OFL-1.1.txt')));
  for (const font of cfg.fonts) {
    const text = readFileSync(join(root, font.text), 'utf8');
    assert.match(text, /^Copyright .*Project Authors/m, font.id);
    assert.match(text, /SIL OPEN FONT LICENSE Version 1\.1/, font.id);
    const block = reuse.split('[[annotations]]').find((b) => b.includes(`"${font.text}"`));
    assert.ok(block, `${font.text} annotated`);
    assert.match(block, /SPDX-License-Identifier = "OFL-1\.1"/);
    assert.match(
      block,
      new RegExp(
        `SPDX-FileCopyrightText = "${text.match(/^(Copyright .*)$/m)[1].replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}"`,
      ),
    );
  }
});

test('parsePnpmJson treats the plain "No licenses" output as an empty report', () => {
  const text = readFileSync(join(fx, 'pnpm-empty.txt'), 'utf8');
  assert.deepEqual(parsePnpmJson(text), {});
  assert.deepEqual(readPnpm(parsePnpmJson(text), { baseDir: root }), []);
  assert.deepEqual(parsePnpmJson('{"MIT":[]}'), { MIT: [] });
  assert.throws(() => parsePnpmJson('garbage'));
});

test('allowMissing keeps a package without a licence text and marks it (artifact regeneration only)', () => {
  const [entry] = cargo().filter((e) => e.name === 'dep-nolic');
  const texts = resolveTexts(entry, { supplementalDir: join(fx, 'nowhere'), allowMissing: true });
  assert.equal(texts.length, 1);
  assert.match(texts[0], /LICENCE TEXT MISSING/);
});

test('JS selection uses --filter-prod so dev dependencies of workspace packages stay out', () => {
  const src = readFileSync(join(here, 'notices.mjs'), 'utf8');
  assert.match(src, /'--filter-prod'/);
  assert.doesNotMatch(src, /'--filter',/);
});

test('texts in a .licenses directory are read next to the root LICENSE (granit-parser style)', () => {
  const entry = {
    ecosystem: 'rust',
    name: 'dep-dotlic',
    version: '1.0.0',
    licence: 'MIT',
    dir: join(fx, 'crates/dep-dotlic'),
  };
  const texts = resolveTexts(entry, { supplementalDir });
  assert.equal(texts.length, 2);
  assert.ok(texts.some((t) => t.includes('Example Holder One')));
});

test('Go reports of several platforms merge, keeping Windows-only modules once', () => {
  const linux = 'example.test/mod-a,v1.0.0,MIT,/x/a/LICENSE\n';
  const windows =
    'example.test/mod-a,v1.0.0,MIT,/x/a/LICENSE\nexample.test/sys,v0.38.0,BSD-3-Clause,/x/sys/LICENSE\n';
  const merged = mergeGoReports([linux, windows]);
  const entries = readGoCsv(merged, { baseDir: '/', own: [] });
  assert.deepEqual(
    entries.map((e) => e.name),
    ['example.test/mod-a', 'example.test/sys'],
  );
});

test('the Go reports are gathered for linux, windows and darwin', () => {
  const src = readFileSync(join(here, 'notices.mjs'), 'utf8');
  for (const os of ['linux', 'windows', 'darwin']) assert.match(src, new RegExp(`'${os}'`));
});

// ---- OV3 G5a: the desktop and toolchain artifacts ------------------------------------

const lockOf = (name = 'package-lock.json') => json(`npm/${name}`);
const npmDir = join(fx, 'npm-modules');
const npmRead = (omit = []) => readNpmLock(lockOf(), { baseDir: join(fx, 'npm'), omit, modulesDir: npmDir });

test('the npm lock reader lists every installed package, nested ones by their own name', () => {
  assert.deepEqual(names(npmRead()), [
    '@ex/core@2.0.0',
    '@ex/core-darwin-arm64@2.0.0-darwin-arm64',
    '@ex/core-linux-x64@2.0.0-linux-x64',
    'both-dev-opt@1.1.0',
    'lib-a@1.0.0',
    'lib-nested@0.2.0',
    'plain-opt@4.0.0',
    'tool-dev@3.0.0',
  ]);
  const nested = npmRead().find((e) => e.name === 'lib-nested');
  assert.equal(nested.dir, join(npmDir, 'lib-a/node_modules/lib-nested'));
  assert.equal(nested.licence, 'ISC');
  assert.equal(nested.source, 'https://www.npmjs.com/package/lib-nested');
});

test('--omit=dev and --omit=optional drop what npm ci would not install', () => {
  assert.deepEqual(names(npmRead(['dev'])).filter((n) => n.startsWith('tool-')), []);
  assert.ok(names(npmRead(['dev'])).includes('both-dev-opt@1.1.0'), 'devOptional stays with only dev omitted');
  const both = names(npmRead(['dev', 'optional']));
  assert.deepEqual(both, ['@ex/core@2.0.0', 'lib-a@1.0.0', 'lib-nested@0.2.0']);
});

test('a platform binary takes its parent package texts, whichever platform is installed', () => {
  const entries = npmRead();
  const parent = entries.find((e) => e.name === '@ex/core');
  for (const name of ['@ex/core-linux-x64', '@ex/core-darwin-arm64']) {
    assert.equal(entries.find((e) => e.name === name).dir, parent.dir, name);
  }
});

test('an npm lockfile without a packages table is an error', () => {
  assert.throws(() => readNpmLock({ lockfileVersion: 1 }, { baseDir: fx }), /lockfileVersion 2 or 3/);
});

const npmArtifact = (extra = {}) => ({
  id: 'toolchain',
  ecosystem: 'npm',
  lockfiles: [
    { path: 'npm/package-lock.json', omit: ['dev', 'optional'], modules: 'npm-modules' },
    { path: 'npm/package-lock-second.json', modules: 'npm-modules' },
  ],
  node: {
    name: 'Node.js',
    version: '0.0.0',
    licence: 'MIT',
    source: 'https://example.test/node',
    text: 'npm-node/LICENSE',
  },
  output: 'out/toolchain.md',
  vendored: [],
  ...extra,
});

test('an npm artifact lists its trees once each package, and the Node.js runtime with its licence', () => {
  const out = buildArtifact(npmArtifact(), ctx(fx));
  for (const needle of [
    '| lib-a | 1.0.0 | MIT |',
    '| lib-b | 5.0.0 | MIT |',
    '| lib-nested | 0.2.0 | ISC |',
    '| Node.js (runtime) | 0.0.0 | MIT |',
    'Node fictional licence text',
    'ISC fictional text for lib-nested',
  ]) {
    assert.ok(out.includes(needle), needle);
  }
  assert.equal(out.split('| lib-a |').length - 1, 1, 'lib-a is in both trees and listed once');
  assert.ok(!out.includes('tool-dev'), 'omitted dev packages stay out');
  assert.ok(!out.includes(fx) && !out.includes('/Users/'));
});

test('an npm artifact names the missing node_modules and the npm ci command', () => {
  const art = npmArtifact({ lockfiles: [{ path: 'npm/package-lock.json', omit: ['dev', 'optional'] }] });
  assert.throws(
    () => buildArtifact(art, ctx(fx)),
    /npm\/node_modules is missing.*npm ci --ignore-scripts --omit=dev --omit=optional/,
  );
});

test('a Rust artifact with a manifest reads that manifest metadata, not the root workspace', () => {
  const art = { id: 'shell', ecosystem: 'rust', package: 'app', manifest: 'shell/Cargo.toml', output: 'out/shell.md', vendored: [] };
  const c = ctx(fx);
  c.inputs = { cargo: null, cargoManifests: { 'shell/Cargo.toml': json('cargo.json') }, pnpm: {} };
  assert.match(buildArtifact(art, c), /dep-a/);
});

test('the committed desktop and toolchain artifacts point at real inputs and follow the pins', () => {
  const cfg = JSON.parse(readFileSync(join(here, 'notices.json'), 'utf8'));
  const desktop = cfg.artifacts.find((a) => a.id === 'desktop');
  assert.equal(desktop.ecosystem, 'rust');
  assert.equal(desktop.package, 'wrapt-desktop');
  assert.ok(existsSync(join(root, desktop.manifest)), desktop.manifest);
  const toolchain = cfg.artifacts.find((a) => a.id === 'toolchain');
  assert.equal(toolchain.ecosystem, 'npm');
  // The bundle stages exactly these trees (xtask/src/host_toolchain.rs).
  assert.deepEqual(
    toolchain.lockfiles.map((l) => l.path),
    ['images/thread/agent-driver/package-lock.json', 'images/thread/layers/anthropic/sdk/package-lock.json'],
  );
  for (const l of toolchain.lockfiles) assert.ok(existsSync(join(root, l.path)), l.path);
  assert.deepEqual(toolchain.lockfiles[1].omit, ['dev', 'optional'], 'agent-sdk installs with --omit=dev --omit=optional');
  assert.ok(existsSync(join(root, toolchain.node.text)), toolchain.node.text);
  const pins = readFileSync(join(root, 'xtask/node-pins.toml'), 'utf8');
  assert.equal(toolchain.node.version, pins.match(/^version = "([^"]+)"/m)[1]);
});
