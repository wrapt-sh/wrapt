// Tests for the image notice, inventory and source tooling (OS1c-3). Run: node --test dev/licences/
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { buildPushSteps, classifyToken, isAllowedByDockerignore, main } from './image-sources.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, '..', '..');
const fx = (...p) => join(here, 'fixtures', 'images', ...p);
const HEADER = 'package\tversion\tarch\tsource\tsource_version\tlicences\n';

const tmp = () => mkdtempSync(join(tmpdir(), 'image-sources-'));
const write = (path, text) => {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
  return path;
};
const tsv = (rows) => HEADER + rows.map((r) => r.join('\t')).join('\n') + '\n';
const row = (pkg, licences, { source = pkg, version = '1.0', arch = 'amd64' } = {}) => [pkg, version, arch, source, version, licences];

const config = (images = {}, extra = {}) => ({
  denyTokens: ['AGPL', 'SSPL', 'Proprietary', 'non-free', 'CC-BY-NC', 'BUSL'],
  copyleftPattern: ['GPL', 'LGPL', 'MPL', 'EPL', 'CDDL', 'EUPL', 'OSL', 'CPL', 'CeCILL'],
  permissive: ['MIT', 'Expat', 'BSD', 'Apache', 'ISC', 'Zlib', 'public-domain', 'X11', 'PSF', 'OpenSSL'],
  images,
  ...extra,
});
const image = (over = {}) => ({
  dockerfile: 'images/x/Dockerfile',
  target: 'x',
  dockerignore: 'images/x/Dockerfile.dockerignore',
  published: 'public-candidate',
  docRoot: '/usr/share/doc/wrapt/',
  copiedInputs: [],
  generatedOutputs: [],
  allowlist: [],
  ...over,
});
const writeConfig = (dir, images, extra) => write(join(dir, 'images.json'), JSON.stringify(config(images, extra)));
const cli = (args) => main(args);

// ---- classification ------------------------------------------------------------------------------

test('classify: copyleft, permissive, unknown and denied tokens', () => {
  const cfg = config();
  for (const t of ['GPL-2+', 'LGPL-2.1', 'MPL-2.0', 'GPL (text)', 'LGPL (text)', 'EPL-1.0', 'CDDL-1.0', 'EUPL-1.2', 'OSL-3.0', 'CPL-1.0', 'CeCILL-2.1']) {
    assert.equal(classifyToken(t, cfg), 'copyleft', t);
  }
  for (const t of ['MIT', 'BSD-3-Clause', 'Apache-2.0', 'Expat', 'ISC', 'public-domain', 'Public Domain', 'Zlib', 'X11', 'PSF-2', 'OpenSSL']) {
    assert.equal(classifyToken(t, cfg), 'permissive', t);
  }
  for (const t of ['unknown', 'UNKNOWN', '', '  ', 'Weird-Licence-1']) assert.equal(classifyToken(t, cfg), 'unknown', JSON.stringify(t));
  for (const t of ['AGPL-3.0', 'SSPL-1.0', 'Proprietary', 'non-free', 'CC-BY-NC-4.0', 'BUSL-1.1']) {
    assert.equal(classifyToken(t, cfg), 'deny', t);
  }
});

// ---- check-inventory -----------------------------------------------------------------------------

const entry = (source, over = {}) => ({ source, class: 'gpl', note: 'reviewed', ...over });

const checkInventory = (rows, allowlist, extraArgs = []) => {
  const dir = tmp();
  const cfg = writeConfig(dir, { img: image({ allowlist }) });
  const inv = write(join(dir, 'inv.tsv'), tsv(rows));
  const report = join(dir, 'report.json');
  const result = cli(['check-inventory', '--config', cfg, '--image', 'img', '--inventory', inv, '--report', report, ...extraArgs]);
  return { ...result, report: existsSync(report) ? JSON.parse(readFileSync(report, 'utf8')) : null, dir };
};

test('check-inventory passes when every flagged source package is listed', () => {
  const r = checkInventory(
    [row('bash', 'GPL-3+'), row('libc6', 'LGPL-2.1;GPL-2+', { source: 'glibc' }), row('zlib1g', 'Zlib')],
    [entry('bash'), entry('glibc')],
  );
  assert.equal(r.code, 0, r.stderr);
  assert.deepEqual(r.report.flagged.map((f) => [f.source, f.allowlisted]), [['bash', true], ['glibc', true]]);
  assert.deepEqual(r.report.unreviewed, []);
});

test('check-inventory fails naming a new GPL package', () => {
  const r = checkInventory([row('bash', 'GPL-3+'), row('newtool', 'GPL-2')], [entry('bash')]);
  assert.equal(r.code, 1);
  assert.match(r.stderr, /UNREVIEWED.*newtool/);
  assert.deepEqual(r.report.unreviewed, ['newtool']);
  assert.equal(r.report.flagged.find((f) => f.source === 'newtool').allowlisted, false);
});

test('check-inventory treats unknown and empty licences as candidates needing review', () => {
  const r = checkInventory([row('mystery', 'unknown'), row('blank', '')], []);
  assert.equal(r.code, 1);
  assert.deepEqual(r.report.unreviewed, ['blank', 'mystery']);
});

test('check-inventory fails on a denied token, passes only with denyOverride and a reason', () => {
  const rows = [row('agpltool', 'AGPL-3.0')];
  let r = checkInventory(rows, [entry('agpltool')]);
  assert.equal(r.code, 1);
  assert.match(r.stderr, /DENIED.*agpltool/);
  r = checkInventory(rows, []);
  assert.equal(r.code, 1);
  assert.match(r.stderr, /DENIED.*agpltool/);
  r = checkInventory(rows, [entry('agpltool', { denyOverride: true, reason: 'Used as a separate program, reviewed 2026-11-23' })]);
  assert.equal(r.code, 0, r.stderr);
  r = checkInventory(rows, [entry('agpltool', { denyOverride: true })]);
  assert.equal(r.code, 2);
});

