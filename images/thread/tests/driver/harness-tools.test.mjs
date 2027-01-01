// Host tests for the harness-tools builder (provision.d/50-harness-tools.sh, lib/harness-tools.sh) and
// the static rules of the anthropic fragment. Needs bash, jq, tar, curl and
// sha256sum only. Run: node --test images/thread/tests/driver/harness-tools.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, relative } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const thread = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const builder = join(thread, 'provision.d', '50-harness-tools.sh');
const sha = (buf) => createHash('sha256').update(buf).digest('hex');

// A sandbox with a lib dir (layers/ inside), a bin dir and an image.d dir, plus fixture archives.
function sandbox(t) {
  const root = mkdtempSync(join(tmpdir(), 'harness-tools-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const dirs = { root, lib: join(root, 'lib'), bin: join(root, 'bin'), imaged: join(root, 'image.d'), src: join(root, 'src') };
  for (const d of [join(dirs.lib, 'layers'), dirs.bin, dirs.imaged, dirs.src]) mkdirSync(d, { recursive: true });

  // tarball(name, members{path: content}) -> {url, sha256}
  const tarball = (name, members) => {
    const stage = join(dirs.src, `${name}.stage`);
    mkdirSync(stage, { recursive: true });
    for (const [p, c] of Object.entries(members)) {
      mkdirSync(dirname(join(stage, p)), { recursive: true });
      writeFileSync(join(stage, p), c, { mode: 0o755 });
    }
    const file = join(dirs.src, `${name}.tar.gz`);
    const r = spawnSync('tar', ['-czf', file, '-C', stage, ...Object.keys(members)]);
    assert.equal(r.status, 0, String(r.stderr));
    return { url: `file://${file}`, sha256: sha(readFileSync(file)) };
  };
  const plain = (name, content) => {
    const file = join(dirs.src, name);
    writeFileSync(file, content, { mode: 0o644 });
    return { url: `file://${file}`, sha256: sha(Buffer.from(content)) };
  };
  // manifest(layer, tools, hook?) writes layers/<layer>/harness.json and returns its relative path.
  const manifest = (layer, tools, hook) => {
    const d = join(dirs.lib, 'layers', layer);
    mkdirSync(d, { recursive: true });
    writeFileSync(join(d, 'harness.json'), JSON.stringify({ harness: { tools } }));
    if (hook) writeFileSync(join(d, 'post-install.sh'), hook, { mode: 0o755 });
    return `${layer}/harness.json`;
  };
  const run = (manifests, extra = {}) =>
    spawnSync('bash', [builder], {
      encoding: 'utf8', timeout: 30000,
      env: {
        PATH: process.env.PATH, HOME: root, WRAPT_LIB_DIR: dirs.lib, WRAPT_BIN_DIR: dirs.bin,
        WRAPT_IMAGE_D: dirs.imaged, WRAPT_HARNESS_ALLOW_FILE: '1',
        WRAPT_HARNESS_MANIFESTS: manifests, ...extra,
      },
    });
  const fragment = () => JSON.parse(readFileSync(join(dirs.imaged, '50-harness-tools.json'), 'utf8'));
  return { dirs, tarball, plain, manifest, run, fragment };
}

test('no manifest: an empty fragment and nothing installed', (t) => {
  const s = sandbox(t);
  const r = s.run('');
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(s.fragment(), { harness_tools: [] });
  assert.deepEqual(readdirSync(s.dirs.bin), []);
});

test('installs the archive member and a plain file, with the fragment', (t) => {
  const s = sandbox(t);
  const a = s.tarball('alpha', { 'alpha-bin': '#!/bin/sh\necho alpha 1.2.3\n', 'README': 'x' });
  const b = s.plain('bravo-raw', '#!/bin/sh\necho bravo\n');
  const m = s.manifest('one', [
    { id: 'alpha', url: a.url, sha256: a.sha256, version: '1.2.3', command: 'alpha', member: 'alpha-bin' },
    { id: 'bravo', url: b.url, sha256: b.sha256, version: '0.4.0', command: 'bravo' },
  ]);
  const r = s.run(m);
  assert.equal(r.status, 0, r.stderr);
  assert.match(readFileSync(join(s.dirs.bin, 'alpha'), 'utf8'), /alpha 1.2.3/);
  assert.match(readFileSync(join(s.dirs.bin, 'bravo'), 'utf8'), /bravo/);
  assert.equal(statSync(join(s.dirs.bin, 'alpha')).mode & 0o777, 0o755);
  assert.equal(statSync(join(s.dirs.bin, 'bravo')).mode & 0o777, 0o755);
  assert.ok(!existsSync(join(s.dirs.bin, 'README')));
  assert.deepEqual(s.fragment(), { harness_tools: [
    { id: 'alpha', version: '1.2.3', command: 'alpha' },
    { id: 'bravo', version: '0.4.0', command: 'bravo' },
  ] });
});

test('a second run in a finished image keeps the tools that are there, and replaces one it installs again', (t) => {
  const s = sandbox(t);
  const tool = (id, version) => {
    const f = s.plain(`${id}-${version}`, `${id} ${version}\n`);
    return { id, url: f.url, sha256: f.sha256, version, command: id };
  };
  assert.equal(s.run(s.manifest('one', [tool('alpha', '1.0.0'), tool('bravo', '1.0.0')])).status, 0);
  const r = s.run(s.manifest('two', [tool('bravo', '2.0.0'), tool('charlie', '1.0.0')]));
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(s.fragment().harness_tools.map((x) => `${x.id} ${x.version}`), ['alpha 1.0.0', 'bravo 2.0.0', 'charlie 1.0.0']);
});

test('the member defaults to the command', (t) => {
  const s = sandbox(t);
  const a = s.tarball('gamma', { gamma: 'echo gamma\n' });
  const r = s.run(s.manifest('one', [{ id: 'gamma', url: a.url, sha256: a.sha256, version: '2.0.0', command: 'gamma' }]));
  assert.equal(r.status, 0, r.stderr);
  assert.equal(readFileSync(join(s.dirs.bin, 'gamma'), 'utf8'), 'echo gamma\n');
});

for (const [host, other] of [['arm64', 'amd64'], ['amd64', 'arm64']]) {
  test(`arch selection: an ${host} image takes the ${host} entry and ignores ${other}`, (t) => {
    const s = sandbox(t);
    const mine = s.plain('delta-mine', `mine ${host}\n`);
    const theirs = s.plain('delta-theirs', `theirs ${other}\n`);
    const any = s.plain('echo-any', 'any arch\n');
    const m = s.manifest('one', [
      { id: 'delta', arch: host, url: mine.url, sha256: mine.sha256, version: '3.0.0', command: 'delta' },
      { id: 'delta', arch: other, url: theirs.url, sha256: theirs.sha256, version: '3.0.0', command: 'delta' },
      { id: 'echo', url: any.url, sha256: any.sha256, version: '1.0.0', command: 'echo-any' },
    ]);
    const r = s.run(m, { WRAPT_ARCH: host });
    assert.equal(r.status, 0, r.stderr);
    assert.equal(readFileSync(join(s.dirs.bin, 'delta'), 'utf8'), `mine ${host}\n`);
    assert.equal(readFileSync(join(s.dirs.bin, 'echo-any'), 'utf8'), 'any arch\n');
    assert.deepEqual(s.fragment().harness_tools.map((x) => x.id), ['delta', 'echo']);
  });
}

test('a checksum mismatch is refused and nothing is installed', (t) => {
  const s = sandbox(t);
  const a = s.plain('epsilon', 'real content\n');
  const r = s.run(s.manifest('one', [{ id: 'epsilon', url: a.url, sha256: 'a'.repeat(64), version: '1.0.0', command: 'epsilon' }]));
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /sha256 mismatch/);
  assert.ok(!existsSync(join(s.dirs.bin, 'epsilon')));
  assert.ok(!existsSync(join(s.dirs.imaged, '50-harness-tools.json')));
});

test('an entry without a command installs under its id', (t) => {
  const s = sandbox(t);
  const a = s.plain('zeta', 'z\n');
  const r = s.run(s.manifest('one', [{ id: 'zeta', url: a.url, sha256: a.sha256, version: '1.0.0' }]));
  assert.equal(r.status, 0, r.stderr);
  assert.equal(readFileSync(join(s.dirs.bin, 'zeta'), 'utf8'), 'z\n');
  const f = JSON.parse(readFileSync(join(s.dirs.imaged, '50-harness-tools.json'), 'utf8'));
  assert.deepEqual(f.harness_tools, [{ id: 'zeta', version: '1.0.0', command: 'zeta' }]);
});

test('the base provisioning creates the managed skill roots before copying skills', () => {
  const src = readFileSync(join(thread, 'provision.d', '60-wrapt.sh'), 'utf8');
  const mk = src.indexOf('install -d -m 0755 -o root -g root /etc/codex/skills /etc/claude-code/.claude/skills');
  assert.ok(mk > 0, 'the roots are created');
  const first = src.indexOf('add_skills "$market/wrapt/skills"');
  assert.ok(mk < first, 'before the first add_skills');
  // Codex gets the skills of the marketplace's copy, which has lost the texts of plugins by then.
  const drop = src.indexOf('find "$market/wrapt" -mindepth 1 -type d -name plugins -prune -exec rm -rf {} +');
  assert.ok(src.indexOf('cp -R "$plugin_src/." "$market/wrapt/"') < drop && drop < first, 'the folders `plugins` are removed');
});

test('a duplicate command is refused, also across manifests', (t) => {
  const s = sandbox(t);
  const a = s.plain('eta', 'e\n');
  const tool = (id) => ({ id, url: a.url, sha256: a.sha256, version: '1.0.0', command: 'eta' });
  const r = s.run(`${s.manifest('one', [tool('eta')])} ${s.manifest('two', [tool('eta-again')])}`);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /duplicate command/);
});

