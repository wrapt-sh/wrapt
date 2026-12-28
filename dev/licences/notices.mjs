#!/usr/bin/env node
// Third-party notices generator (OS1c, ADR-0114). Zero dependencies, Node 24, ESM.
//
//   node dev/licences/notices.mjs generate [--only rust|js|go|npm|root] [--allow-missing]
//   node dev/licences/notices.mjs check    [--only rust|js|go|npm|root]
//
// Reads the artifact table (notices.json) and the vendored list (vendored.json), asks cargo, pnpm
// and go-licenses for the dependency data, and writes one THIRD_PARTY_NOTICES.md per artifact plus
// the root index. `check` regenerates in memory and exits 1 when a committed file differs.
// Exit 0: ok. Exit 1: stale files. Exit 2: bad usage, input, or a package without a licence text.
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const repoRootDefault = resolve(here, '..', '..');

class NoticeError extends Error {}

const byText = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const compareEntries = (a, b) => byText(a.name, b.name) || byText(a.version, b.version);

function isOwn(name, patterns = []) {
  return patterns.some((p) => (p.endsWith('*') ? name.startsWith(p.slice(0, -1)) : name === p));
}

// ---- Readers -----------------------------------------------------------------------------------

// Normal (runtime) dependencies of one workspace package, from the `cargo metadata` resolve graph.
// Our own workspace crates are left out; their dependencies are still followed.
export function readCargo(metadata, { package: root, baseDir, skip = [] }) {
  const members = new Set(metadata.workspace_members);
  const byId = new Map(metadata.packages.map((p) => [p.id, p]));
  const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));
  const start = metadata.packages.find((p) => members.has(p.id) && p.name === root);
  if (!start) throw new NoticeError(`cargo: workspace package "${root}" not found`);
  const seen = new Set([start.id]);
  const queue = [start.id];
  const entries = [];
  while (queue.length > 0) {
    const id = queue.pop();
    for (const dep of nodes.get(id)?.deps ?? []) {
      if (!dep.dep_kinds.some((k) => k.kind === null || k.kind === undefined)) continue;
      const pkg = byId.get(dep.pkg);
      if (!pkg || seen.has(pkg.id) || skip.includes(pkg.name)) continue;
      seen.add(pkg.id);
      queue.push(pkg.id);
      if (members.has(pkg.id) || pkg.source === null) continue;
      entries.push({
        ecosystem: 'rust',
        name: pkg.name,
        version: pkg.version,
        licence: pkg.license ?? (pkg.license_file ? 'See licence file' : 'Unknown'),
        source: pkg.repository ?? pkg.homepage ?? '',
        dir: resolve(baseDir, dirname(pkg.manifest_path)),
      });
    }
  }
  return entries.sort(compareEntries);
}

// `pnpm licenses list --json --long`: { "<licence>": [{ name, versions, paths, license, homepage }] }.
export function readPnpm(report, { baseDir, own = [] }) {
  const seen = new Map();
  for (const group of Object.values(report)) {
    for (const pkg of group) {
      if (isOwn(pkg.name, own)) continue;
      pkg.versions.forEach((version, i) => {
        const key = `${pkg.name}@${version}`;
        if (seen.has(key)) return;
        const path = pkg.paths?.[i] ?? pkg.paths?.[0];
        seen.set(key, {
          ecosystem: 'js',
          name: pkg.name,
          version,
          licence: pkg.license ?? 'Unknown',
          source: pkg.homepage ?? '',
          dir: path ? resolve(baseDir, path) : null,
        });
      });
    }
  }
  return [...seen.values()].sort(compareEntries);
}

// CSV from go-notices.tmpl: module,version,licence,licence path (the path may hold commas).
export function readGoCsv(text, { baseDir, own = [] }) {
  const entries = [];
  for (const line of text.split('\n')) {
    if (line.trim() === '') continue;
    const [name, version, licence, ...rest] = line.split(',');
    if (isOwn(name, own)) continue;
    const path = rest.join(',').trim();
    entries.push({
      ecosystem: 'go',
      name,
      version,
      licence,
      source: `https://pkg.go.dev/${name}`,
      files: path !== '' && path !== 'Unknown' ? [resolve(baseDir, path)] : [],
    });
  }
  return entries.sort(compareEntries);
}