test('check-inventory: a stale allowlist entry is only a warning', () => {
  const r = checkInventory([row('bash', 'GPL-3+')], [entry('bash'), entry('gone')]);
  assert.equal(r.code, 0);
  assert.match(r.stderr, /WARN.*stale.*gone/);
  assert.deepEqual(r.report.stale, ['gone']);
});

test('check-inventory: the allowlist is keyed by source package and survives a version bump', () => {
  const r = checkInventory(
    [row('libc6', 'LGPL-2.1', { source: 'glibc', version: '2.41-9' }), row('libc-bin', 'LGPL-2.1', { source: 'glibc', version: '2.41-9' })],
    [entry('glibc')],
  );
  assert.equal(r.code, 0, r.stderr);
  assert.deepEqual(r.report.flagged[0].versions, ['2.41-9']);
  assert.deepEqual(r.report.flagged[0].packages, ['libc-bin', 'libc6']);
});

test('check-inventory merges several inventories (one per architecture)', () => {
  const dir = tmp();
  const cfg = writeConfig(dir, { img: image({ allowlist: [entry('bash'), entry('armonly')] }) });
  const a = write(join(dir, 'a.tsv'), tsv([row('bash', 'GPL-3+')]));
  const b = write(join(dir, 'b.tsv'), tsv([row('bash', 'GPL-3+', { arch: 'arm64' }), row('armpkg', 'MPL-2.0', { source: 'armonly', arch: 'arm64' })]));
  const r = cli(['check-inventory', '--config', cfg, '--image', 'img', '--inventory', a, '--inventory', b]);
  assert.equal(r.code, 0, r.stderr);
  assert.doesNotMatch(r.stderr, /stale/);
});

test('check-inventory: usage errors exit 2', () => {
  assert.equal(cli(['check-inventory']).code, 2);
  assert.equal(cli(['nope']).code, 2);
  const dir = tmp();
  const cfg = writeConfig(dir, { img: image() });
  assert.equal(cli(['check-inventory', '--config', cfg, '--image', 'missing', '--inventory', join(dir, 'x.tsv')]).code, 2);
  const bad = write(join(dir, 'bad.tsv'), 'a\tb\n1\t2\n');
  assert.equal(cli(['check-inventory', '--config', cfg, '--image', 'img', '--inventory', bad]).code, 2);
});

// ---- check-files ---------------------------------------------------------------------------------

test('check-files: every generated output and copied input under docRoot must exist and be non-empty', () => {
  const dir = tmp();
  const cfg = writeConfig(dir, {
    img: image({
      copiedInputs: [
        { src: 'LICENSE', dest: '/usr/share/doc/wrapt/' },
        { src: 'crates/a/THIRD_PARTY_NOTICES.md', dest: '/usr/share/doc/wrapt/notices/', as: 'a.md' },
        { src: 'dev/licences/image-inventory.sh', dest: '/usr/local/share/wrapt/' },
      ],
      generatedOutputs: ['/usr/share/doc/wrapt/image-inventory.tsv'],
    }),
  });
  const root = join(dir, 'extracted');
  write(join(root, 'LICENSE'), 'x\n');
  let r = cli(['check-files', '--config', cfg, '--image', 'img', '--root', root]);
  assert.equal(r.code, 1);
  assert.match(r.stderr, /image-inventory\.tsv/);
  assert.match(r.stderr, /notices\/a\.md/);
  assert.doesNotMatch(r.stderr, /image-inventory\.sh/);
  write(join(root, 'image-inventory.tsv'), '');
  write(join(root, 'notices', 'a.md'), 'a\n');
  r = cli(['check-files', '--config', cfg, '--image', 'img', '--root', root]);
  assert.equal(r.code, 1);
  assert.match(r.stderr, /empty.*image-inventory\.tsv/);
  write(join(root, 'image-inventory.tsv'), HEADER);
  r = cli(['check-files', '--config', cfg, '--image', 'img', '--root', root]);
  assert.equal(r.code, 0, r.stderr);
});

test('check-files: the web image checks /licenses/', () => {
  const dir = tmp();
  const cfg = writeConfig(dir, {
    img: image({ docRoot: '/licenses/', copiedInputs: [{ src: 'LICENSE', dest: '/licenses/' }, { src: 'NOTICE', dest: '/licenses/' }] }),
  });
  const root = write(join(dir, 'l', 'LICENSE'), 'x\n') && join(dir, 'l');
  const r = cli(['check-files', '--config', cfg, '--image', 'img', '--root', root]);
  assert.equal(r.code, 1);
  assert.match(r.stderr, /NOTICE/);
});

// ---- plan-sources --------------------------------------------------------------------------------

test('plan-sources: union by source and version, arches, non-apt references; golden output', () => {
  const dir = tmp();
  const cfg = writeConfig(dir, { img: image() });
  const args = [
    'plan-sources', '--config', cfg, '--image', 'img',
    '--inventory', `arm64=${fx('plan', 'arm64.tsv')}`,
    '--inventory', `amd64=${fx('plan', 'amd64.tsv')}`,
    '--components', fx('plan', 'components.json'),
  ];
  const r = cli(args);
  assert.equal(r.code, 0, r.stderr);
  const golden = readFileSync(fx('plan', 'expected.json'), 'utf8');
  assert.equal(r.stdout, golden);
  // deterministic: input order does not matter
  const again = cli([...args.slice(0, 5), '--inventory', `amd64=${fx('plan', 'amd64.tsv')}`, '--inventory', `arm64=${fx('plan', 'arm64.tsv')}`, '--components', fx('plan', 'components.json')]);
  assert.equal(again.stdout, golden);
});