test('an unsafe member path is refused', (t) => {
  const s = sandbox(t);
  const a = s.tarball('theta', { theta: 't\n' });
  for (const member of ['../theta', '/etc/passwd', 'a/../../theta']) {
    const r = s.run(s.manifest('one', [{ id: 'theta', url: a.url, sha256: a.sha256, version: '1.0.0', command: 'theta', member }]));
    assert.notEqual(r.status, 0, member);
    assert.match(r.stderr, /unsafe member/, member);
  }
  assert.deepEqual(readdirSync(s.dirs.bin), []);
});

test('an unsafe command name is refused', (t) => {
  const s = sandbox(t);
  const a = s.plain('iota', 'i\n');
  for (const command of ['../iota', 'a/b', '-x', '']) {
    const r = s.run(s.manifest('one', [{ id: 'iota', url: a.url, sha256: a.sha256, version: '1.0.0', command }]));
    assert.notEqual(r.status, 0, command);
  }
});

test('http and file URLs are refused unless file URLs are allowed for tests', (t) => {
  const s = sandbox(t);
  const m = s.manifest('one', [{ id: 'kappa', url: 'http://example.test/kappa', sha256: 'b'.repeat(64), version: '1.0.0', command: 'kappa' }]);
  let r = s.run(m);
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /https/);
  const a = s.plain('kappa-file', 'k\n');
  const f = s.manifest('two', [{ id: 'kappa', url: a.url, sha256: a.sha256, version: '1.0.0', command: 'kappa' }]);
  r = s.run(f, { WRAPT_HARNESS_ALLOW_FILE: '0' });
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /https/);
});

