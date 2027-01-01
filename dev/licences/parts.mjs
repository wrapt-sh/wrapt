#!/usr/bin/env node
// The parts inside the programs of the thread image that ask something of whoever passes them on (MPL, LGPL and the
// like), as images/thread/components.json names them: `parts` of a component, reviewed for the versions in
// `partsReviewed`. components.test.mjs fails when versions.toml has moved on. Zero dependencies, Node 24, ESM.
//
//   node dev/licences/parts.mjs review [--write]
//     Reads the lock file of every pinned program (`partsFrom`), looks up the licences at https://api.deps.dev and
//     compares. --write adds and removes parts under the MPL and records the version; read the diff. A part under
//     another licence that is not permissive needs a decision (images/thread/README.md). It also writes the licence
//     texts of all parts to images/thread/third-party/<component>/PARTS.txt. A part whose package has no licence text
//     gets the one of its maker's repository, at the commit of the package, and --write notes address and checksum in
//     parts-texts.json. Where there is none a person looks for it and writes it down with a `note`; until then the
//     review fails. Needs `cargo` and `tar`: Cargo says which crates of a lock file are in the program.
//   node dev/licences/parts.mjs collect --plan <plan.json> --out <dir>
//     Downloads the archives of a plan (`image-sources.mjs plan-sources --components`) and checks them.
//
// Both use the network. Exit 0: ok. Exit 1: findings, or a failed download. Exit 2: bad usage.
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync, inflateRawSync } from 'node:zlib';

import { classifyToken } from './image-sources.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const thread = join(here, '..', '..', 'images', 'thread');
const cfg = JSON.parse(readFileSync(join(here, 'images.json'), 'utf8'));
// Permissive names that Debian's copyright files do not use, so images.json does not have them.
const ALSO_PERMISSIVE = ['0BSD', 'CDLA-Permissive', 'bzip2', 'BlueOak'];
const MPL = 'MPL-2.0';
const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex');
const byName = (a, b) => (`${a.name} ${a.version}` < `${b.name} ${b.version}` ? -1 : 1);

// ---- what a program is made of -------------------------------------------------------------------

const goEscape = (path) => path.replace(/[A-Z]/g, (c) => `!${c.toLowerCase()}`);

export function goModules(text) {
  const found = new Map();
  const replaced = new Map();
  let block = null;
  for (const raw of text.split('\n')) {
    let line = raw.replace(/\/\/.*$/, '').trim();
    if (block && line === ')') { block = null; continue; }
    const start = /^(require|replace|exclude|retract|tool|ignore)\s+(.*)$/.exec(line);
    if (!block && start) {
      if (start[2] === '(') { block = start[1]; continue; }
      line = start[2];
    } else if (!block) continue;
    const kind = block ?? start[1];
    if (kind === 'require') {
      const m = /^(\S+)\s+(v\S+)$/.exec(line);
      if (m) found.set(m[1], m[2]);
    } else if (kind === 'replace') {
      const m = /^(\S+)(?:\s+v\S+)?\s+=>\s+(\S+)(?:\s+(v\S+))?$/.exec(line);
      if (m) replaced.set(m[1], m[3] ? [m[2], m[3]] : null); // null: a directory of the project itself
    }
  }
  return [...found]
    .map(([name, version]) => (replaced.has(name) ? replaced.get(name) : [name, version]))
    .filter(Boolean)
    .map(([name, version]) => ({ kind: 'go', name, version, url: `https://proxy.golang.org/${goEscape(name)}/@v/${goEscape(version)}.zip` }))
    .sort(byName);
}