test('plan-sources: skips non-flagged packages and works without components', () => {
  const dir = tmp();
  const cfg = writeConfig(dir, { img: image() });
  const inv = write(join(dir, 'i.tsv'), tsv([row('zlib1g', 'Zlib'), row('x', 'MIT')]));
  const r = cli(['plan-sources', '--config', cfg, '--image', 'img', '--inventory', `amd64=${inv}`]);
  assert.equal(r.code, 0);
  assert.deepEqual(JSON.parse(r.stdout), { image: 'img', apt: [], files: [], other: [] });
});

// Ubuntu's own packages and packages of Docker's repository, which has no source packages.
const mixed = (allowlist, rows = []) => {
  const dir = tmp();
  const cfg = writeConfig(dir, { img: image({ allowlist }) });
  const inv = write(join(dir, 'i.tsv'), tsv([
    row('bash', 'GPL-3+', { version: '5.2-1' }),
    row('tmux', 'unknown', { version: '3.4-1' }),
    row('containerd.io', 'Apache-2.0', { version: '2.4.2-1' }),
    row('docker-ce', 'unknown', { version: '5:29.9.2-1' }),
    ...rows,
  ]));
  const r = cli(['plan-sources', '--config', cfg, '--image', 'img', '--inventory', `amd64=${inv}`]);
  return { ...r, specs: r.stdout ? JSON.parse(r.stdout).apt.map((x) => x.spec) : null };
};
const permissive = (source, over = {}) => entry(source, { class: 'permissive-unrecognised-format', ...over });
const docker = (over = {}) => permissive('docker-ce', { vendor: 'download.docker.com', ...over });

test('plan-sources: a package reviewed as permissive needs no source, whoever made it', () => {
  const r = mixed([entry('bash'), permissive('tmux'), docker()]);
  assert.equal(r.code, 0, r.stderr);
  assert.deepEqual(r.specs, ['bash=5.2-1']);
  assert.match(r.stderr, /reviewed as permissive.*: docker-ce, tmux/);
});

test('plan-sources: an unreviewed package stays in the plan, and so does one whose licence became copyleft', () => {
  assert.deepEqual(mixed([entry('bash'), docker()]).specs, ['bash=5.2-1', 'tmux=3.4-1']);
  const r = mixed([entry('bash'), permissive('tmux'), docker()], [row('tmux-extra', 'GPL-2', { source: 'tmux', version: '3.4-1' })]);
  assert.equal(r.code, 0, r.stderr);
  assert.deepEqual(r.specs, ['bash=5.2-1', 'tmux=3.4-1']);
});

test('plan-sources: a copyleft package that is not from the distribution fails, because apt has no source of it', () => {
  const changed = mixed([entry('bash'), permissive('tmux'), docker()], [row('docker-ce-cli', 'GPL-2', { source: 'docker-ce', version: '5:29.9.2-1' })]);
  assert.equal(changed.code, 1);
  assert.match(changed.stderr, /docker-ce.*download\.docker\.com.*GPL-2/);
  assert.equal(changed.stdout, '');
  const reviewed = mixed([entry('bash'), permissive('tmux'), docker({ class: 'copyleft' })]);
  assert.equal(reviewed.code, 1);
  assert.match(reviewed.stderr, /docker-ce.*download\.docker\.com/);
});

// The packages say Apache-2.0 about themselves; the review found parts under other licences inside.
const reviewedDocker = (over = {}) => entry('docker-ce', { class: 'copyleft', vendor: 'download.docker.com', component: 'docker', versionKey: 'docker.engine', ...over });
const dockerRow = (version = '5:29.9.2-1~ubuntu.24.04~noble') => row('docker-ce', 'Apache-2.0', { version });
const PART = { name: 'github.com/example/mpl', version: 'v1.0.0', licence: 'MPL-2.0', in: ['dockerd'], url: 'https://proxy.example/mpl/v1.0.0.zip', sha256: 'a'.repeat(64) };
const planDocker = (allowlist, rows, component) => {
  const dir = tmp();
  const cfg = writeConfig(dir, { img: image({ allowlist }) });
  const inv = write(join(dir, 'i.tsv'), tsv(rows));
  const args = ['plan-sources', '--config', cfg, '--image', 'img', '--inventory', `amd64=${inv}`];
  if (component) args.push('--components', write(join(dir, 'components.json'), JSON.stringify({ components: [component] })));
  const r = cli(args);
  return { ...r, plan: r.stdout ? JSON.parse(r.stdout) : null };
};
const dockerComponent = (over = {}) => ({ id: 'docker', copyleft: 'none', partsReviewed: { 'docker.engine': '29.9.2' }, parts: [PART], ...over });

test('plan-sources: what the review found copyleft stays, also when the package calls itself permissive', () => {
  const own = planDocker([entry('tool', { class: 'copyleft' })], [row('tool', 'MIT', { version: '1-1' })]);
  assert.deepEqual(own.plan.apt.map((x) => x.spec), ['tool=1-1']);
  const vendor = planDocker([reviewedDocker({ component: undefined, versionKey: undefined })], [dockerRow()]);
  assert.equal(vendor.code, 1);
  assert.equal(vendor.stdout, '');
  assert.match(vendor.stderr, /docker-ce.*download\.docker\.com/);
  const listed = checkInventory([row('tool', 'MIT')], [entry('tool', { class: 'copyleft' })]);
  assert.doesNotMatch(listed.stderr, /stale/);
});

test('plan-sources: a vendor package is covered by the reviewed parts of its component, for the installed version only', () => {
  const ok = planDocker([reviewedDocker()], [dockerRow()], dockerComponent());
  assert.equal(ok.code, 0, ok.stderr);
  assert.deepEqual(ok.plan.apt, []);
  assert.deepEqual(ok.plan.files, [{ file: 'parts/github.com-example-mpl-v1.0.0.zip', url: PART.url, sha256: PART.sha256, parts: ['github.com/example/mpl v1.0.0 (MPL-2.0)'], components: ['docker'] }]);
  const without = planDocker([reviewedDocker()], [dockerRow()]);
  assert.equal(without.code, 1);
  assert.match(without.stderr, /docker-ce.*--components/);
  const newer = planDocker([reviewedDocker()], [dockerRow('5:29.9.3-1~ubuntu.24.04~noble')], dockerComponent());
  assert.equal(newer.code, 1);
  assert.match(newer.stderr, /docker-ce.*29\.9\.3.*29\.9\.2/);
  const empty = planDocker([reviewedDocker()], [dockerRow()], dockerComponent({ parts: [] }));
  assert.equal(empty.code, 1);
});