test('a manifest outside layers/ or missing is refused', (t) => {
  const s = sandbox(t);
  assert.notEqual(s.run('../outside.json').status, 0);
  assert.notEqual(s.run('missing/harness.json').status, 0);
});

test('the layer hook of each manifest directory runs after the install, with the tools in place', (t) => {
  const s = sandbox(t);
  const a = s.plain('lambda', '#!/bin/sh\n');
  const marker = join(s.dirs.root, 'hook.out');
  const hook = `#!/usr/bin/env bash\nset -e\ntest -f "${s.dirs.bin}/lambda" && echo ran >"${marker}"\n`;
  const m = s.manifest('one', [{ id: 'lambda', url: a.url, sha256: a.sha256, version: '1.0.0', command: 'lambda' }], hook);
  s.manifest('two', [], undefined); // no hook: skipped
  const r = s.run(`${m} two/harness.json`);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(readFileSync(marker, 'utf8'), 'ran\n');
  // A failing hook fails the build.
  const bad = s.manifest('three', [], '#!/usr/bin/env bash\nexit 7\n');
  assert.notEqual(s.run(bad).status, 0);
});

function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}

// --- OS7d-3b: the Anthropic fragment (layers/anthropic) and the base image without Claude ---------------

const anth = join(thread, 'layers', 'anthropic');
const repo = join(thread, '..', '..');
const CLAUDE_PIN = '2.1.304';
const SDK_PIN = '0.3.304';

