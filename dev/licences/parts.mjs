#!/usr/bin/env node
// The parts inside the programs of the thread image that ask something of whoever passes them on (MPL, LGPL and the
// like), as images/thread/components.json names them: `parts` of a component, reviewed for the versions in
// `partsReviewed`. components.test.mjs fails when versions.toml has moved on. Zero dependencies, Node 24, ESM.
//
//   node dev/licences/parts.mjs review [--write]
//     Reads the lock file of every pinned program (`partsFrom`), looks up the licences at https://api.deps.dev and
//     compares. --write adds and removes parts under the MPL and records the version; read the diff. A part under
//     another licence that is not permissive needs a decision (images/thread/README.md). It also writes the licence
//     texts of all parts of a program whose version moved to images/thread/third-party/<component>/PARTS.txt.
//   node dev/licences/parts.mjs collect --plan <plan.json> --out <dir>
//     Downloads the archives of a plan (`image-sources.mjs plan-sources --components`) and checks them.
//
// Both use the network. Exit 0: ok. Exit 1: findings, or a failed download. Exit 2: bad usage.
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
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

// Everything the packages `roots` of a Cargo.lock need. The file has every platform and the packages' tests in it, so
// this can name more than the program contains; `partsCleared` is for that.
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

// Everything the package `root` of a yarn.lock needs. The file does not say which packages are only for its tests.
export function yarnParts(text, root) {
  const entries = new Map();
  for (const block of text.split('\n\n')) {
    const key = /^"?([^\n]+?)"?:\n/.exec(block)?.[1];
    const resolution = /^ {2}resolution: "(.*)"$/m.exec(block)?.[1];
    if (!key || !resolution) continue;
    const needs = [...(/^ {2}dependencies:\n((?: {4}.*\n?)*)/m.exec(block)?.[1] ?? '').matchAll(/^ {4}"?([^":]+)"?: "?([^"\n]+)"?$/gm)].map((m) => `${m[1]}@${m[2]}`);
    for (const name of key.split(', ')) entries.set(name, { resolution, needs });
  }
  const todo = [[...entries.keys()].find((k) => k.startsWith(`${root}@workspace:`))];
  if (!todo[0]) throw new Error(`the lock file has no package ${root}`);
  const seen = new Set();
  const found = new Map();
  while (todo.length > 0) {
    const entry = entries.get(todo.pop());
    if (!entry || seen.has(entry)) continue;
    seen.add(entry);
    todo.push(...entry.needs);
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
// The licence files at the top of an archive. A zip of a Go module has `<module>@<version>/` as its top.
export function licenceTexts(bytes, url, top) {
  const inTop = (name) => (top ? (name.startsWith(top) ? name.slice(top.length) : null) : name.replace(/^(\.\/)?[^/]+\//, ''));
  const wanted = (name) => { const f = inTop(name); return f !== null && LICENCE_FILE.test(f) && !CODE.test(f); };
  return archiveFiles(bytes, url, wanted).sort((a, b) => (a[0] < b[0] ? -1 : 1)).map(([, data]) => data.toString('utf8'));
}

// One file per program. `parts` have `texts`.
export function textsFile(component, parts) {
  const texts = new Map();
  const number = (text) => {
    const same = text.replace(/\s+/g, ' ').trim();
    if (!texts.has(same)) texts.set(same, { n: texts.size + 1, text: text.replace(/\r\n?/g, '\n').replace(/[ \t]+$/gm, '').replace(/^\n+|\n+$/g, '') });
    return `text ${texts.get(same).n}`;
  };
  // What follows the terms of the Apache licence has the name of each project in it; the terms are the same.
  const pieces = (text) => text.split(/(?<=END OF TERMS AND CONDITIONS)[ \t]*\r?\n/).filter((t) => t.trim());
  const lines = parts.map((p) => `${p.name} ${p.version}, ${p.licence}: ${p.texts.length > 0 ? [...new Set(p.texts.flatMap(pieces).map(number))].join(', ') : `no text of its own, ${p.url}`}`);
  return [
    `The parts inside ${component.name}, and their licences`,
    '',
    `Reviewed for: ${Object.entries(component.partsReviewed).map(([k, v]) => `${k} ${v}`).join(', ')}`,
    'Written by dev/licences/parts.mjs from the lock files of the program. They can also name a part',
    'that is only in its tests or only on another system.',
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
    const read = { go: goModules, cargo: () => cargoParts(text, from.roots), yarn: () => yarnParts(text, from.roots[0]), pnpm: pnpmParts };
    const parts = read[from.kind](text);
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
  return { found: found.sort(byName), all: [...all.values()].sort(byName) };
}

// `hasTexts(id)`: whether the file with the licence texts of a component is there.
export async function review(doc, versions, net, { write = false, hasTexts = () => true } = {}) {
  const problems = [];
  const texts = new Map();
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
    if (write && all.length > 0 && !c.partsTexts && (moved.length > 0 || !hasTexts(c.id))) {
      const withTexts = await Promise.all(all.map(async (p) => ({ ...p, texts: licenceTexts(await net.bytes(p.url), p.url, p.kind === 'go' ? `${p.name}@${p.version}/` : undefined) })));
      texts.set(c.id, textsFile({ ...c, partsReviewed: Object.fromEntries([c.versionKey, ...(c.alsoKeys ?? [])].map((k) => [k, versions[k]])) }, withTexts));
    }
    if (old.length === 0) continue;
    if (byHand.length > 0 || !c.partsFrom) problems.push(`${old.join('; ')}: look at it by hand and set partsReviewed (${c.partsNote ?? byHand.map((p) => p.name).join(', ')})`);
    else if (write && undecided.length === 0) for (const k of moved) c.partsReviewed = { ...c.partsReviewed, [k]: versions[k] };
    else problems.push(...old);
  }
  return { problems, texts };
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
const network = { licence, text: async (url) => (await must(url)).text(), bytes: (url) => limited(async () => Buffer.from(await (await must(url)).arrayBuffer())) };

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
    const { problems, texts } = await review(doc, readVersions(readFileSync(join(thread, 'versions.toml'), 'utf8')), network, { write: args.length === 1, hasTexts: (id) => existsSync(file(id)) });
    if (args.length === 1) writeFileSync(path, `${JSON.stringify(doc, null, 2)}\n`);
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