test('plan-sources: a part from Ubuntu joins the packages, and one archive serves several programs', () => {
  const glibc = { name: 'glibc', version: '2.39-0ubuntu8.9', licence: 'LGPL-2.1-or-later', in: ['docker-init'], apt: 'glibc=2.39-0ubuntu8.9' };
  const same = row('libc6', 'LGPL-2.1', { source: 'glibc', version: '2.39-0ubuntu8.9' });
  const component = dockerComponent({ parts: [PART, { ...PART, name: 'github.com/example/mpl/sub' }, glibc] });
  const both = planDocker([entry('glibc'), reviewedDocker()], [dockerRow(), same], component);
  assert.deepEqual(both.plan.apt.map((x) => x.spec), ['glibc=2.39-0ubuntu8.9']);
  assert.equal(both.plan.files.length, 1);
  assert.equal(both.plan.files[0].parts.length, 2);
  const other = planDocker([entry('glibc'), reviewedDocker()], [dockerRow(), row('libc6', 'LGPL-2.1', { source: 'glibc', version: '2.39-0ubuntu8.12' })], component);
  assert.deepEqual(other.plan.apt.map((x) => x.spec), ['glibc=2.39-0ubuntu8.12', 'glibc=2.39-0ubuntu8.9']);
});

test('plan-sources: a part from an older snapshot is asked for there, and only that part', () => {
  const old = { name: 'glibc', version: '2.39-0ubuntu8.9', licence: 'LGPL-2.1-or-later', in: ['docker-init'], apt: 'glibc=2.39-0ubuntu8.9', snapshot: '20261101T000000Z', sha256: 'c'.repeat(64) };
  const plan = (version, part = old) => planDocker([entry('glibc'), reviewedDocker()], [dockerRow(), row('libc6', 'LGPL-2.1', { source: 'glibc', version })], dockerComponent({ parts: [PART, part] }));
  const moved = plan('2.39-0ubuntu8.12');
  assert.equal(moved.code, 0, moved.stderr);
  assert.deepEqual(moved.plan.apt.map((x) => x.spec), ['glibc=2.39-0ubuntu8.12']);
  assert.deepEqual(moved.plan.older.map((x) => x.from), [`glibc=2.39-0ubuntu8.9 20261101T000000Z ${'c'.repeat(64)}`]);
  // The image has the same version: its own date has the source.
  const same = plan('2.39-0ubuntu8.9');
  assert.deepEqual([same.plan.apt.map((x) => x.spec), same.plan.older], [['glibc=2.39-0ubuntu8.9'], undefined]);
  for (const wrong of [{ sha256: undefined }, { sha256: 'abc' }, { snapshot: '2026-11-01' }, { snapshot: '20261101T000000Z/../x' }]) {
    const r = plan('2.39-0ubuntu8.12', { ...old, ...wrong });
    assert.notEqual(r.code, 0, JSON.stringify(wrong));
    assert.match(r.stderr, /glibc.*snapshot.*sha256/);
  }
});

test('repository: the packages of Docker in the thread image are marked as not from Ubuntu', () => {
  const { allowlist } = JSON.parse(readFileSync(join(here, 'images.json'), 'utf8')).images['wrapt-thread'];
  const docker = allowlist.filter((x) => /^(docker-|containerd)/.test(x.source));
  assert.deepEqual(docker.map((e) => e.source), ['containerd.io', 'docker-buildx-plugin', 'docker-ce', 'docker-ce-cli', 'docker-compose-plugin']);
  for (const e of docker) {
    assert.equal(e.vendor, 'download.docker.com', e.source);
    assert.equal(e.class, 'copyleft', e.source);
    assert.equal(e.component, 'docker', e.source);
    assert.doesNotMatch(e.note, /Ubuntu package/, e.source);
  }
});

// ---- dockerignore evaluation ---------------------------------------------------------------------

test('dockerignore: * then !path, directory prefixes, later patterns win', () => {
  const p = ['*', '!LICENSE', '!crates/', '!dev/licences/image-inventory.sh', '**/target/', '**/node_modules/'];
  assert.equal(isAllowedByDockerignore('LICENSE', p), true);
  assert.equal(isAllowedByDockerignore('NOTICE', p), false);
  assert.equal(isAllowedByDockerignore('crates/apps/server/THIRD_PARTY_NOTICES.md', p), true);
  assert.equal(isAllowedByDockerignore('crates/apps/server/target/x', p), false);
  assert.equal(isAllowedByDockerignore('dev/licences/image-inventory.sh', p), true);
  assert.equal(isAllowedByDockerignore('dev/licences/gate.mjs', p), false);
  assert.equal(isAllowedByDockerignore('anything', []), true);
});

// ---- check-config --------------------------------------------------------------------------------

const miniRepo = ({ ignore = '*\n!LICENSE\n', dockerfile = 'FROM scratch AS x\nCOPY LICENSE /usr/share/doc/wrapt/\n', guard = true, files = { LICENSE: 'l\n' } } = {}) => {
  const dir = tmp();
  for (const [p, t] of Object.entries(files)) write(join(dir, p), t);
  write(join(dir, 'images/x/Dockerfile'), dockerfile);
  write(join(dir, 'images/x/Dockerfile.dockerignore'), ignore);
  const cfg = writeConfig(dir, {
    img: image({ dockerfileGuard: guard, copiedInputs: [{ src: 'LICENSE', dest: '/usr/share/doc/wrapt/' }] }),
  });
  return { dir, cfg, run: (extra = []) => cli(['check-config', '--config', cfg, '--root', dir, '--release', fx('workflows', 'release-no-sources.yml'), ...extra]) };
};

