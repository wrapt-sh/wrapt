#!/usr/bin/env node
// Image notices, inventory review and source planning (OS1c-3, ADR-0114). Zero dependencies,
// Node 24, ESM.
//
//   node dev/licences/image-sources.mjs check-inventory --image <id> --inventory <tsv>... [--report <file>]
//   node dev/licences/image-sources.mjs check-files     --image <id> --root <dir>
//   node dev/licences/image-sources.mjs plan-sources    --image <id> --inventory <arch>=<tsv>... [--components <json>]
//   node dev/licences/image-sources.mjs check-config    [--root <repo>] [--release <workflow>]
//
// All subcommands take --config <images.json> (default: images.json next to this file).
// Exit 0: ok. Exit 1: a check failed. Exit 2: bad usage, input or configuration.
import { existsSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, posix, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const INVENTORY_HEADER = ['package', 'version', 'arch', 'source', 'source_version', 'licences'];

export class UsageError extends Error {}

const byText = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const sorted = (iterable) => [...iterable].sort(byText);

// ---- configuration -------------------------------------------------------------------------------

export function loadConfig(path) {
  let cfg;
  try {
    cfg = JSON.parse(readFileSync(path, 'utf8'));
  } catch (error) {
    throw new UsageError(`cannot read the configuration ${path}: ${error.message}`);
  }
  for (const key of ['denyTokens', 'copyleftPattern', 'permissive']) {
    if (!Array.isArray(cfg[key])) throw new UsageError(`${path}: "${key}" must be an array`);
  }
  if (!cfg.images || typeof cfg.images !== 'object') throw new UsageError(`${path}: "images" is required`);
  for (const [id, img] of Object.entries(cfg.images)) {
    const seen = new Set();
    for (const [i, entry] of (img.allowlist ?? []).entries()) {
      const label = `${path}: image ${id}, allowlist entry #${i + 1} (${entry?.source ?? '?'})`;
      if (typeof entry?.source !== 'string' || !entry.source) throw new UsageError(`${label} needs a source`);
      if (seen.has(entry.source)) throw new UsageError(`${label} is listed twice`);
      seen.add(entry.source);
      if (typeof entry.class !== 'string' || !entry.class) throw new UsageError(`${label} needs a class`);
      if (typeof entry.note !== 'string' || !entry.note.trim()) throw new UsageError(`${label} needs a note`);
      if (Boolean(entry.component) !== Boolean(entry.versionKey)) throw new UsageError(`${label} needs both component and versionKey, or neither`);
      if (entry.denyOverride === true && (typeof entry.reason !== 'string' || !entry.reason.trim())) {
        throw new UsageError(`${label} has denyOverride but no reason`);
      }
    }
  }
  return cfg;
}

function imageOf(cfg, id) {
  if (!id) throw new UsageError('--image is required');
  const img = cfg.images[id];
  if (!img) throw new UsageError(`unknown image "${id}" (known: ${Object.keys(cfg.images).join(', ')})`);
  return img;
}

// ---- classification ------------------------------------------------------------------------------

// 'deny' | 'copyleft' | 'permissive' | 'unknown'. Unknown and empty need a review like copyleft.
export function classifyToken(token, cfg) {
  const t = token.trim().replace(/^[(,\s]+|[),\s]+$/g, '');
  if (t === '' || t.toLowerCase() === 'unknown') return 'unknown';
  const lower = t.toLowerCase();
  if (cfg.denyTokens.some((d) => lower.includes(d.toLowerCase()))) return 'deny';
  if (cfg.copyleftPattern.some((c) => lower.startsWith(c.toLowerCase()))) return 'copyleft';
  const hyphenated = lower.replace(/\s+/g, '-');
  if (cfg.permissive.some((p) => hyphenated.startsWith(p.toLowerCase()))) return 'permissive';
  return 'unknown';
}

function classifyLicences(licences, cfg) {
  const tokens = licences.split(';').map((t) => t.trim()).filter(Boolean);
  if (tokens.length === 0) tokens.push('unknown');
  const classes = tokens.map((t) => classifyToken(t, cfg));
  const kind = classes.includes('deny') ? 'deny' : classes.includes('copyleft') ? 'copyleft' : classes.includes('unknown') ? 'unknown' : 'permissive';
  return { tokens, kind };
}

// ---- inventories ---------------------------------------------------------------------------------

export function parseInventory(text, label = 'inventory') {
  const lines = text.split('\n').filter((l) => l.trim() !== '');
  const header = (lines[0] ?? '').split('\t');
  if (header.join('\t') !== INVENTORY_HEADER.join('\t')) {
    throw new UsageError(`${label}: header must be ${INVENTORY_HEADER.join(' TAB ')}`);
  }
  return lines.slice(1).map((line, i) => {
    const cols = line.split('\t');
    if (cols.length !== INVENTORY_HEADER.length) throw new UsageError(`${label}: line ${i + 2} has ${cols.length} columns, expected ${INVENTORY_HEADER.length}`);
    return Object.fromEntries(INVENTORY_HEADER.map((k, n) => [k, cols[n]]));
  });
}

function readInventory(path, img = null) {
  if (!existsSync(path)) throw new UsageError(`inventory not found: ${path}`);
  const rows = parseInventory(readFileSync(path, 'utf8'), path);
  if (img?.packageBased === true && rows.length === 0) throw new UsageError(`${path}: no package rows in the inventory of a package-based image (the inventory script failed or the image is empty)`);
  return rows;
}

const REVIEWED_PERMISSIVE = 'permissive-unrecognised-format';
const allowlistOf = (img) => new Map((img.allowlist ?? []).map((e) => [e.source, e]));

// Flagged source packages over inventories [{label, rows}]: copyleft, unknown or denied licences, and every package
// that the review found to carry an obligation, whatever the package says about itself.
function flaggedSources(inventories, cfg, allow) {
  const map = new Map();
  for (const { label, rows } of inventories) {
    for (const r of rows) {
      const c = classifyLicences(r.licences, cfg);
      if (c.kind === 'permissive') {
        const entry = allow.get(r.source);
        if (!entry || entry.class === REVIEWED_PERMISSIVE) continue;
        c.kind = 'copyleft';
      }
      let s = map.get(r.source);
      if (!s) {
        s = { source: r.source, versions: new Set(), packages: new Set(), licences: new Set(), arches: new Set(), kinds: new Set(), specs: new Map() };
        map.set(r.source, s);
      }
      s.versions.add(r.source_version);
      s.packages.add(r.package);
      for (const t of c.tokens) s.licences.add(t);
      s.arches.add(label);
      s.kinds.add(c.kind);
      const specKey = r.source_version;
      if (!s.specs.has(specKey)) s.specs.set(specKey, { arches: new Set(), packages: new Set() });
      s.specs.get(specKey).arches.add(label);
      s.specs.get(specKey).packages.add(r.package);
    }
  }
  return map;
}

// ---- argument parsing ----------------------------------------------------------------------------

const COMMAND_FLAGS = {
  'check-inventory': { multi: ['inventory'], single: ['config', 'image', 'report'] },
  'check-files': { multi: [], single: ['config', 'image', 'root'] },
  'plan-sources': { multi: ['inventory'], single: ['config', 'image', 'components'] },
  'check-config': { multi: [], single: ['config', 'root', 'release', 'thread'] },
};

function parseArgs(command, argv) {
  const spec = COMMAND_FLAGS[command];
  const opts = Object.fromEntries([...spec.multi.map((k) => [k, []]), ...spec.single.map((k) => [k, undefined])]);
  for (let i = 0; i < argv.length; i++) {
    const flag = argv[i];
    const name = flag.startsWith('--') ? flag.slice(2) : null;
    if (!name || !(name in opts)) throw new UsageError(`unknown argument "${flag}" for ${command}`);
    const value = argv[++i];
    if (value === undefined) throw new UsageError(`${flag} needs a value`);
    if (spec.multi.includes(name)) opts[name].push(value);
    else opts[name] = value;
  }
  return opts;
}

const configPath = (opts) => resolve(opts.config ?? join(here, 'images.json'));

// ---- check-inventory -----------------------------------------------------------------------------

function checkInventory(opts) {
  const cfg = loadConfig(configPath(opts));
  const img = imageOf(cfg, opts.image);
  if (opts.inventory.length === 0) throw new UsageError('--inventory is required');
  const inventories = opts.inventory.map((p) => ({ label: p, rows: readInventory(p, img) }));
  const allow = allowlistOf(img);
  const flagged = flaggedSources(inventories, cfg, allow);
  const err = [];
  const unreviewed = [];
  const denied = [];
  const report = [];
  for (const s of [...flagged.values()].sort((a, b) => byText(a.source, b.source))) {
    const entry = allow.get(s.source);
    const isDenied = s.kinds.has('deny');
    const overridden = isDenied && entry?.denyOverride === true;
    const licences = sorted(s.licences);
    if (isDenied && !overridden) {
      denied.push(s.source);
      err.push(`DENIED licence in source package ${s.source}: ${licences.join('; ')} (needs an allowlist entry with denyOverride and a reason)`);
    } else if (!entry) {
      unreviewed.push(s.source);
      err.push(`UNREVIEWED source package ${s.source} (${licences.join('; ')}; binary: ${sorted(s.packages).join(', ')}): review it and add it to the allowlist of image ${opts.image} in dev/licences/images.json`);
    }
    report.push({
      source: s.source,
      versions: sorted(s.versions),
      packages: sorted(s.packages),
      licences,
      class: isDenied ? 'deny' : s.kinds.has('copyleft') ? 'copyleft' : 'unknown',
      allowlisted: Boolean(entry),
      denied: isDenied,
    });
  }
  const stale = sorted([...allow.keys()].filter((k) => !flagged.has(k)));
  for (const s of stale) err.push(`WARN stale allowlist entry ${s}: no flagged package of it in the supplied inventories`);
  if (opts.report) {
    writeFileSync(opts.report, `${JSON.stringify({ image: opts.image, flagged: report, unreviewed, denied, stale }, null, 2)}\n`);
  }
  const reviewed = report.filter((r) => r.allowlisted).length;
  const total = new Set(inventories.flatMap((i) => i.rows.map((r) => r.package))).size;
  const out = [`image ${opts.image}: ${total} packages, ${report.length} flagged source packages, ${reviewed} reviewed, ${unreviewed.length} unreviewed, ${denied.length} denied, ${stale.length} stale`];
  return { code: unreviewed.length || denied.length ? 1 : 0, stdout: `${out.join('\n')}\n`, stderr: err.length ? `${err.join('\n')}\n` : '' };
}

// ---- check-files ---------------------------------------------------------------------------------

// Destination paths the image must hold under its docRoot: generated outputs and copied inputs.
function expectedFiles(img) {
  const paths = [...(img.generatedOutputs ?? [])];
  for (const input of img.copiedInputs ?? []) paths.push(posix.join(input.dest, input.as ?? basename(input.src)));
  return paths;
}

function checkFiles(opts) {
  const cfg = loadConfig(configPath(opts));
  const img = imageOf(cfg, opts.image);
  if (!opts.root) throw new UsageError('--root is required');
  const docRoot = img.docRoot;
  if (!docRoot) throw new UsageError(`image ${opts.image} has no docRoot`);
  const err = [];
  let checked = 0;
  for (const path of expectedFiles(img)) {
    if (!path.startsWith(docRoot)) continue; // lives outside the extracted directory
    const rel = path.slice(docRoot.length);
    const file = join(opts.root, rel);
    checked++;
    if (!existsSync(file)) err.push(`missing ${path} (${rel})`);
    else if (statSync(file).size === 0) err.push(`empty ${path} (${rel})`);
  }
  return { code: err.length ? 1 : 0, stdout: `image ${opts.image}: ${checked} files checked under ${docRoot}\n`, stderr: err.length ? `${err.join('\n')}\n` : '' };
}

// ---- plan-sources --------------------------------------------------------------------------------

function planSources(opts) {
  const cfg = loadConfig(configPath(opts));
  const img = imageOf(cfg, opts.image);
  if (opts.inventory.length === 0) throw new UsageError('--inventory <arch>=<tsv> is required');
  const inventories = opts.inventory.map((spec) => {
    const eq = spec.indexOf('=');
    if (eq <= 0) throw new UsageError(`--inventory needs <arch>=<tsv>, got "${spec}"`);
    return { label: spec.slice(0, eq), rows: readInventory(spec.slice(eq + 1), img) };
  });
  const components = opts.components ? readComponents(opts.components) : null;
  // What the review found permissive needs no source, as long as no licence in it says otherwise. A package with a
  // `vendor` does not come from the distribution, so apt has no source of it: one that needs it stops the plan, unless
  // the review of its `component` names the parts with an obligation, for exactly the installed version.
  const allow = allowlistOf(img);
  const apt = [];
  const notNeeded = [];
  const unresolved = [];
  for (const s of flaggedSources(inventories, cfg, allow).values()) {
    const entry = allow.get(s.source);
    if (entry?.class === REVIEWED_PERMISSIVE && !s.kinds.has('copyleft') && !s.kinds.has('deny')) {
      notNeeded.push(s.source);
      continue;
    }
    if (entry?.vendor) {
      const problem = uncovered(entry, s, components);
      if (problem) unresolved.push(`source package ${s.source} comes from ${entry.vendor}, not from the distribution, and its licence needs its source (${sorted(s.licences).join('; ')}): ${problem}`);
      continue;
    }
    for (const [version, v] of s.specs) {
      apt.push({ source: s.source, version, spec: `${s.source}=${version}`, arches: sorted(v.arches), packages: sorted(v.packages), licences: sorted(s.licences) });
    }
  }
  if (unresolved.length > 0) return { code: 1, stdout: '', stderr: `${sorted(unresolved).join('\n')}\n` };
  // The parts with an obligation inside the programs: an archive from their makers, or a package of the distribution.
  // Such a package can be older than the image's own, and the image's date of Ubuntu may not have it any more. Then the
  // part names the date that has it (`snapshot`) and the checksum of its .dsc (`sha256`).
  const files = new Map();
  const older = [];
  for (const c of components ?? []) {
    for (const p of c.parts ?? []) {
      if (p.apt) {
        if (apt.some((x) => x.spec === p.apt)) continue;
        if (p.snapshot !== undefined || p.sha256 !== undefined) {
          if (!/^\d{8}T\d{6}Z$/.test(p.snapshot) || !/^[0-9a-f]{64}$/.test(p.sha256)) throw new UsageError(`${opts.components}: ${p.apt} needs both, snapshot (20261224T000000Z) and sha256`);
          if (!older.some((x) => x.from.startsWith(`${p.apt} `))) older.push({ source: p.name, version: p.version, from: `${p.apt} ${p.snapshot} ${p.sha256}`, packages: p.in, licences: [p.licence] });
          continue;
        }
        apt.push({ source: p.name, version: p.version, spec: p.apt, arches: sorted(inventories.map((i) => i.label)), packages: p.in, licences: [p.licence] });
        continue;
      }
      if (!files.has(p.url)) files.set(p.url, { file: partFile(p), url: p.url, sha256: p.sha256, parts: new Set(), components: new Set() });
      const f = files.get(p.url);
      if (f.sha256 !== p.sha256) throw new UsageError(`${opts.components}: ${p.url} has two checksums`);
      f.parts.add(`${p.name} ${p.version} (${p.licence})`);
      f.components.add(c.id);
    }
  }
  apt.sort((a, b) => byText(a.source, b.source) || byText(a.version, b.version));
  const other = [];
  const nonCopyleft = new Set(['', 'none', 'permissive', 'no']);
  for (const c of components ?? []) {
    const cls = String(c.copyleft ?? '').toLowerCase();
    if (nonCopyleft.has(cls) || cls.startsWith('proprietary')) continue;
    other.push({ id: c.id ?? c.name, version: c.version ?? null, licence: c.licence ?? null, copyleft: c.copyleft, source: c.source ?? c.sourceTemplate ?? null });
  }
  other.sort((a, b) => byText(String(a.id), String(b.id)));
  const plan = { image: opts.image, apt, ...(older.length > 0 ? { older } : {}), files: [...files.values()].map((f) => ({ ...f, parts: sorted(f.parts), components: sorted(f.components) })).sort((a, b) => byText(a.file, b.file)), other };
  return { code: 0, stdout: `${JSON.stringify(plan, null, 2)}\n`, stderr: notNeeded.length > 0 ? `reviewed as permissive, no source needed: ${sorted(notNeeded).join(', ')}\n` : '' };
}

function readComponents(path) {
  try {
    const data = JSON.parse(readFileSync(path, 'utf8'));
    return Array.isArray(data) ? data : (data.components ?? []);
  } catch (error) {
    throw new UsageError(`cannot read ${path}: ${error.message}`);
  }
}

// 5:29.9.2-1~ubuntu.24.04~noble -> 29.9.2
const upstreamVersion = (v) => v.replace(/^\d+:/, '').replace(/-[^-]*$/, '');

// Why the parts of a vendor package are not covered; '' when they are.
function uncovered(entry, s, components) {
  if (!entry.component) return 'no component names what is inside';
  if (!components) return `its parts are in the component ${entry.component}; pass --components`;
  const component = components.find((c) => c.id === entry.component);
  if (!component?.parts?.length) return `the component ${entry.component} names no parts`;
  const reviewed = component.partsReviewed?.[entry.versionKey];
  const installed = sorted(s.versions).map(upstreamVersion).filter((v) => v !== reviewed);
  return installed.length > 0 ? `the image has ${installed.join(', ')}, the parts were reviewed for ${reviewed} (node dev/licences/parts.mjs review)` : '';
}

const partFile = (p) => `parts/${`${p.name}-${p.version}`.replace(/[^A-Za-z0-9._-]+/g, '-')}${/\.(zip|crate|tgz|tar\.[a-z0-9]+)$/.exec(p.url)?.[0] ?? '.tar.gz'}`;

// ---- dockerignore --------------------------------------------------------------------------------

function globToRegExp(pattern) {
  let re = '';
  for (let i = 0; i < pattern.length; i++) {
    const c = pattern[i];
    if (c === '*' && pattern[i + 1] === '*') {
      i++;
      if (pattern[i + 1] === '/') {
        i++;
        re += '(?:.*/)?';
      } else re += '.*';
    } else if (c === '*') re += '[^/]*';
    else if (c === '?') re += '[^/]';
    else re += c.replace(/[.+^${}()|[\]\\]/g, '\\$&');
  }
  return new RegExp(`^${re}$`);
}

// A path is matched by a pattern when the pattern matches the path or one of its parent
// directories (so `!crates/` allows everything below). The last matching pattern wins.
export function isAllowedByDockerignore(path, patterns) {
  const parts = path.split('/');
  const prefixes = parts.map((_, i) => parts.slice(0, i + 1).join('/'));
  let allowed = true;
  for (const raw of patterns) {
    const negated = raw.startsWith('!');
    const pattern = (negated ? raw.slice(1) : raw).replace(/^\/+|\/+$/g, '');
    if (pattern === '') continue;
    const re = globToRegExp(pattern);
    if (prefixes.some((p) => re.test(p))) allowed = negated;
  }
  return allowed;
}

const ignorePatterns = (text) => text.split('\n').map((l) => l.trim()).filter((l) => l && !l.startsWith('#'));

// ---- Dockerfile ----------------------------------------------------------------------------------

// COPY source tokens (without --from COPYs) of the stage named `target`.
function stageCopySources(text, target) {
  const lines = text.replace(/\\\r?\n/g, ' ').split('\n');
  let inStage = false;
  const sources = [];
  for (const line of lines) {
    const from = /^\s*FROM\s+.*?(?:\s+AS\s+(\S+))?\s*$/i.exec(line);
    if (from) {
      inStage = (from[1] ?? '').toLowerCase() === target.toLowerCase();
      continue;
    }
    if (!inStage) continue;
    const copy = /^\s*(?:COPY|ADD)\s+(.*)$/i.exec(line);
    if (!copy) continue;
    const tokens = copy[1].trim().split(/\s+/);
    if (tokens.some((t) => t.startsWith('--from='))) continue;
    const args = tokens.filter((t) => !t.startsWith('--'));
    sources.push(...args.slice(0, -1));
  }
  return sources;
}

const stageExists = (text, target) => new RegExp(`^\\s*FROM\\s+.*\\s+AS\\s+${target.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*$`, 'im').test(text.replace(/\\\r?\n/g, ' '));

// ---- release workflow ----------------------------------------------------------------------------

const indentOf = (line) => line.length - line.trimStart().length;
const isBlankOrComment = (line) => line.trim() === '' || line.trim().startsWith('#');
const unquote = (s) => s.trim().replace(/\s+#.*$/, '').replace(/^["']|["']$/g, '');

// docker/build-push-action steps: {file, target, push}.
export function buildPushSteps(text) {
  const lines = text.split('\n');
  const steps = [];
  for (let i = 0; i < lines.length; i++) {
    if (!/uses:\s*docker\/build-push-action@/.test(lines[i])) continue;
    let start = i;
    let stepIndent = indentOf(lines[i]);
    if (!/^\s*-\s/.test(lines[i])) {
      for (let j = i - 1; j >= 0; j--) {
        if (/^\s*-\s/.test(lines[j]) && indentOf(lines[j]) < indentOf(lines[i])) {
          start = j;
          stepIndent = indentOf(lines[j]);
          break;
        }
      }
    }
    const block = [];
    for (let j = start + 1; j < lines.length; j++) {
      if (!isBlankOrComment(lines[j]) && indentOf(lines[j]) <= stepIndent) break;
      block.push(lines[j]);
    }
    const step = { file: null, target: null, push: false };
    for (const line of [lines[start], ...block]) {
      const m = /^\s*(?:-\s+)?(file|target|push|outputs):\s*(.*)$/.exec(line);
      if (!m) continue;
      const value = unquote(m[2]);
      if (m[1] === 'file') step.file = value;
      else if (m[1] === 'target') step.target = value;
      else if (m[1] === 'push' && value === 'true') step.push = true;
      // Also inside an expression: what can push counts as a push.
      else if (m[1] === 'outputs' && /\bpush=true\b/.test(value)) step.push = true;
    }
    steps.push(step);
  }
  return steps;
}

// The lines of one job of a workflow file.
function jobText(text, name) {
  const lines = text.split('\n');
  const start = lines.findIndex((l) => l.trimEnd() === `  ${name}:`);
  if (start < 0) return '';
  const length = lines.slice(start + 1).findIndex((l) => !isBlankOrComment(l) && indentOf(l) <= 2);
  return `${lines.slice(start + 1, length < 0 ? undefined : start + 1 + length).join('\n')}\n`;
}

// Job name -> needs[] from a workflow file's `jobs:` section.
export function parseJobNeeds(text) {
  const lines = text.split('\n');
  const jobs = new Map();
  let inJobs = false;
  let current = null;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (isBlankOrComment(line)) continue;
    if (indentOf(line) === 0) {
      inJobs = /^jobs:\s*$/.test(line);
      current = null;
      continue;
    }
    if (!inJobs) continue;
    const job = /^ {2}([A-Za-z0-9_-]+):\s*$/.exec(line);
    if (job) {
      current = job[1];
      jobs.set(current, []);
      continue;
    }
    if (!current) continue;
    const needs = /^ {4}needs:\s*(.*)$/.exec(line);
    if (!needs) continue;
    const rest = unquote(needs[1]);
    if (rest.startsWith('[')) jobs.get(current).push(...rest.replace(/^\[|\]$/g, '').split(',').map((s) => s.trim()).filter(Boolean));
    else if (rest) jobs.get(current).push(rest);
    else {
      for (let j = i + 1; j < lines.length; j++) {
        const item = /^\s+-\s+(\S+)\s*$/.exec(lines[j]);
        if (!item || indentOf(lines[j]) <= 4) break;
        jobs.get(current).push(item[1]);
      }
    }
  }
  return jobs;
}

// ---- check-config --------------------------------------------------------------------------------

// The workflows that publish images, and what each job waits for: the source of the packages comes before the version tag.
const PUBLISHING = [
  {
    option: 'release', file: 'release.yml', order: 'images, sources, images-manifest',
    needs: { sources: ['plan', 'images', 'publish'], 'images-manifest': ['sources'] },
  },
  {
    option: 'thread', file: 'thread-image.yml', order: 'image, sources, publish',
    needs: { sources: ['image'], publish: ['image', 'sources'] },
    // The image is built into a file, and tested and scanned. One job can write to a registry, when publishing is on.
    checks: { job: 'image', uses: ['images/thread/tests/run.sh', './.github/actions/thread-image-scan'] },
    publish: { job: 'publish', when: "needs.plan.outputs.publish == 'true'" },
  },
];

const REACHES_REGISTRY = /packages:\s*write|write-all|\bdocker login\b|docker\/login-action@|\bpush:\s*(?:true|\$\{\{)|\bpush=true\b|--push\b|type=registry|\b(?:docker|podman|crane|oras) push\b|\bskopeo (?:copy|sync|login)\b|\bimagetools create\b|\bthread\/publish\.sh\b/;

function checkConfig(opts) {
  const cfg = loadConfig(configPath(opts));
  const root = resolve(opts.root ?? join(here, '..', '..'));
  const err = [];
  const out = [];
  for (const [id, img] of Object.entries(cfg.images)) {
    const inputs = img.copiedInputs ?? [];
    for (const input of inputs) {
      if (!existsSync(join(root, input.src))) err.push(`image ${id}: copied input ${input.src} does not exist in the repository`);
    }
    if (!img.dockerfileGuard || inputs.length === 0) continue;
    const dockerfile = join(root, img.dockerfile);
    if (!existsSync(dockerfile)) {
      err.push(`image ${id}: Dockerfile ${img.dockerfile} does not exist`);
      continue;
    }
    const text = readFileSync(dockerfile, 'utf8');
    if (!stageExists(text, img.target)) {
      err.push(`image ${id}: Dockerfile ${img.dockerfile} has no stage "${img.target}"`);
      continue;
    }
    const copied = stageCopySources(text, img.target);
    const ignoreFile = img.dockerignore ? join(root, img.dockerignore) : null;
    const patterns = ignoreFile && existsSync(ignoreFile) ? ignorePatterns(readFileSync(ignoreFile, 'utf8')) : null;
    if (img.dockerignore && !patterns) err.push(`image ${id}: dockerignore ${img.dockerignore} does not exist`);
    for (const input of inputs) {
      const named = copied.some((c) => c === input.src || (c.endsWith('/') && input.src.startsWith(c)));
      if (!named) err.push(`image ${id}: ${input.src} is not copied by a COPY line of the final stage "${img.target}" in ${img.dockerfile}`);
      if (patterns && !isAllowedByDockerignore(input.src, patterns)) err.push(`image ${id}: ${input.src} is excluded by ${img.dockerignore} (add !${input.src})`);
    }
  }
  for (const w of PUBLISHING) {
    const file = resolve(opts[w.option] ?? join(root, '.github', 'workflows', w.file));
    if (!existsSync(file)) {
      err.push(`workflow not found: ${file}`);
      continue;
    }
    const text = readFileSync(file, 'utf8');
    const pushed = buildPushSteps(text).filter((step) => step.push || w.publish);
    for (const step of pushed) {
      const found = Object.entries(cfg.images).find(([, img]) => img.dockerfile === step.file && (img.target ?? null) === step.target);
      const where = `${step.file} target ${step.target}`;
      if (!found) err.push(`${w.file} pushes ${where}, which is not listed in images.json`);
      else if (found[1].published !== 'public-candidate') err.push(`${w.file} pushes ${where} (${found[0]}), published is "${found[1].published}", not public-candidate`);
    }
    const jobs = parseJobNeeds(text);
    const names = Object.entries(cfg.images)
      .filter(([, i]) => i.published === 'public-candidate' && i.packageBased === true)
      .filter(([, i]) => pushed.some((step) => i.dockerfile === step.file && (i.target ?? null) === step.target))
      .map(([id]) => id);
    if (!jobs.has('sources')) {
      if (names.length > 0) {
        err.push(`${w.file}: image ${names.join(', ')} is package-based and public-candidate but the workflow has no sources job`);
      } else out.push(`${w.file}: sources job not required, it pushes no package-based image`);
      continue;
    }
    for (const [job, needs] of Object.entries(w.needs)) {
      if (!jobs.has(job)) {
        err.push(`${w.file}: job ${job} not found`);
        continue;
      }
      const has = jobs.get(job);
      for (const need of needs) {
        if (!has.includes(need)) err.push(`${w.file}: job ${job}: needs must include ${need} (has: ${has.join(', ') || 'none'})`);
      }
    }
    if (w.checks) {
      const steps = jobText(text, w.checks.job);
      const built = steps.indexOf('uses: docker/build-push-action@');
      for (const used of w.checks.uses) {
        if (built < 0 || steps.indexOf(used) < built) err.push(`${w.file}: job ${w.checks.job} must use ${used} after the image is built`);
      }
    }
    if (w.publish) {
      const { job, when } = w.publish;
      const last = jobText(text, job);
      if (!last.split('\n').includes(`    if: ${when}`)) err.push(`${w.file}: job ${job} must have the condition ${when}`);
      for (const line of text.replace(last.trimEnd(), '').split('\n')) {
        if (!isBlankOrComment(line) && REACHES_REGISTRY.test(line)) err.push(`${w.file}: "${line.trim()}" is only allowed in the job ${job}`);
      }
    }
    out.push(`${w.file}: order of ${w.order} checked`);
  }
  return { code: err.length ? 1 : 0, stdout: `${[...out, err.length ? '' : 'config ok'].filter(Boolean).join('\n')}\n`, stderr: err.length ? `${err.join('\n')}\n` : '' };
}

// ---- entry point ---------------------------------------------------------------------------------

const COMMANDS = { 'check-inventory': checkInventory, 'check-files': checkFiles, 'plan-sources': planSources, 'check-config': checkConfig };

export function main(argv) {
  try {
    const [command, ...rest] = argv;
    if (!command || !COMMANDS[command]) throw new UsageError(`usage: image-sources.mjs <${Object.keys(COMMANDS).join('|')}> [options]`);
    return COMMANDS[command](parseArgs(command, rest));
  } catch (error) {
    if (error instanceof UsageError) return { code: 2, stdout: '', stderr: `${error.message}\n` };
    throw error;
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const result = main(process.argv.slice(2));
  process.stdout.write(result.stdout);
  process.stderr.write(result.stderr);
  process.exitCode = result.code;
}
