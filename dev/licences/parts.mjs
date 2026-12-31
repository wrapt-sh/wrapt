#!/usr/bin/env node
// The parts inside the programs of the thread image that ask something of whoever passes them on (MPL, LGPL and the
// like), as images/thread/components.json names them: `parts` of a component, reviewed for the versions in
// `partsReviewed`. components.test.mjs fails when versions.toml has moved on. Zero dependencies, Node 24, ESM.
//
//   node dev/licences/parts.mjs review [--write]
//     Reads the lock file of every pinned program (`partsFrom`), looks up the licences at https://api.deps.dev and
//     compares. --write adds and removes parts under the MPL and records the version; read the diff. A part under
//     another licence that is not permissive needs a decision (images/thread/README.md).
//   node dev/licences/parts.mjs collect --plan <plan.json> --out <dir>
//     Downloads the archives of a plan (`image-sources.mjs plan-sources --components`) and checks them.
//
// Both use the network. Exit 0: ok. Exit 1: findings, or a failed download. Exit 2: bad usage.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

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
  for (const from of component.partsFrom ?? []) {
    let version = versions[from.versionKey];
    // The version of a program that comes inside another one's package (runc with containerd).
    if (from.versionUrl) version = (await net.text(from.versionUrl.replaceAll('{version}', version))).trim().replace(/^v/, '');
    // Rust 1.N.x comes with Cargo 0.(N+1).0.
    const cargo = `0.${Number(version.split('.')[1]) + 1}.0`;
    const text = await net.text(from.url.replaceAll('{version}', version).replaceAll('{cargo}', cargo));
    const parts = from.kind === 'go' ? goModules(text) : cargoParts(text, from.roots);
    const licences = await Promise.all(parts.map((p) => net.licence(p.kind, p.name, p.version)));
    for (const [i, p] of parts.entries()) {
      if (isFree(licences[i]) || cleared.some((c) => (c.match === p.name || c.match === p.git) && c.in.includes(from.in))) continue;
      const known = found.find((f) => same(f, p));
      if (known) known.in.push(from.in);
      else found.push({ name: p.name, version: p.version, licence: licences[i], in: [from.in], url: p.url });
    }
  }
  return found.sort(byName);
}

export async function review(doc, versions, net, { write = false } = {}) {
  const problems = [];
  for (const c of doc.components) {
    const reviewed = c.partsReviewed ?? {};
    const moved = [c.versionKey, ...(c.alsoKeys ?? [])].filter((k) => reviewed[k] !== versions[k]);
    const old = moved.map((k) => `${c.id}: ${k} is ${versions[k]}, reviewed for ${reviewed[k] ?? 'no version'}`);
    const byHand = (c.parts ?? []).filter((p) => p.byHand);
    const found = await partsOf(c, versions, doc.partsCleared ?? [], net);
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
    if (old.length === 0) continue;
    if (byHand.length > 0 || !c.partsFrom) problems.push(`${old.join('; ')}: look at it by hand and set partsReviewed (${c.partsNote ?? byHand.map((p) => p.name).join(', ')})`);
    else if (write && undecided.length === 0) for (const k of moved) c.partsReviewed = { ...c.partsReviewed, [k]: versions[k] };
    else problems.push(...old);
  }
  return { problems };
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

const licences = new Map();
let running = 0;
const waiting = [];
async function licence(kind, name, version) {
  const key = `${kind}/packages/${encodeURIComponent(name)}/versions/${encodeURIComponent(version)}`;
  if (!licences.has(key)) {
    licences.set(key, (async () => {
      if (running >= 20) await new Promise((go) => waiting.push(go));
      running++;
      try {
        const r = await get(`https://api.deps.dev/v3/systems/${key}`);
        return r.ok ? (await r.json()).licenses.map((l) => (l.includes(' OR ') ? `(${l})` : l)).join(' AND ') || 'unknown' : 'unknown';
      } finally {
        running--;
        waiting.shift()?.();
      }
    })());
  }
  return (await licences.get(key)).replace(/^\(([^()]*)\)$/, '$1');
}
const network = { licence, text: async (url) => (await must(url)).text(), bytes: async (url) => Buffer.from(await (await must(url)).arrayBuffer()) };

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
    const { problems } = await review(doc, readVersions(readFileSync(join(thread, 'versions.toml'), 'utf8')), network, { write: args.length === 1 });
    if (args.length === 1) writeFileSync(path, `${JSON.stringify(doc, null, 2)}\n`);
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