// Everything the packages `roots` of a Cargo.lock need, on every platform and also for tests: `cargoTree` says which of
// them are in the program.
export function cargoParts(text, roots) {
  const packages = text.split('[[package]]').slice(1).map((block) => {
    const get = (key) => new RegExp(`^${key} = "(.*)"$`, 'm').exec(block)?.[1];
    const needs = [...(/^dependencies = \[([\s\S]*?)\]/m.exec(block)?.[1] ?? '').matchAll(/"([^"]+)"/g)].map((m) => m[1].split(' '));
    return { name: get('name'), version: get('version'), source: get('source'), needs };
  });
  const todo = roots.map((root) => {
    const found = packages.find((p) => p.name === root);
    if (!found) throw new Error(`the lock file has no package ${root}`);
    return found;
  });
  const seen = new Set();
  while (todo.length > 0) {
    const p = todo.pop();
    if (seen.has(p)) continue;
    seen.add(p);
    for (const [name, version] of p.needs) todo.push(...packages.filter((q) => q.name === name && (!version || q.version === version)));
  }
  return [...seen].filter((p) => p.source).map((p) => {
    const git = /^git\+https:\/\/github\.com\/([^?#]+?)(?:\.git)?(?:\?[^#]*)?#([0-9a-f]+)$/.exec(p.source);
    const url = git ? `https://codeload.github.com/${git[1]}/tar.gz/${git[2]}` : `https://static.crates.io/crates/${p.name}/${p.name}-${p.version}.crate`;
    return { kind: 'cargo', name: p.name, version: p.version, url, ...(git ? { git: `github.com/${git[1]}` } : {}) };
  }).sort(byName);
}

// The packages in the output of `cargo tree --prefix none -f '{p}'`: not those of the project itself, and no macros,
// which only run while the program is built.
export function cargoTree(text) {
  const found = new Set();
  for (const line of text.split('\n')) {
    const m = /^(\S+) v(\S+)(?: \(([^)]*)\))?/.exec(line);
    if (m && !line.includes('(proc-macro)') && !m[3]?.startsWith('/')) found.add(`${m[1]} ${m[2]}`);
  }
  return found;
}

const npmPart = (name, version) => ({ kind: 'npm', name, version, url: `https://registry.npmjs.org/${name}/-/${name.split('/').pop()}-${version}.tgz` });

// pnpm's bundle has a comment before each file with the package it is from: .../links/<@scope or @>/<name>/<version>/...
export function pnpmParts(bundle) {
  const found = new Map();
  for (const m of bundle.matchAll(/^\/\/ \S*\/links\/(@[^/]*)\/([^/]+)\/([^/]+)\/[0-9a-f]+\/node_modules\//gm)) {
    const p = npmPart(m[1] === '@' ? m[2] : `${m[1]}/${m[2]}`, m[3]);
    found.set(`${p.name}@${p.version}`, p);
  }
  return [...found.values()].sort(byName);
}

// Everything the package `root` of a yarn.lock needs when it runs. The lock file has the packages for tests too, so
// `manifestOf` reads the package.json of each package of the project (`.` is the project's own).
export async function yarnParts(text, root, manifestOf) {
  const entries = new Map();
  for (const block of text.split('\n\n')) {
    const key = /^"?([^\n]+?)"?:\n/.exec(block)?.[1];
    const resolution = /^ {2}resolution: "(.*)"$/m.exec(block)?.[1];
    if (!key || !resolution) continue;
    const needs = [...(/^ {2}dependencies:\n((?: {4}.*\n?)*)/m.exec(block)?.[1] ?? '').matchAll(/^ {4}"?([^":]+)"?: "?([^"\n]+)"?$/gm)].map((m) => [m[1], m[2]]);
    for (const name of key.split(', ')) entries.set(name, { resolution, needs });
  }
  const { resolutions = {} } = await manifestOf('.');
  // A resolution of the project goes before what the package asks for, and may be a patch, whose name goes on in the file.
  const entryOf = (name, range) => {
    const key = `${name}@${resolutions[`${name}@${range}`] ?? resolutions[`${name}@${range.replace(/^npm:/, '')}`] ?? resolutions[name] ?? range}`;
    const found = entries.get(key) ?? entries.get([...entries.keys()].find((k) => k.startsWith(`${key}::`)));
    if (!found) throw new Error(`the lock file has no ${key}`);
    return found;
  };
  const first = [...entries].find(([k]) => k.startsWith(`${root}@workspace:`))?.[1];
  if (!first) throw new Error(`the lock file has no package ${root}`);
  const todo = [first];
  const seen = new Set();
  const found = new Map();
  while (todo.length > 0) {
    const entry = todo.pop();
    if (seen.has(entry)) continue;
    seen.add(entry);
    const dir = /@workspace:(.*)$/.exec(entry.resolution)?.[1];
    const manifest = dir ? await manifestOf(dir) : null;
    const runs = manifest && { ...manifest.dependencies, ...manifest.optionalDependencies };
    for (const [name, range] of entry.needs) if (!runs || name in runs) todo.push(entryOf(name, range));
    const m = /^((?:@[^/]+\/)?[^@]+)@(?:npm:([^:]+)|patch:.*::version=([^&]+))/.exec(entry.resolution);
    if (m) found.set(`${m[1]}@${m[2] ?? m[3]}`, npmPart(m[1], m[2] ?? m[3]));
  }
  return [...found.values()].sort(byName);
}

// ---- archives and the licence texts in them ------------------------------------------------------

// [name, data] of the files whose name passes `wanted`; enough of tar and zip for the archives of the registries.
function* tarFiles(bytes, wanted) {
  const tar = gunzipSync(bytes);
  const field = (at, start, length) => tar.toString('utf8', at + start, at + start + length).replace(/\0.*$/s, '');
  let long = null;
  for (let at = 0; at + 512 <= tar.length && tar[at] !== 0;) {
    const size = parseInt(field(at, 124, 12).trim() || '0', 8);
    const type = field(at, 156, 1);
    const data = tar.subarray(at + 512, at + 512 + size);
    const prefix = field(at, 257, 5) === 'ustar' ? field(at, 345, 155) : '';
    if (type === 'x') long = /\d+ path=(.*)\n/.exec(data.toString('utf8'))?.[1] ?? long;
    else if (type === 'L') long = data.toString('utf8').replace(/\0.*$/s, '');
    else {
      const name = long ?? (prefix ? `${prefix}/` : '') + field(at, 0, 100);
      long = null;
      if ((type === '0' || type === '') && wanted(name)) yield [name, data];
    }
    at += 512 + Math.ceil(size / 512) * 512;
  }
}
function* zipFiles(zip, wanted) {
  const end = zip.lastIndexOf(Buffer.from('PK\x05\x06', 'latin1'));
  let at = zip.readUInt32LE(end + 16);
  for (let left = zip.readUInt16LE(end + 10); left > 0; left--) {
    const [method, size, name, extra, comment, local] = [zip.readUInt16LE(at + 10), zip.readUInt32LE(at + 20), zip.readUInt16LE(at + 28), zip.readUInt16LE(at + 30), zip.readUInt16LE(at + 32), zip.readUInt32LE(at + 42)];
    const path = zip.toString('utf8', at + 46, at + 46 + name);
    if (wanted(path)) {
      const start = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28);
      const data = zip.subarray(start, start + size);
      yield [path, method === 0 ? data : inflateRawSync(data)];
    }
    at += 46 + name + extra + comment;
  }
}
const archiveFiles = (bytes, url, wanted) => [...(url.endsWith('.zip') ? zipFiles : tarFiles)(bytes, wanted)];

const LICENCE_FILE = /^(licen[sc]es?|copying|copyright|notice|unlicense)([-._][^/]*)?$/i;
const CODE = /\.(go|rs|js|ts|mjs|cjs|json|toml|html|py|sh|yml|yaml)$/i;
// The licence files at the top of an archive, or everywhere in it (`deep`: a crate that brings C code along). A zip of a
// Go module has `<module>@<version>/` as its top.
export function licenceTexts(bytes, url, top, deep = false) {
  const inTop = (name) => (top ? (name.startsWith(top) ? name.slice(top.length) : null) : name.replace(/^(\.\/)?[^/]+\//, ''));
  const wanted = (name) => { const f = deep ? inTop(name)?.split('/').pop() : inTop(name); return f != null && LICENCE_FILE.test(f) && !CODE.test(f); };
  return archiveFiles(bytes, url, wanted).sort((a, b) => (a[0] < b[0] ? -1 : 1)).map(([, data]) => data.toString('utf8'));
}

// Where a package says that it comes from, from its Cargo.toml and .cargo_vcs_info.json or its package.json. The commit
// of an npm package is not in it but in the registry. Null when it does not say, or when it is not on GitHub.
export function makersPlace(files, commit) {
  const vcs = JSON.parse(files['.cargo_vcs_info.json'] ?? '{}');
  const npm = files['Cargo.toml'] ? null : JSON.parse(files['package.json'] ?? '{}').repository;
  const address = npm ? (npm.url ?? npm) : /^repository = "(.*)"$/m.exec(files['Cargo.toml'] ?? '')?.[1];
  const repo = (/github\.com[/:]([\w.-]+\/[\w.-]+?)(?:\.git)?(?:[/#].*)?$/.exec(address ?? '') ?? /^(?:github:)?([\w.-]+\/[\w.-]+)$/.exec(address ?? ''))?.[1];
  const at = vcs.git?.sha1 ?? commit;
  return repo && at ? { repo, commit: at, dir: vcs.path_in_vcs ?? npm?.directory ?? '' } : null;
}

// The texts of an entry of parts-texts.json: a file (`url`), a part of a README (`heading`), or the standard text of a
// licence (`standard`) with the authors that the package names, when the maker has no text anywhere.
export async function reviewedTexts(entry, net) {
  return Promise.all(entry.from.map(async (f) => {
    const bytes = await net.bytes(f.url);
    if (sha256(bytes) !== f.sha256) throw new Error(`${f.url}: the checksum is ${sha256(bytes)}, the review has ${f.sha256}`);
    const text = bytes.toString('utf8');
    if (f.heading) {
      const lines = text.split('\n');
      const level = (line) => /^(#+) /.exec(line)?.[1].length ?? 99;
      const start = lines.findIndex((l) => level(l) < 99 && l.includes(f.heading));
      if (start < 0) throw new Error(`${f.url} has no heading ${f.heading}`);
      const end = lines.findIndex((l, i) => i > start && level(l) <= level(lines[start]));
      return `${lines.slice(start, end < 0 ? undefined : end).join('\n')}\n`;
    }
    if (!f.standard) return text;
    return `The maker gives no text of the licence. This is the standard text of ${f.standard}. Authors: ${f.authors}\n\n${text.replace(/<year>,? (<copyright holders>|<owner>)/g, f.authors)}`;
  }));
}

// One file per program. `parts` have `texts`, and a `note` where these are not from the package.
export function textsFile(component, parts) {
  const texts = new Map();
  const number = (text) => {
    const same = text.replace(/\s+/g, ' ').trim();
    if (!texts.has(same)) texts.set(same, { n: texts.size + 1, text: text.replace(/\r\n?/g, '\n').replace(/[ \t]+$/gm, '').replace(/^\n+|\n+$/g, '') });
    return `text ${texts.get(same).n}`;
  };
  // What follows the terms of the Apache licence has the name of each project in it; the terms are the same.
  const pieces = (text) => text.split(/(?<=END OF TERMS AND CONDITIONS)[ \t]*\r?\n/).filter((t) => t.trim());
  const lines = parts.map((p) => {
    const numbers = [...new Set(p.texts.flatMap(pieces).map(number))];
    if (numbers.length === 0) throw new Error(`${p.name} ${p.version} has no licence text`);
    return `${p.name} ${p.version}, ${p.licence}: ${numbers.join(', ')}${p.note ? ` (${p.note})` : ''}`;
  });
  return [
    `The parts inside ${component.name}, and their licences`,
    '',
    `Reviewed for: ${Object.entries(component.partsReviewed).map(([k, v]) => `${k} ${v}`).join(', ')}`,
    'Written by dev/licences/parts.mjs from what the makers say that the program is built from. The list can',
    'name a part that this build leaves out.',
    '',
    ...lines,
    ...[...texts.values()].flatMap(({ n, text }) => ['', `======== text ${n} ========`, '', text]),
    '',
  ].join('\n');
}

// ---- licences ------------------------------------------------------------------------------------

// True when every AND part of an SPDX expression has a choice that is permissive or one of `accepted`.
export function isFree(expression, accepted = []) {
  const flat = expression.replace(/\(([^()]*)\)/g, (_, inner) => inner.replace(/ AND /g, ' & ').replace(/ OR /g, '|'));
  return flat !== '' && flat.split(/ AND /).every((part) => part.split(/ OR |\|/).some((choice) => choice.split(' & ').every((one) => {
    const token = one.trim();
    return accepted.includes(token.replace(/\+$/, '')) || ALSO_PERMISSIVE.some((p) => token.startsWith(p)) || classifyToken(token, cfg) === 'permissive';
  })));
}

// ---- review --------------------------------------------------------------------------------------

const same = (a, b) => a.name === b.name && a.version === b.version;
const label = (p) => `${p.name} ${p.version} (${p.licence}) in ${p.in.join(', ')}`;

async function partsOf(component, versions, cleared, net) {
  const found = [];
  const all = new Map();
  for (const from of component.partsFrom ?? []) {
    let version = versions[from.versionKey];
    // The version of a program that comes inside another one's package (runc with containerd).
    if (from.versionUrl) version = (await net.text(from.versionUrl.replaceAll('{version}', version))).trim().replace(/^v/, '');
    // Rust 1.N.x comes with Cargo 0.(N+1).0.
    const cargo = `0.${Number(version.split('.')[1]) + 1}.0`;
    const url = from.url.replaceAll('{version}', version).replaceAll('{cargo}', cargo);
    // `file`: the list is inside an archive.
    const text = from.file ? archiveFiles(await net.bytes(url), url, (name) => name.endsWith(`/${from.file}`))[0][1].toString('utf8') : await net.text(url);
    const manifestOf = async (dir) => JSON.parse(await net.text(new URL(join(dir, 'package.json'), url).href));
    const read = { go: goModules, cargo: () => cargoParts(text, from.roots), yarn: () => yarnParts(text, from.roots[0], manifestOf), pnpm: pnpmParts };
    let parts = await read[from.kind](text);
    if (from.source) {
      const inIt = await net.crates(from.source.url.replaceAll('{version}', version), from.source.manifest, from.roots);
      const listed = new Set(parts.map((p) => `${p.name} ${p.version}`));
      for (const c of inIt) if (!listed.has(c)) throw new Error(`${from.in}: Cargo names ${c}, the lock file does not`);
      parts = parts.filter((p) => inIt.has(`${p.name} ${p.version}`));
    }
    const licences = await Promise.all(parts.map((p) => net.licence(p.kind, p.name, p.version)));
    for (const [i, p] of parts.entries()) {
      const reason = cleared.find((c) => (c.match === p.name || c.match === p.git) && c.in.includes(from.in));
      all.set(`${p.name} ${p.version}`, { ...p, licence: reason?.licence ?? licences[i] });
      if (isFree(licences[i]) || reason) continue;
      const known = found.find((f) => same(f, p));
      if (known) known.in.push(from.in);
      else found.push({ name: p.name, version: p.version, licence: licences[i], in: [from.in], url: p.url });
    }
  }
  // The library of the language, and of C where it is built in: no lock file names them.
  for (const p of component.partsAlso ?? []) all.set(`${p.name} ${p.version}`, p);
  return { found: found.sort(byName), all: [...all.values()].sort(byName) };
}

// `list` is parts-texts.json, `current(id)` the committed file with the licence texts of a component.
export async function review(doc, versions, net, { write = false, list = [], current } = {}) {
  const problems = [];
  const texts = new Map();
  const used = new Map(); // the entries of the list that are still needed, by their addresses
  const use = (part, { from, note }) => {
    const key = JSON.stringify([from, note]);
    if (!used.has(key)) used.set(key, { parts: new Set(), from, ...(note ? { note } : {}) });
    used.get(key).parts.add(part);
  };
  const textsOf = async (p, id) => {
    const { texts: own, place } = p.url ? await net.own(p) : { texts: [], place: null };
    if (own.some((t) => t.trim())) return { ...p, texts: own };
    const me = `${p.name} ${p.version}`;
    const other = list.find((e) => e.note && e.parts.some((x) => x.startsWith(`${p.name} `)));
    let entry = list.find((e) => e.parts.includes(me));
    if (!entry && !other && write && place) {
      const from = await net.atMaker(place);
      if (from.length > 0) entry = { from };
    }
    if (entry) {
      use(me, entry);
      return { ...p, texts: await reviewedTexts(entry, net), note: entry.note };
    }
    if (other) for (const x of other.parts) use(x, other); // what a person wrote stays until it is replaced
    const before = other ? ` The list has one for ${other.parts.filter((x) => x.startsWith(`${p.name} `)).map((x) => x.split(' ')[1]).join(', ')}: ${other.note}.` : '';
    problems.push(`${id}: no licence text: ${me} (${p.licence}), ${place ? `github.com/${place.repo} at ${place.commit}` : (p.url ?? 'no address')}. Put one into dev/licences/parts-texts.json.${before}`);
    return null;
  };
  for (const c of doc.components) {
    const reviewed = c.partsReviewed ?? {};
    const moved = [c.versionKey, ...(c.alsoKeys ?? [])].filter((k) => reviewed[k] !== versions[k]);
    const old = moved.map((k) => `${c.id}: ${k} is ${versions[k]}, reviewed for ${reviewed[k] ?? 'no version'}`);
    const byHand = (c.parts ?? []).filter((p) => p.byHand);
    const { found: named, all } = await partsOf(c, versions, doc.partsCleared ?? [], net);
    const found = named.filter((f) => !byHand.some((p) => same(p, f)));
    const listed = (c.parts ?? []).filter((p) => !p.byHand);
    const missing = found.filter((f) => !listed.some((p) => same(p, f) && p.licence === f.licence && p.in.join() === f.in.join()));
    const gone = listed.filter((p) => !found.some((f) => same(p, f)));
    const undecided = missing.filter((p) => !isFree(p.licence, [MPL]));
    for (const p of undecided) problems.push(`${c.id}: not listed: ${label(p)}: its licence needs a decision, see images/thread/README.md`);
    if (write && undecided.length === 0) {
      const parts = [];
      for (const f of found) {
        const known = listed.find((p) => same(p, f) && p.url === f.url);
        parts.push({ ...f, sha256: known?.sha256 ?? sha256(await net.bytes(f.url)), text: 'licences/MPL-2.0.txt' });
      }
      if (parts.length > 0 || c.parts) c.parts = [...parts, ...byHand].sort(byName);
    } else {
      for (const p of missing.filter((x) => !undecided.includes(x))) problems.push(`${c.id}: not listed: ${label(p)}`);
      for (const p of gone) problems.push(`${c.id}: listed, but no longer in it: ${label(p)}`);
    }
    if (all.length > 0 && !c.partsTexts) {
      const withTexts = await Promise.all(all.map((p) => textsOf(p, c.id)));
      if (withTexts.every(Boolean)) {
        const text = textsFile({ ...c, partsReviewed: Object.fromEntries([c.versionKey, ...(c.alsoKeys ?? [])].map((k) => [k, versions[k]])) }, withTexts);
        if (write) texts.set(c.id, text);
        else if (current && current(c.id) !== text) problems.push(`${c.id}: PARTS.txt is not the current one: review --write`);
      }
    }
    if (old.length === 0) continue;
    if (byHand.length > 0 || !c.partsFrom) problems.push(`${old.join('; ')}: look at it by hand and set partsReviewed (${c.partsNote ?? byHand.map((p) => p.name).join(', ')})`);
    else if (write && undecided.length === 0) for (const k of moved) c.partsReviewed = { ...c.partsReviewed, [k]: versions[k] };
    else problems.push(...old);
  }
  const entries = [...used.values()].map((e) => ({ ...e, parts: [...e.parts].sort() })).sort((a, b) => (a.parts[0] < b.parts[0] ? -1 : 1));
  return { problems, texts, list: entries };
}

// ---- collect -------------------------------------------------------------------------------------

export async function collect(plan, out, net) {
  for (const f of plan.files ?? []) {
    const bytes = await net.bytes(f.url);
    if (sha256(bytes) !== f.sha256) throw new Error(`${f.url}: the checksum is ${sha256(bytes)}, the review has ${f.sha256}`);
    mkdirSync(dirname(join(out, f.file)), { recursive: true });
    writeFileSync(join(out, f.file), bytes);
  }
  return (plan.files ?? []).length;
}

// ---- the network ---------------------------------------------------------------------------------

async function get(url) {
  for (let attempt = 1; ; attempt++) {
    try {
      const r = await fetch(url);
      if (r.ok || r.status === 404) return r;
      throw new Error(`HTTP ${r.status}`);
    } catch (error) {
      if (attempt === 5) throw new Error(`${url}: ${error.message}`);
      await new Promise((done) => setTimeout(done, attempt * 1000));
    }
  }
}
async function must(url) {
  const r = await get(url);
  if (!r.ok) throw new Error(`${url}: HTTP ${r.status}`);
  return r;
}

// At most 20 requests at a time.
let running = 0;
const waiting = [];
async function limited(work) {
  if (running >= 20) await new Promise((go) => waiting.push(go));
  running++;
  try {
    return await work();
  } finally {
    running--;
    waiting.shift()?.();
  }
}

const licences = new Map();
async function licence(kind, name, version) {
  const key = `${kind}/packages/${encodeURIComponent(name)}/versions/${encodeURIComponent(version)}`;
  if (!licences.has(key)) {
    licences.set(key, limited(async () => {
      const r = await get(`https://api.deps.dev/v3/systems/${key}`);
      return r.ok ? (await r.json()).licenses.map((l) => (l.includes(' OR ') ? `(${l})` : l)).join(' AND ') || 'unknown' : 'unknown';
    }));
  }
  return (await licences.get(key)).replace(/^\(([^()]*)\)$/, '$1');
}
// What the package itself has, and where its maker keeps it.
async function own(p) {
  const bytes = await network.bytes(p.url);
  const texts = licenceTexts(bytes, p.url, p.kind === 'go' ? `${p.name}@${p.version}/` : undefined, /-(sys|src)$/.test(p.name));
  if (texts.length > 0 || p.kind === 'go') return { texts, place: null };
  const files = Object.fromEntries(archiveFiles(bytes, p.url, (name) => /^[^/]+\/(Cargo\.toml|\.cargo_vcs_info\.json|package\.json)$/.test(name)).map(([name, data]) => [name.split('/')[1], data.toString('utf8')]));
  const commit = p.kind === 'npm' ? (await (await limited(() => must(`https://registry.npmjs.org/${p.name}/${p.version}`))).json()).gitHead : undefined;
  return { texts, place: makersPlace(files, commit) };
}

const NAMES = ['LICENSE', 'LICENSE.md', 'LICENSE.txt', 'LICENSE-MIT', 'LICENSE-APACHE', 'LICENSES/MIT.txt', 'LICENSES/Apache-2.0.txt', 'LICENCE', 'COPYING', 'NOTICE'];
const places = new Map();
// The licence files next to the package, or else at the top of the repository.
async function atMaker({ repo, commit, dir }) {
  const look = (at) => {
    if (!places.has(at)) {
      places.set(at, Promise.all(NAMES.map((name) => limited(async () => {
        const r = await get(`${at}/${name}`);
        return r.ok ? { url: `${at}/${name}`, sha256: sha256(Buffer.from(await r.arrayBuffer())) } : null;
      }))).then((all) => all.filter(Boolean)));
    }
    return places.get(at);
  };
  const top = `https://raw.githubusercontent.com/${repo}/${commit}`;
  const near = dir ? await look(`${top}/${dir}`) : [];
  return near.length > 0 ? near : look(top);
}

// The crates in a program on Linux, from its source: with all features, so this can name too many but not too few.
// Cargo runs in an empty directory, where no configuration of the project counts, and builds nothing.
async function crates(url, manifest, roots) {
  const dir = mkdtempSync(join(tmpdir(), 'parts-'));
  try {
    for (const d of ['source', 'empty']) mkdirSync(join(dir, d));
    execFileSync('tar', ['-xz', '-C', join(dir, 'source'), '--strip-components=1'], { input: await network.bytes(url) });
    copyFileSync(join(here, '..', '..', 'rust-toolchain.toml'), join(dir, 'empty', 'rust-toolchain.toml'));
    const found = new Set();
    for (const target of ['x86_64-unknown-linux-gnu', 'x86_64-unknown-linux-musl', 'aarch64-unknown-linux-gnu', 'aarch64-unknown-linux-musl']) {
      const args = ['tree', '--manifest-path', join(dir, 'source', manifest), ...roots.flatMap((r) => ['-p', r]), '--target', target, '--all-features', '-e', 'normal,no-proc-macro', '--prefix', 'none', '-f', '{p}'];
      for (const c of cargoTree(execFileSync('cargo', args, { cwd: join(dir, 'empty'), encoding: 'utf8', maxBuffer: 1e9, stdio: ['ignore', 'pipe', 'ignore'] }))) found.add(c);
    }
    return found;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const network = { licence, own, atMaker, crates, text: async (url) => (await must(url)).text(), bytes: (url) => limited(async () => Buffer.from(await (await must(url)).arrayBuffer())) };

export function readVersions(text) {
  const versions = {};
  let table = '';
  for (const raw of text.split('\n')) {
    const line = raw.trim();
    const t = /^\[([^\]]+)\]$/.exec(line);
    if (t) table = t[1];
    const k = /^([A-Za-z0-9_-]+)\s*=\s*"([^"]*)"/.exec(line);
    if (k) versions[`${table}.${k[1]}`] = k[2];
  }
  return versions;
}

// ---- entry point ---------------------------------------------------------------------------------

async function main([command, ...args]) {
  if (command === 'review' && args.every((a) => a === '--write') && args.length <= 1) {
    const path = join(thread, 'components.json');
    const doc = JSON.parse(readFileSync(path, 'utf8'));
    const file = (id) => join(thread, 'third-party', id, 'PARTS.txt');
    const listPath = join(here, 'parts-texts.json');
    const listDoc = JSON.parse(readFileSync(listPath, 'utf8'));
    const write = args.length === 1;
    const { problems, texts, list } = await review(doc, readVersions(readFileSync(join(thread, 'versions.toml'), 'utf8')), network, {
      write, list: listDoc.texts, current: (id) => (existsSync(file(id)) ? readFileSync(file(id), 'utf8') : null),
    });
    if (write) {
      writeFileSync(path, `${JSON.stringify(doc, null, 2)}\n`);
      writeFileSync(listPath, `${JSON.stringify({ ...listDoc, texts: list }, null, 2)}\n`);
    }
    for (const [id, text] of texts) writeFileSync(file(id), text);
    for (const p of problems) console.error(p);
    console.log(`parts: ${doc.components.reduce((n, c) => n + (c.parts?.length ?? 0), 0)} in ${doc.components.length} components, ${problems.length} to look at`);
    return problems.length > 0 ? 1 : 0;
  }
  const [planFlag, plan, outFlag, out] = args;
  if (command === 'collect' && args.length === 4 && planFlag === '--plan' && outFlag === '--out') {
    console.log(`parts: ${await collect(JSON.parse(readFileSync(plan, 'utf8')), out, network)} archives in ${join(out, 'parts')}`);
    return 0;
  }
  console.error('usage: parts.mjs review [--write] | parts.mjs collect --plan <plan.json> --out <dir>');
  return 2;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).then((code) => { process.exitCode = code; }, (error) => { console.error(`parts: ${error.message}`); process.exitCode = 1; });
}