// A package-lock.json (v2 or v3) of a bundled npm tree, as `npm ci` installs it: `omit` lists
// `dev` and `optional` for `--omit=dev` and `--omit=optional`. Licence texts come from the
// installed tree (`modulesDir`, default `<baseDir>/node_modules`). A platform binary (an optional
// package with `os` or `cpu`) takes the texts of its parent package (the longest other package
// name that is a prefix of `<name>-`), because `npm ci` installs only the running platform's and
// the notices must not depend on the machine that generates them.
export function readNpmLock(lock, { baseDir, omit = [], modulesDir = join(baseDir, 'node_modules') }) {
  if (!(lock.lockfileVersion >= 2) || typeof lock.packages !== 'object' || lock.packages === null) {
    throw new NoticeError('npm lockfile: lockfileVersion 2 or 3 with a "packages" table is required');
  }
  const nameOf = (key) => key.slice(key.lastIndexOf('node_modules/') + 'node_modules/'.length);
  const dev = omit.includes('dev');
  const optional = omit.includes('optional');
  const kept = [];
  for (const [key, pkg] of Object.entries(lock.packages)) {
    if (key === '' || pkg.link || !key.startsWith('node_modules/')) continue;
    if ((dev && pkg.dev) || (optional && pkg.optional) || (dev && optional && pkg.devOptional)) continue;
    kept.push({ key, pkg, name: nameOf(key) });
  }
  const topLevel = kept.filter((e) => e.key === `node_modules/${e.name}` && !e.pkg.os && !e.pkg.cpu);
  const entries = kept.map(({ key, pkg, name }) => {
    let dirKey = key;
    if (pkg.os || pkg.cpu) {
      const parent = topLevel
        .filter((e) => name.startsWith(`${e.name}-`))
        .sort((a, b) => b.name.length - a.name.length)[0];
      if (parent) dirKey = parent.key;
    }
    return {
      ecosystem: 'npm',
      name,
      version: pkg.version,
      licence: pkg.license ?? 'Unknown',
      source: `https://www.npmjs.com/package/${name}`,
      dir: join(modulesDir, dirKey.slice('node_modules/'.length)),
    };
  });
  return entries.sort(compareEntries);
}

// ---- Licence texts -------------------------------------------------------------------------------

const LICENCE_FILE = /^(licen[cs]e|copying|notice|unlicense)([-_.].*)?$/i;