test('check-config: a missing copied input fails and names it', () => {
  const r = miniRepo({ files: {} }).run();
  assert.equal(r.code, 1);
  assert.match(r.stderr, /LICENSE.*does not exist/);
});

test('check-config: COPY and dockerignore guards run only with dockerfileGuard', () => {
  // The mini repo's release check fails for unrelated reasons, so look at the message text only.
  const off = miniRepo({ dockerfile: 'FROM scratch AS x\n', guard: false }).run();
  assert.doesNotMatch(off.stderr, /not copied|excluded/);
  const on = miniRepo({ dockerfile: 'FROM scratch AS x\nCOPY NOTICE /y/\n' }).run();
  assert.match(on.stderr, /LICENSE.*not copied.*final stage/);
});

test('check-config: the COPY guard looks only at the final stage of the target', () => {
  const dockerfile = 'FROM scratch AS other\nCOPY LICENSE /a/\nFROM scratch AS x\nCOPY NOTICE /b/\nFROM scratch AS later\nCOPY LICENSE /c/\n';
  const r = miniRepo({ dockerfile }).run();
  assert.match(r.stderr, /LICENSE.*not copied/);
});

test('check-config: the COPY guard accepts multi-source and continued COPY lines', () => {
  const dockerfile = 'FROM scratch AS x\nCOPY NOTICE \\\n  LICENSE /usr/share/doc/wrapt/\n';
  const r = miniRepo({ dockerfile }).run();
  assert.doesNotMatch(r.stderr, /not copied/);
});

test('check-config: an input excluded by the dockerignore fails', () => {
  const r = miniRepo({ ignore: '*\n' }).run();
  assert.match(r.stderr, /LICENSE.*excluded by.*dockerignore/);
  assert.doesNotMatch(miniRepo({ ignore: '*\n!LICENSE\n' }).run().stderr, /excluded/);
});

const releaseCheck = (file) => {
  const cfg = join(here, 'images.json');
  return cli(['check-config', '--config', cfg, '--root', repoRoot, '--release', fx('workflows', file)]);
};

test('check-config: release.yml may push only public-candidate images', () => {
  // The first pushes harness and harness-web (public-candidate), the second also the image of a plugin.
  const ok = releaseCheck('release-no-sources.yml');
  assert.doesNotMatch(ok.stderr, /pushes/);
  const bad = releaseCheck('release-pushes-blocked.yml');
  assert.equal(bad.code, 1);
  assert.match(bad.stderr, /pushes.*images\/dbt\/Dockerfile.*image.*wrapt-dbt/);
});

test('check-config: a pushed image that images.json does not list fails', () => {
  const dir = tmp();
  const cfg = writeConfig(dir, {});
  const r = cli(['check-config', '--config', cfg, '--root', dir, '--release', fx('workflows', 'release-no-sources.yml')]);
  assert.equal(r.code, 1);
  assert.match(r.stderr, /pushes images\/harness\/Dockerfile target harness.*not listed/);
});

test('check-config: a workflow that pushes no package-based image may have no sources job', () => {
  const r = releaseCheck('release-no-package-image.yml');
  assert.equal(r.code, 0, r.stderr);
  assert.match(r.stdout, /sources job not required.*no package-based image/i);
});

test('check-config: a package-based public-candidate image pushed without a sources job fails', () => {
  const r = releaseCheck('release-no-sources.yml');
  assert.equal(r.code, 1);
  assert.match(r.stderr, /image harness is package-based and public-candidate.*no sources job/);
});

test('check-config: sources needs plan, images and publish; images-manifest needs sources', () => {
  const ok = releaseCheck('release-with-sources.yml');
  assert.doesNotMatch(ok.stderr, /needs/);
  assert.doesNotMatch(ok.stdout, /skipped/i);
  const missing = releaseCheck('release-sources-missing-needs.yml');
  assert.equal(missing.code, 1);
  assert.match(missing.stderr, /job sources: needs must include publish/);
  const skip = releaseCheck('release-manifest-skips-sources.yml');
  assert.equal(skip.code, 1);
  assert.match(skip.stderr, /job images-manifest: needs must include sources/);
});

const threadCheck = (file) => cli(['check-config', '--root', repoRoot, '--release', fx('workflows', 'release-with-sources.yml'), '--thread', fx('workflows', file)]);

test('check-config: the thread image is built, tested and scanned, then comes its source, and only the last job can publish', () => {
  const ok = threadCheck('thread-image.yml');
  assert.equal(ok.code, 0, ok.stderr);
  assert.match(ok.stdout, /thread-image\.yml: order of image, sources, publish checked/);
  for (const [file, says] of [
    ['thread-image-no-scan.yml', /thread-image\.yml: job image must use \.\/\.github\/actions\/thread-image-scan after the image is built/],
    ['thread-image-scan-first.yml', /thread-image\.yml: job image must use .*thread-image-scan after the image is built/],
    ['thread-image-no-tests.yml', /thread-image\.yml: job image must use images\/thread\/tests\/run\.sh after the image is built/],
    ['thread-image-sources-early.yml', /thread-image\.yml: job sources: needs must include image \(has: plan\)/],
    ['thread-image-publish-early.yml', /thread-image\.yml: job publish: needs must include sources \(has: plan, image\)/],
    ['thread-image-publish-always.yml', /thread-image\.yml: job publish must have the condition needs\.plan\.outputs\.publish == 'true'/],
    ['thread-image-push-by-digest.yml', /thread-image\.yml: "outputs: type=image,name=x,push-by-digest=true,push=true" is only allowed in the job publish/],
    ['thread-image-login-early.yml', /thread-image\.yml: "- run: echo x \| docker login .*" is only allowed in the job publish/],
    ['thread-image-write-early.yml', /thread-image\.yml: "packages: write" is only allowed in the job publish/],
    ['thread-image-write-everywhere.yml', /thread-image\.yml: "permissions: write-all" is only allowed in the job publish/],
    ['thread-image-source-pushed-early.yml', /thread-image\.yml: "- run: docker buildx build --tag x --push work" is only allowed in the job publish/],
  ]) {
    const r = threadCheck(file);
    assert.equal(r.code, 1, file);
    assert.match(r.stderr, says, file);
  }
});