test('base files mention no Claude SDK, claude download or pin', () => {
  const files = [];
  for (const d of ['provision.d', 'lib']) walk(join(thread, d), files);
  for (const f of ['versions.toml', 'Dockerfile', 'components.json', join('agent-driver', 'package.json'), join('agent-driver', 'package-lock.json')]) files.push(join(thread, f));
  const bad = /claude-agent-sdk|claude_agent_sdk|downloads\.claude\.ai|claude-code-releases|tools\.claude-code|"id": "claude-code"|tools: \{claude_code|tool_sha256 claude|claude --version/;
  const hits = [];
  for (const f of files) if (bad.test(readFileSync(f, 'utf8'))) hits.push(relative(thread, f));
  assert.deepEqual(hits, []);
});

test('the Anthropic fragment manifest carries claude for both architectures, equal to the post-install checks', () => {
  const m = JSON.parse(readFileSync(join(anth, 'harness.json'), 'utf8'));
  const tools = m.harness.tools;
  assert.equal(tools.length, 2);
  const shas = new Set();
  for (const arch of ['arm64', 'amd64']) {
    const e = tools.find((x) => x.id === 'claude' && x.arch === arch);
    assert.ok(e, arch);
    assert.equal(e.version, CLAUDE_PIN);
    assert.equal(e.command, 'claude');
    assert.match(e.sha256, /^[0-9a-f]{64}$/);
    assert.match(e.url, /^https:\/\/downloads\.claude\.ai\/claude-code-releases\//);
    assert.ok(e.url.includes(`/${CLAUDE_PIN}/`));
    assert.ok(!/\.(tar\.gz|tgz)$/.test(e.url), 'a single native binary, no archive');
    shas.add(e.sha256);
  }
  assert.equal(shas.size, 2);
  const hook = readFileSync(join(anth, 'post-install.sh'), 'utf8');
  // The hook reads both pins from the manifest and versions.toml, never a literal of its own.
  assert.match(hook, /harness\.json/);
  assert.match(hook, /agents\.claude_agent_sdk/);
  assert.match(readFileSync(join(anth, 'versions.toml'), 'utf8'), new RegExp(`claude_agent_sdk = "${SDK_PIN}"`));
  assert.ok(statSync(join(anth, 'post-install.sh')).mode & 0o111, 'post-install.sh is executable');
  assert.match(hook, /--omit=optional/);
  assert.match(hook, /\/opt\/wrapt\/agent-sdk/);
  const comps = JSON.parse(readFileSync(join(anth, 'components.json'), 'utf8')).components.map((c) => c.id).sort();
  assert.deepEqual(comps, ['claude-agent-sdk', 'claude-code']);
});

test('the fragment SDK package and lock pin the SDK; platform packages are in the lock only', () => {
  const pkg = JSON.parse(readFileSync(join(anth, 'sdk', 'package.json'), 'utf8'));
  assert.deepEqual(pkg.dependencies, { '@anthropic-ai/claude-agent-sdk': SDK_PIN });
  assert.equal(pkg.private, true);
  assert.equal(pkg.license, 'Apache-2.0');
  assert.equal(pkg.devDependencies, undefined);
  const lock = JSON.parse(readFileSync(join(anth, 'sdk', 'package-lock.json'), 'utf8'));
  assert.equal(lock.lockfileVersion, 3);
  assert.deepEqual(lock.packages[''].dependencies, pkg.dependencies);
  assert.equal(lock.packages['node_modules/@anthropic-ai/claude-agent-sdk'].version, SDK_PIN);
  const platform = Object.keys(lock.packages).filter((k) => /claude-agent-sdk-(linux|darwin|win32)/.test(k));
  assert.equal(platform.length, 8);
  for (const k of platform) assert.equal(lock.packages[k].optional, true, k);
  for (const [k, v] of Object.entries(lock.packages)) {
    if (k === '') continue;
    assert.ok(!v.dev, `${k} is a dev package`);
    assert.match(v.integrity, /^sha512-/, k);
  }
  // The Codex SDK and the driver's dev tools are not here (they stay in agent-driver).
  assert.ok(!Object.keys(lock.packages).some((k) => /openai|typescript|@types\/node/.test(k)));
  // The driver lock no longer holds the Claude SDK.
  const driverLock = readFileSync(join(thread, 'agent-driver', 'package-lock.json'), 'utf8');
  assert.ok(!/claude-agent-sdk/.test(driverLock));
});

test('versions.toml of the fragment and the CI workflow agree with the manifest', () => {
  const wf = readFileSync(join(repo, '.github', 'workflows', 'images-thread.yml'), 'utf8');
  // The base build passes the empty list; the default build uses the fragment (build.sh default).
  assert.match(wf, /WRAPT_THREAD_HARNESS_MANIFESTS=""/);
  assert.match(wf, /u-47-agent-fragment/);
  assert.match(wf, /layers\/anthropic\/sdk/);
  const build = readFileSync(join(thread, 'build.sh'), 'utf8');
  assert.match(build, /WRAPT_THREAD_HARNESS_MANIFESTS-anthropic\/harness\.json browsers\/harness\.json upstream\/harness\.json/);
  assert.match(build, /--build-arg "WRAPT_HARNESS_MANIFESTS=/);
  const lic = readFileSync(join(repo, '.github', 'workflows', 'licences.yml'), 'utf8');
  assert.match(lic, /npm-lock images\/thread\/layers\/anthropic\/sdk\/package-lock\.json/);
});

test('the base image holds no browser; the browsers layer installs them (OS1c-4)', () => {
  const base = readFileSync(join(thread, 'provision.d', '35-playwright.sh'), 'utf8');
  const code = base.split('\n').filter((l) => !/^\s*#/.test(l)).join('\n');
  assert.ok(!/playwright"?\s+install|--with-deps|apt-get|apt_retry/.test(code), 'the base step installs no browser and no browser library');
  assert.ok(!/chromium/i.test(code), 'the base step records no Chromium');
  assert.match(code, /npm install --prefix "\$prefix" --save-exact "playwright@/);
  const hook = readFileSync(join(thread, 'layers', 'browsers', 'post-install.sh'), 'utf8');
  assert.match(hook, /playwright" install --with-deps chromium/);
  assert.match(hook, /image_fragment 50-browsers/);
  assert.ok(statSync(join(thread, 'layers', 'browsers', 'post-install.sh')).mode & 0o111, 'the layer hook is executable');
  const manifest = JSON.parse(readFileSync(join(thread, 'layers', 'browsers', 'harness.json'), 'utf8'));
  assert.deepEqual(manifest.harness.tools, []);
  const ids = (f) => JSON.parse(readFileSync(join(thread, f), 'utf8')).components.map((c) => c.id);
  assert.ok(!ids('components.json').some((i) => /chromium|ffmpeg/.test(i)), 'the base list has no browser');
  assert.deepEqual(ids('layers/browsers/components.json').sort(), ['playwright-chromium', 'playwright-ffmpeg']);
  // The Dockerfile default stays the plain base; no build argument or step installs a browser there.
  const df = readFileSync(join(thread, 'Dockerfile'), 'utf8');
  assert.match(df, /ARG WRAPT_HARNESS_MANIFESTS=""/);
  assert.ok(!/playwright install|--with-deps/.test(df));
  // CI: the plain base is built with no manifest and is checked for browser absence by u-48.
  const wf = readFileSync(join(repo, '.github', 'workflows', 'images-thread.yml'), 'utf8');
  assert.match(wf, /WRAPT_EXPECT_BROWSERS=absent images\/thread\/tests\/run\.sh --image wrapt-thread:canary-base --only [^\n]*u-48-browsers/);
  assert.ok(existsSync(join(thread, 'tests', 'cases', 'u-48-browsers.sh')));
  // u_start runs `sleep`: /data/workspace exists only after u_prepare, which dev_exec needs.
  const u48 = readFileSync(join(thread, 'tests', 'cases', 'u-48-browsers.sh'), 'utf8');
  assert.ok(u48.indexOf('u_prepare "$c"') > 0 && u48.indexOf('u_prepare "$c"') < u48.indexOf('dev_exec'), 'u-48 prepares the container before dev_exec');
});

// --- the upstream layer (layers/upstream): what we do not pass on, fetched from its makers ---------------------

const upstream = join(thread, 'layers', 'upstream');

test('the base installs no Bun, OpenCode or cargo-binstall, and pins none', () => {
  const files = [join(thread, 'versions.toml'), join(thread, 'components.json')];
  for (const d of ['provision.d', 'lib']) walk(join(thread, d), files);
  const bad = /tools\.(opencode|cargo-binstall)|mise\.bun|"id": "(opencode|bun|cargo-binstall)"|^bun = |cargo-binstall-|opencode-linux|\bbun --version|cargo binstall|opencode --version/m;
  assert.deepEqual(files.filter((f) => bad.test(readFileSync(f, 'utf8'))).map((f) => relative(thread, f)), []);
});

test('the upstream layer has OpenCode and cargo-binstall for both architectures, and Bun through mise', () => {
  const { tools } = JSON.parse(readFileSync(join(upstream, 'harness.json'), 'utf8')).harness;
  const makers = { opencode: 'https://github.com/anomalyco/opencode/', 'cargo-binstall': 'https://github.com/cargo-bins/cargo-binstall/' };
  assert.deepEqual([...new Set(tools.map((x) => x.id))].sort(), Object.keys(makers).sort());
  for (const [id, maker] of Object.entries(makers)) {
    const both = ['arm64', 'amd64'].map((arch) => tools.find((x) => x.id === id && x.arch === arch));
    assert.equal(both[0].version, both[1].version, id);
    assert.notEqual(both[0].sha256, both[1].sha256, id);
    for (const e of both) {
      assert.equal(e.command, id);
      assert.ok(e.url.startsWith(maker) && e.url.includes(`/v${e.version}/`), e.url);
    }
  }
  const hook = readFileSync(join(upstream, 'post-install.sh'), 'utf8');
  assert.ok(statSync(join(upstream, 'post-install.sh')).mode & 0o111, 'the layer hook is executable');
  assert.match(hook, /version mise\.bun/);
  assert.match(hook, /image_fragment 50-upstream/);
  // The licences and versions of the three are known, so the notices name them where the layer is installed.
  const comps = JSON.parse(readFileSync(join(upstream, 'components.json'), 'utf8')).components;
  assert.deepEqual(comps.map((c) => c.id).sort(), ['bun', 'cargo-binstall', 'opencode']);
});

// --- add-layers.sh: the layers on top of a downloaded image (tests/cases/u-57-add-layers.sh runs it) ------------

test('add-layers.sh refuses wrong arguments with exit 2 and calls no docker', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'add-layers-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, 'docker'), '#!/bin/sh\necho called >> "$0.calls"\nexit 1\n', { mode: 0o755 });
  const run = (...args) => spawnSync('bash', [join(thread, 'add-layers.sh'), ...args], { encoding: 'utf8', env: { ...process.env, PATH: `${dir}:${process.env.PATH}` } });
  const from = ['--from', 'example.test/image:1'];
  for (const args of [[], from, ['--tag', 'x:y'], [...from, '--tag'], [...from, '--tag', ''], [...from, '--tag', 'x:y', '--other'], [...from, '--tag', 'x:y', 'more']]) {
    const r = run(...args);
    assert.equal(r.status, 2, `${args.join(' ')}: ${r.stderr}`);
    assert.match(r.stderr, /^add-layers: /);
    assert.equal(r.stdout, '');
  }
  assert.ok(!existsSync(join(dir, 'docker.calls')));
  const help = run('--help');
  assert.equal(help.status, 0);
  assert.match(help.stdout, /--from REF --tag NAME:TAG \[--without-claude\]/);
  // An image that cannot be read is a failure (1), not a wrong argument.
  const missing = run(...from, '--tag', 'x:y');
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /Cannot read the image example\.test\/image:1\. x:y is what it was before\./);
});

test('add-layers.sh is in the image and names layers that exist', () => {
  const script = readFileSync(join(thread, 'add-layers.sh'), 'utf8');
  for (const layer of ['anthropic', 'upstream']) {
    assert.ok(script.includes(`${layer}/harness.json`), layer);
    assert.ok(existsSync(join(thread, 'layers', layer, 'harness.json')), layer);
  }
  assert.match(readFileSync(join(thread, 'Dockerfile'), 'utf8'), /COPY images\/thread\/add-layers\.sh \/usr\/local\/lib\/wrapt\/add-layers\.sh/);
  assert.ok(statSync(join(thread, 'add-layers.sh')).mode & 0o111, 'executable');
});