export function normaliseText(raw) {
  return raw
    .replaceAll('\r\n', '\n')
    .replace(/^# source: [^\n]*\n+/, '')
    .trim();
}

function licenceFiles(entry) {
  if (entry.files) return entry.files;
  if (!entry.dir || !existsSync(entry.dir)) return [];
  const files = [];
  for (const name of readdirSync(entry.dir).sort(byText)) {
    const full = join(entry.dir, name);
    if (statSync(full).isFile()) {
      if (LICENCE_FILE.test(name)) files.push(full);
    } else if (/^\.?licen[cs]es$/i.test(name)) {
      // REUSE style: one text per SPDX id in a LICENSES directory.
      for (const inner of readdirSync(full).sort(byText)) {
        if (statSync(join(full, inner)).isFile()) files.push(join(full, inner));
      }
    }
  }
  return files;
}

// Every licence text a package ships, or the reviewed supplemental text. None at all is an error.
export function resolveTexts(entry, { supplementalDir, allowMissing = false }) {
  const texts = [];
  for (const file of licenceFiles(entry)) {
    const text = normaliseText(readFileSync(file, 'utf8'));
    if (text !== '' && !texts.includes(text)) texts.push(text);
  }
  if (texts.length > 0) return texts;
  const supplemental = join(
    supplementalDir,
    `${entry.name.replaceAll('/', '__')}-${entry.version}.txt`,
  );
  if (existsSync(supplemental)) return [normaliseText(readFileSync(supplemental, 'utf8'))];
  if (allowMissing) {
    process.stderr.write(`warning: ${entry.ecosystem}: ${entry.name} ${entry.version} (${entry.licence}) ships no licence text\n`);
    return [`LICENCE TEXT MISSING: add dev/licences/supplemental/${entry.name.replaceAll('/', '__')}-${entry.version}.txt`];
  }
  throw new NoticeError(
    `${entry.ecosystem}: ${entry.name} ${entry.version} (${entry.licence}) ships no licence text; ` +
      `add dev/licences/supplemental/${entry.name.replaceAll('/', '__')}-${entry.version}.txt`,
  );
}

// ---- Rendering -----------------------------------------------------------------------------------

const cell = (value) =>
  String(value ?? '')
    .replaceAll('|', '\\|')
    .replaceAll('\n', ' ');

function fenced(text) {
  const longest = Math.max(2, ...[...text.matchAll(/`+/g)].map((m) => m[0].length));
  const fence = '`'.repeat(longest + 1);
  return `${fence}text\n${text}\n${fence}`;
}

// entries and extra: { name, version, licence, source, texts }. `extra` (vendored material, fonts) is
// listed with the rest; the split only keeps the call sites readable.
export function renderNotices({ title, entries, extra = [] }) {
  const all = [...entries, ...extra].sort(compareEntries);
  const groups = new Map();
  for (const entry of all) {
    for (const text of entry.texts) {
      const group = groups.get(text) ?? { text, packages: [], licences: new Set() };
      group.packages.push(`${entry.name} ${entry.version}`);
      group.licences.add(entry.licence);
      groups.set(text, group);
    }
  }
  const ordered = [...groups.values()].sort(
    (a, b) => byText(a.packages[0], b.packages[0]) || byText(a.text, b.text),
  );
  const lines = [
    `# Third-party notices: ${title}`,
    '',
    `This file lists the third-party components that ${title} contains or links, with their licences and licence texts.`,
    'It is generated by `node dev/licences/notices.mjs generate`; do not edit it by hand.',
    '',
    '## Components',
    '',
    '| Name | Version | Licence | Source |',
    '|---|---|---|---|',
    ...all.map(
      (e) => `| ${cell(e.name)} | ${cell(e.version)} | ${cell(e.licence)} | ${cell(e.source)} |`,
    ),
    '',
    '## Licence texts',
    '',
  ];
  ordered.forEach((group, i) => {
    lines.push(
      `### ${i + 1}. ${[...group.licences].sort(byText).join(', ')}`,
      '',
      `Applies to: ${group.packages.join(', ')}`,
      '',
      fenced(group.text),
      '',
    );
  });
  return `${lines.join('\n').trimEnd()}\n`;
}

export function renderRoot(config, vendored) {
  const lines = [
    '# Third-party notices',
    '',
    'Each artifact we distribute has its own notices file, generated from its real dependency data by',
    '`node dev/licences/notices.mjs generate`. CI fails when a committed file is stale. This index is generated too.',
    '',
    '## Artifacts',
    '',
    '| Artifact | Kind | Notices file |',
    '|---|---|---|',
    ...[...config.artifacts]
      .sort((a, b) => byText(a.output, b.output))
      .map((a) => `| ${cell(a.id)} | ${a.ecosystem} | [${cell(a.output)}](${a.output}) |`),
    '',
    '## Vendored material',
    '',
    '| Item | Version | Licence | Holder | Source | Path |',
    '|---|---|---|---|---|---|',
    ...[...vendored.items]
      .sort((a, b) => byText(a.name, b.name))
      .map(
        (v) =>
          `| ${cell(v.name)} | ${cell(v.version)} | ${cell(v.licence)} | ${cell(v.holder)} | ${cell(v.source)} | \`${v.path}\` |`,
      ),
    '',
    '## Fonts',
    '',
    '| Font | Package | Licence | Source | Licence text |',
    '|---|---|---|---|---|',
    ...[...config.fonts]
      .sort((a, b) => byText(a.name, b.name))
      .map(
        (f) =>
          `| ${cell(f.name)} | ${cell(f.package ?? '')} ${cell(f.version)} | ${cell(f.licence)} | ${cell(f.source)} | [${cell(f.text)}](${f.text}) |`,
      ),
  ];
  // Data that an image build fetches: it is in the image and not in this repository.
  const data = config.data ?? [];
  if (data.length > 0) {
    lines.push(
      '',
      '## Data in our images',
      '',
      '| Data | Licence | Source | Attribution | Image | Path |',
      '|---|---|---|---|---|---|',
      ...[...data]
        .sort((a, b) => byText(a.name, b.name))
        .map(
          (d) =>
            `| ${cell(d.name)} | [${cell(d.licence)}](${d.licenceUrl}) | ${cell(d.source)} | ${cell(d.attribution)} | ${cell(d.image)} | \`${d.path}\` |`,
        ),
    );
  }
  return `${lines.join('\n')}\n`;
}

// ---- Building ------------------------------------------------------------------------------------

function readRepoText(ctx, path) {
  const full = join(ctx.repoRoot, path);
  if (!existsSync(full)) throw new NoticeError(`licence text ${path} does not exist`);
  return normaliseText(readFileSync(full, 'utf8'));
}

// The npm trees of one artifact, from their lockfiles; the same package in two trees is listed once.
function readNpmTrees(artifact, ctx) {
  const seen = new Map();
  for (const tree of artifact.lockfiles) {
    const lockPath = join(ctx.repoRoot, tree.path);
    if (!existsSync(lockPath)) throw new NoticeError(`${artifact.id}: ${tree.path} does not exist`);
    const baseDir = dirname(lockPath);
    // `tree.modules` (a repository path) replaces `<lockfile directory>/node_modules`; the tests use it.
    const modulesDir = tree.modules ? join(ctx.repoRoot, tree.modules) : join(baseDir, 'node_modules');
    if (!existsSync(modulesDir)) {
      const flags = (tree.omit ?? []).map((o) => ` --omit=${o}`).join('');
      throw new NoticeError(
        `${artifact.id}: ${dirname(tree.path)}/node_modules is missing (its licence texts); ` +
          `run \`npm ci --ignore-scripts${flags}\` in ${dirname(tree.path)} first`,
      );
    }
    const lock = JSON.parse(readFileSync(lockPath, 'utf8'));
    for (const e of readNpmLock(lock, { baseDir, omit: tree.omit ?? [], modulesDir })) {
      const key = `${e.name}@${e.version}`;
      if (!seen.has(key)) seen.set(key, e);
    }
  }
  return [...seen.values()].sort(compareEntries);
}

export function buildArtifact(artifact, ctx) {
  const { config } = ctx;
  let entries;
  if (artifact.ecosystem === 'rust') {
    entries = readCargo(artifact.manifest ? ctx.inputs.cargoManifests[artifact.manifest] : ctx.inputs.cargo, {
      package: artifact.package,
      baseDir: ctx.repoRoot,
      skip: config.skipRustPackages ?? [],
    });
  } else if (artifact.ecosystem === 'js') {
    entries = readPnpm(ctx.inputs.pnpm[artifact.filter], {
      baseDir: ctx.repoRoot,
      own: config.ownPackages,
    });
  } else if (artifact.ecosystem === 'go') {
    entries = readGoCsv(ctx.inputs.go[artifact.id], {
      baseDir: ctx.repoRoot,
      own: config.ownPackages,
    });
  } else if (artifact.ecosystem === 'npm') {
    entries = readNpmTrees(artifact, ctx);
  } else {
    throw new NoticeError(`artifact ${artifact.id}: unknown ecosystem ${artifact.ecosystem}`);
  }
  const problems = [];
  const resolved = [];
  for (const e of entries) {
    try {
      resolved.push({ ...e, texts: resolveTexts(e, ctx) });
    } catch (error) {
      if (!(error instanceof NoticeError)) throw error;
      problems.push(error.message);
    }
  }
  if (problems.length > 0) throw new NoticeError(problems.join('\n'));
  const extra = [];
  for (const id of artifact.vendored ?? []) {
    const item = ctx.vendored.items.find((v) => v.id === id);
    if (!item) throw new NoticeError(`artifact ${artifact.id}: unknown vendored item ${id}`);
    extra.push({
      name: `${item.name} (vendored)`,
      version: item.version,
      licence: item.licence,
      source: item.source,
      texts: [readRepoText(ctx, item.licencePath)],
    });
  }
  if (artifact.node) {
    // The Node.js runtime the toolchain bundles; its LICENSE carries the licences of what Node bundles.
    const node = artifact.node;
    extra.push({
      name: `${node.name} (runtime)`,
      version: node.version,
      licence: node.licence,
      source: node.source,
      texts: [readRepoText(ctx, node.text)],
    });
  }
  for (const id of artifact.fonts ?? []) {
    const font = config.fonts.find((f) => f.id === id);
    if (!font) throw new NoticeError(`artifact ${artifact.id}: unknown font ${id}`);
    extra.push({
      name: `${font.name} (font)`,
      version: font.version,
      licence: font.licence,
      source: font.source,
      texts: [readRepoText(ctx, font.text)],
    });
  }
  return renderNotices({ title: artifact.id, entries: resolved, extra });
}

export function checkOutputs(expected, outRoot) {
  const stale = [];
  for (const [path, content] of expected) {
    const full = join(outRoot, path);
    if (!existsSync(full) || readFileSync(full, 'utf8') !== content) stale.push(path);
  }
  return stale;
}

// ---- Command line --------------------------------------------------------------------------------

function run(command, args, cwd, env = {}) {
  const result = spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    maxBuffer: 1 << 30,
    env: { ...process.env, ...env },
  });
  if (result.error || result.status !== 0) {
    throw new NoticeError(
      `${command} ${args.join(' ')} failed: ${result.error?.message ?? result.stderr}`,
    );
  }
  return result.stdout;
}

// The Go SDKs build on Linux, macOS and Windows, so their notices cover the union of the reports.
const GO_PLATFORMS = ['linux', 'windows', 'darwin'];

export function mergeGoReports(reports) {
  const lines = new Set();
  for (const report of reports) {
    for (const line of report.split('\n')) if (line.trim() !== '') lines.add(line);
  }
  return `${[...lines].sort(byText).join('\n')}\n`;
}

// `pnpm licenses list --json` prints the plain text "No licenses in packages found" when the
// filtered project has no matching dependencies; that is an empty report.
export function parsePnpmJson(text) {
  if (/^\s*No licenses/i.test(text)) return {};
  return JSON.parse(text);
}

function gather(artifacts, repoRoot) {
  const inputs = { cargo: null, cargoManifests: {}, pnpm: {}, go: {} };
  for (const a of artifacts) {
    if (a.ecosystem === 'rust' && a.manifest) {
      // A separate Cargo workspace (the desktop shell): its own metadata, resolved offline.
      inputs.cargoManifests[a.manifest] ??= JSON.parse(
        run(
          'cargo',
          ['metadata', '--locked', '--offline', '--format-version', '1', '--manifest-path', a.manifest],
          repoRoot,
        ),
      );
    } else if (a.ecosystem === 'rust' && !inputs.cargo) {
      inputs.cargo = JSON.parse(
        run('cargo', ['metadata', '--locked', '--offline', '--format-version', '1'], repoRoot),
      );
    } else if (a.ecosystem === 'js') {
      inputs.pnpm[a.filter] = parsePnpmJson(
        run(
          'pnpm',
          ['--filter-prod', a.filter, 'licenses', 'list', '--prod', '--json', '--long'],
          repoRoot,
        ),
      );
    } else if (a.ecosystem === 'go') {
      inputs.go[a.id] = mergeGoReports(
        GO_PLATFORMS.map((goos) =>
          run(
            'go-licenses',
            [
              'report',
              './...',
              '--template',
              join(here, 'go-notices.tmpl'),
              '--ignore',
              'github.com/wrapt-sh',
            ],
            join(repoRoot, a.dir),
            { GOOS: goos },
          ),
        ),
      );
    }
  }
  return inputs;
}

export function main(argv, { repoRoot = repoRootDefault } = {}) {
  const [command, ...rest] = argv;
  const onlyAt = rest.indexOf('--only');
  const only = onlyAt >= 0 ? rest[onlyAt + 1] : null;
  const allowMissing = command === 'generate' && rest.includes('--allow-missing');
  if (
    !['generate', 'check'].includes(command) ||
    (only !== null && !['rust', 'js', 'go', 'npm', 'root'].includes(only))
  ) {
    process.stderr.write('usage: notices.mjs generate|check [--only rust|js|go|npm|root]\n');
    return 2;
  }
  try {
    const config = JSON.parse(readFileSync(join(here, 'notices.json'), 'utf8'));
    const vendored = JSON.parse(readFileSync(join(here, 'vendored.json'), 'utf8'));
    const artifacts = config.artifacts.filter((a) => only === null || a.ecosystem === only);
    const ctx = {
      repoRoot,
      supplementalDir: join(here, 'supplemental'),
      allowMissing,
      config,
      vendored,
      inputs: gather(artifacts, repoRoot),
    };
    const expected = new Map();
    const problems = new Set();
    for (const artifact of artifacts) {
      try {
        expected.set(artifact.output, buildArtifact(artifact, ctx));
      } catch (error) {
        if (!(error instanceof NoticeError)) throw error;
        for (const line of error.message.split('\n')) problems.add(line);
      }
    }
    if (problems.size > 0) throw new NoticeError([...problems].sort(byText).join('\n'));
    if (only === null || only === 'root') expected.set(config.root, renderRoot(config, vendored));
    if (command === 'generate') {
      for (const [path, content] of expected) {
        mkdirSync(dirname(join(repoRoot, path)), { recursive: true });
        writeFileSync(join(repoRoot, path), content);
      }
      process.stdout.write(`wrote ${expected.size} notices files\n`);
      return 0;
    }
    const stale = checkOutputs(expected, repoRoot);
    if (stale.length > 0) {
      process.stderr.write(
        `stale notices (run: node dev/licences/notices.mjs generate):\n${stale.map((p) => `  ${p}\n`).join('')}`,
      );
      return 1;
    }
    process.stdout.write(`${expected.size} notices files are up to date\n`);
    return 0;
  } catch (error) {
    if (!(error instanceof NoticeError)) throw error;
    process.stderr.write(`notices: ${error.message}\n`);
    return 2;
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