test('repository: thread-image.yml publishes only by hand, on main, with the switch on, and only the plain base', () => {
  const text = readFileSync(join(repoRoot, '.github', 'workflows', 'thread-image.yml'), 'utf8');
  assert.match(text, /^on:\n {2}workflow_dispatch:\n\n/m);
  assert.match(text, /PUBLISH: \$\{\{ vars\.RELEASE_THREAD_IMAGE_ENABLED == 'true' && github\.ref == 'refs\/heads\/main' \}\}/);
  assert.doesNotMatch(text, /WRAPT_HARNESS_MANIFESTS/);
  assert.deepEqual(buildPushSteps(text).map((step) => step.push), [false], 'the build writes a file');
});

test('repository: images.json describes the five images and the repository is consistent', () => {
  const cfg = JSON.parse(readFileSync(join(here, 'images.json'), 'utf8'));
  assert.deepEqual(Object.keys(cfg.images).sort(), ['harness', 'harness-web', 'wrapt-dbt', 'wrapt-media', 'wrapt-thread']);
  assert.equal(cfg.images.harness.published, 'public-candidate');
  assert.equal(cfg.images['harness-web'].published, 'public-candidate');
  assert.equal(cfg.images['wrapt-thread'].published, 'public-candidate');
  assert.equal(cfg.images['wrapt-media'].published, 'none');
  assert.equal(cfg.images['wrapt-dbt'].published, 'blocked', 'a release of Wrapt has no image of a plugin');
  const r = cli(['check-config', '--root', repoRoot]);
  assert.equal(r.code, 0, r.stderr);
});

// ---- image-inventory.sh --------------------------------------------------------------------------

const inventory = (env = {}) =>
  spawnSync('sh', [join(here, 'image-inventory.sh')], {
    encoding: 'utf8',
    env: { PATH: process.env.PATH, INVENTORY_PACKAGES: fx('packages.txt'), INVENTORY_DOC_DIR: fx('docs'), ...env },
  });

test('image-inventory.sh: sorted TSV with DEP-5, free-text, missing, symlinked and renamed-source packages', () => {
  const r = inventory();
  assert.equal(r.status, 0, r.stderr);
  assert.equal(
    r.stdout,
    HEADER +
      [
        ['freetext', '2.0-1', 'amd64', 'freetext', '2.0-1', 'GPL (text);GPL-2'],
        ['libdep5', '1.0-1', 'amd64', 'dep5src', '1.0-2', 'Expat;GPL-2+'],
        ['linkeddoc', '4.0', 'arm64', 'linkeddoc', '4.0', 'Expat'],
        ['multilic', '5.0', 'amd64', 'multisrc', '5.0', 'GPL-2+;LGPL-2.1;MIT;MPL-2.0'],
        ['nocopyright', '3.0', 'amd64', 'nocopyright', '3.0', 'unknown'],
      ]
        .map((x) => x.join('\t'))
        .join('\n') +
      '\n',
  );
});

test('image-inventory.sh: default mode calls dpkg-query -W -f with the source fields', () => {
  const dir = tmp();
  const bin = join(dir, 'bin');
  const log = join(dir, 'args.log');
  write(join(bin, 'dpkg-query'), `#!/bin/sh\nprintf '%s\\n' "$*" > '${log}'\nprintf 'zeta\\t1\\tamd64\\t\\t\\nalpha\\t2\\tamd64\\talphasrc\\t2-1\\n'\n`);
  chmodSync(join(bin, 'dpkg-query'), 0o755);
  const r = spawnSync('sh', [join(here, 'image-inventory.sh')], {
    encoding: 'utf8',
    env: { PATH: `${bin}:${process.env.PATH}`, INVENTORY_DOC_DIR: fx('docs') },
  });
  assert.equal(r.status, 0, r.stderr);
  assert.match(readFileSync(log, 'utf8').trimEnd(), /^-W -f \$\{Package\}\\t\$\{Version\}\\t\$\{Architecture\}\\t\$\{source:Package\}\\t\$\{source:Version\}\\n$/);
  assert.equal(r.stdout, HEADER + 'alpha\t2\tamd64\talphasrc\t2-1\tunknown\nzeta\t1\tamd64\tzeta\t1\tunknown\n');
});

// ---- collect-sources.sh --------------------------------------------------------------------------

const collect = ({ failOn = '', planText } = {}) => {
  const dir = tmp();
  const bin = join(dir, 'bin');
  const log = join(dir, 'apt.log');
  write(
    join(bin, 'apt-get'),
    `#!/bin/sh
printf '%s\\n' "$*" >> '${log}'
[ "$1" = update ] && exit 0
for last in "$@"; do :; done
case "$last" in
  '${failOn}') [ -n '${failOn}' ] && { echo "E: Unable to find a source package for $last" >&2; exit 100; } ;;
esac
name=\${last%%=*}; ver=\${last#*=}
printf 'dsc %s\\n' "$last" > "\${name}_\${ver}.dsc"
printf 'orig %s\\n' "$last" > "\${name}_\${ver%%-*}.orig.tar.xz"
`,
  );
  chmodSync(join(bin, 'apt-get'), 0o755);
  const inv = write(join(dir, 'inv.tsv'), tsv([row('bash', 'GPL-3+')]));
  const plan = write(join(dir, 'plan.json'), planText ?? JSON.stringify({ image: 'img', apt: [{ source: 'bash', version: '5.2-1', spec: 'bash=5.2-1' }, { source: 'glibc', version: '1:2.40-2', spec: 'glibc=1:2.40-2' }], other: [] }, null, 2));
  const out = join(dir, 'out');
  const r = spawnSync('sh', [join(here, 'collect-sources.sh'), '--inventory', inv, '--plan', plan, '--out', out], {
    encoding: 'utf8',
    env: { PATH: `${bin}:${process.env.PATH}`, COLLECT_SKIP_APT_CONFIG: '1' },
  });
  return { r, out, log: existsSync(log) ? readFileSync(log, 'utf8') : '', dir };
};

test('collect-sources.sh: asks apt-get source for the exact pkg=version and writes SOURCES.tsv', () => {
  const { r, out, log } = collect();
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(log.trim().split('\n'), ['update', 'source --download-only bash=5.2-1', 'source --download-only glibc=1:2.40-2']);
  const lines = readFileSync(join(out, 'SOURCES.tsv'), 'utf8').trim().split('\n');
  assert.equal(lines[0], 'file\tsha256\tsize');
  const files = lines.slice(1).map((l) => l.split('\t'));
  const names = files.map((f) => f[0]);
  assert.deepEqual(names, [...names].sort());
  assert.ok(names.includes('bash_5.2-1.dsc') && names.includes('glibc_1:2.40-2.dsc'));
  for (const [file, sha, size] of files) {
    const bytes = readFileSync(join(out, file));
    assert.equal(sha, createHash('sha256').update(bytes).digest('hex'), file);
    assert.equal(size, String(bytes.length), file);
  }
});

test('collect-sources.sh: finds every source of a plan that is written on one line', () => {
  const { r, log } = collect({ planText: JSON.stringify({ apt: [{ spec: 'bash=5.2-1' }, { spec: 'glibc=1:2.40-2' }] }) });
  assert.equal(r.status, 0, r.stderr);
  assert.match(log, /bash=5\.2-1\n.*glibc=1:2\.40-2\n/);
});

test('collect-sources.sh: accepts a plain list of source=version lines', () => {
  const { r, log } = collect({ planText: '# plan\nbash=5.2-1\n\n' });
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(log.trim().split('\n'), ['update', 'source --download-only bash=5.2-1']);
});

test('collect-sources.sh: a package that cannot be fetched fails hard and is named', () => {
  const { r, out } = collect({ failOn: 'glibc=1:2.40-2' });
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /glibc=1:2\.40-2/);
  assert.equal(existsSync(join(out, 'SOURCES.tsv')), false);
});

test('collect-sources.sh: a source from an older snapshot is asked for there, with its checksum', () => {
  const dir = tmp();
  const log = join(dir, 'apt.log');
  // apt-get that knows one package, and only with the settings of the older date.
  const fake = write(join(dir, 'bin', 'apt-get'), `#!/bin/sh
parts=/etc/none
for a in "$@"; do case $a in Dir::Etc::sourceparts=*) parts=\${a#*=} ;; esac; done
printf '%s %s\\n' "$(sed -n 's/^URIs: //p' "$parts"/*.sources 2>/dev/null)" "$(echo "$*" | sed 's/-o [^ ]* //g')" >> '${log}'
case "$*" in *update) exit 0 ;; esac
for last in "$@"; do :; done
case "$last $parts" in 'glibc=1:2.39-1 /etc/none') echo "E: Unable to find a source package for $last" >&2; exit 100 ;; esac
printf 'dsc %s\\n' "$last" > "$(echo "$last" | sed 's/=\\([0-9]*:\\)*/_/').dsc"
`);
  chmodSync(fake, 0o755);
  const settings = join(dir, 'sources.list.d');
  write(join(settings, 'ubuntu.sources'), 'Types: deb deb-src\nURIs: https://snapshot.ubuntu.example/ubuntu/20261224T000000Z\nSuites: noble\n');
  const run = (sha256, uris, relative) => {
    if (uris) write(join(settings, 'ubuntu.sources'), uris);
    rmSync(log, { force: true });
    const plan = write(join(dir, 'plan.json'), JSON.stringify({ apt: [{ spec: 'bash=5.2-1' }], older: [{ source: 'glibc', from: `glibc=1:2.39-1 20261101T000000Z ${sha256}` }] }, null, 2));
    const inventory = write(join(dir, 'inventory.tsv'), 'the inventory\n');
    const name = `out-${sha256.slice(0, 4)}-${uris ? 'other' : 'own'}-${relative ? 'relative' : 'absolute'}`;
    const out = join(dir, name);
    const paths = relative ? ['--plan', 'plan.json', '--out', name, ...relative] : ['--plan', plan, '--out', out, '--inventory', inventory];
    const r = spawnSync('sh', [join(here, 'collect-sources.sh'), ...paths], {
      encoding: 'utf8',
      cwd: dir,
      env: { PATH: `${join(dir, 'bin')}:${process.env.PATH}`, COLLECT_SKIP_APT_CONFIG: '1', COLLECT_APT_SOURCES: settings },
    });
    return { r, out, calls: existsSync(log) ? readFileSync(log, 'utf8').trim().split('\n') : [] };
  };
  const right = createHash('sha256').update('dsc glibc=1:2.39-1\n').digest('hex');
  const ok = run(right);
  assert.equal(ok.r.status, 0, ok.r.stderr);
  const old = 'https://snapshot.ubuntu.example/ubuntu/20261101T000000Z';
  assert.deepEqual(ok.calls.map((l) => l.trim()), ['update', 'source --download-only bash=5.2-1', `${old} update`, `${old} source --download-only glibc=1:2.39-1`]);
  assert.match(readFileSync(join(ok.out, 'SOURCES.tsv'), 'utf8'), /^glibc_2\.39-1\.dsc\t/m);
  // Paths may be relative: the script works in the output folder, and the older source must not get lost there.
  for (const more of [[], ['--inventory', 'inventory.tsv']]) {
    const relative = run(right, undefined, more);
    assert.equal(relative.r.status, 0, relative.r.stderr);
    assert.deepEqual(relative.calls, ok.calls);
    assert.match(readFileSync(join(relative.out, 'SOURCES.tsv'), 'utf8'), /^glibc_2\.39-1\.dsc\t/m);
    assert.equal(existsSync(join(relative.out, 'image-inventory.tsv')), more.length > 0);
    rmSync(relative.out, { recursive: true });
  }
  const other = run('d'.repeat(64));
  assert.notEqual(other.r.status, 0);
  assert.match(other.r.stderr, /glibc=1:2\.39-1.*checksum/);
  assert.equal(existsSync(join(other.out, 'SOURCES.tsv')), false);
  // Settings without a date cannot be moved to another one.
  const undated = run(right, 'Types: deb deb-src\nURIs: http://archive.ubuntu.example/ubuntu\n');
  assert.notEqual(undated.r.status, 0);
  assert.match(undated.r.stderr, /no snapshot/);
});

test('collect-sources.sh: a plan that cannot be read stops before anything is downloaded', () => {
  const dir = tmp();
  const log = join(dir, 'apt.log');
  chmodSync(write(join(dir, 'bin', 'apt-get'), `#!/bin/sh\necho "$*" >> '${log}'\n`), 0o755);
  mkdirSync(join(dir, 'folder'));
  for (const plan of ['missing.json', 'folder']) {
    const r = spawnSync('sh', [join(here, 'collect-sources.sh'), '--plan', plan, '--out', 'out'], {
      encoding: 'utf8',
      cwd: dir,
      env: { PATH: `${join(dir, 'bin')}:${process.env.PATH}`, COLLECT_SKIP_APT_CONFIG: '1' },
    });
    assert.notEqual(r.status, 0, plan);
    assert.match(r.stderr, new RegExp(`cannot read plan ${plan}`));
    assert.equal(existsSync(log), false, plan);
  }
});

test('collect-sources.sh: bad usage exits non-zero', () => {
  const r = spawnSync('sh', [join(here, 'collect-sources.sh'), '--out'], { encoding: 'utf8' });
  assert.notEqual(r.status, 0);
});

// ---- release.yml sources job invocations ---------------------------------------------------------

test('release.yml: every /tools/<script>.sh the sources job runs is run with sh or is executable', () => {
  const lines = readFileSync(join(repoRoot, '.github', 'workflows', 'release.yml'), 'utf8').split('\n');
  const start = lines.findIndex((l) => /^ {2}sources:\s*$/.test(l));
  assert.notEqual(start, -1, 'sources job not found');
  let end = lines.findIndex((l, i) => i > start && /^ {2}[A-Za-z0-9_-]+:\s*$/.test(l));
  if (end === -1) end = lines.length;
  const job = lines.slice(start, end).join('\n');
  const calls = [...job.matchAll(/(\bsh\s+)?(\/tools\/([A-Za-z0-9._-]+\.sh))/g)];
  assert.ok(calls.length > 0, 'no /tools/*.sh invocation found');
  for (const [, viaSh, , script] of calls) {
    const mode = statSync(join(here, script)).mode;
    assert.ok(viaSh || mode & 0o111, `/tools/${script} is run directly but dev/licences/${script} is not executable`);
  }
});

// ---- empty inventories ---------------------------------------------------------------------------

const pkgTool = (name, body) => {
  const dir = tmp();
  write(join(dir, 'bin', name), `#!/bin/sh\n${body}\n`);
  chmodSync(join(dir, 'bin', name), 0o755);
  return join(dir, 'bin');
};

test('image-inventory.sh: a failing dpkg-query fails the script', () => {
  const bin = pkgTool('dpkg-query', 'echo boom >&2\nexit 1');
  const r = spawnSync('sh', [join(here, 'image-inventory.sh')], { encoding: 'utf8', env: { PATH: `${bin}:${process.env.PATH}`, INVENTORY_DOC_DIR: fx('docs') } });
  assert.notEqual(r.status, 0);
});

test('image-inventory.sh: an unreadable INVENTORY_PACKAGES file fails the script', () => {
  const r = inventory({ INVENTORY_PACKAGES: join(tmp(), 'missing.txt') });
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /package/i);
});

test('image-inventory.sh: zero packages fails the script', () => {
  const r = inventory({ INVENTORY_PACKAGES: write(join(tmp(), 'empty.txt'), '') });
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /no packages/i);
});

test('check-inventory and plan-sources reject a header-only inventory of a package-based image', () => {
  const dir = tmp();
  const cfg = writeConfig(dir, { pkg: image({ packageBased: true }), plain: image() });
  const inv = write(join(dir, 'inv.tsv'), HEADER);
  const c = cli(['check-inventory', '--config', cfg, '--image', 'pkg', '--inventory', inv]);
  assert.notEqual(c.code, 0);
  assert.match(c.stderr, /no package rows/i);
  const p = cli(['plan-sources', '--config', cfg, '--image', 'pkg', '--inventory', `amd64=${inv}`]);
  assert.notEqual(p.code, 0);
  assert.match(p.stderr, /no package rows/i);
  assert.equal(cli(['check-inventory', '--config', cfg, '--image', 'plain', '--inventory', inv]).code, 0);
});

test('repository: images.json marks the Debian and Ubuntu images package-based', () => {
  const cfg = JSON.parse(readFileSync(join(here, 'images.json'), 'utf8'));
  for (const [id, img] of Object.entries(cfg.images)) assert.equal(img.packageBased === true, ['harness', 'wrapt-dbt', 'wrapt-thread'].includes(id), id);
});
