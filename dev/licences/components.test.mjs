// Tests for images/thread/components.json (OS1c-3 T4): every non-apt component of the thread image is
// listed with its licence, copyleft class, source reference and reviewed licence texts, and the list
// matches versions.toml both ways. Run: node --test 'dev/licences/*.test.mjs'
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { readVersions } from './parts.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const thread = join(here, '..', '..', 'images', 'thread');
const doc = JSON.parse(readFileSync(join(thread, 'components.json'), 'utf8'));
const components = doc.components;
const thirdParty = join(thread, 'third-party');
// The browsers layer's components (OS1c-4): installed only with the layer, their licence texts stay in third-party/.
const layer = (name) => JSON.parse(readFileSync(join(thread, 'layers', name, 'components.json'), 'utf8')).components;
const browsers = layer('browsers');
// Bun, OpenCode and cargo-binstall: installed only with the upstream layer.
const upstream = layer('upstream');

// Line based reader for versions.toml: dotted keys of every table, e.g. tools.gh.version, mise.go.
function versionKeys() {
  const keys = [];
  let table = '';
  for (const raw of readFileSync(join(thread, 'versions.toml'), 'utf8').split('\n')) {
    const line = raw.trim();
    if (!line || line.startsWith('#')) continue;
    const t = line.match(/^\[([^\]]+)\]$/);
    if (t) {
      table = t[1];
      continue;
    }
    const k = line.match(/^([A-Za-z0-9_.-]+)\s*=/);
    if (k) keys.push(`${table}.${k[1]}`);
  }
  return keys;
}

const keys = versionKeys();
const KINDS = new Set(['none', 'weak', 'strong', 'mixed', 'proprietary']);
const ciOnly = doc.ciOnly;
// Tables whose every key is a version; docker also carries package revisions and a key checksum.
const NOT_A_VERSION = new Set(['docker.release', 'docker.containerd_release', 'docker.gpg_sha256']);
const SECTIONS = ['mise.', 'docker.', 'rust.', 'corepack.', 'playwright.', 'agents.'];

function required() {
  const out = [];
  for (const k of keys) {
    const tool = k.match(/^tools\.([^.]+)\.version$/);
    if (tool) {
      if (!ciOnly.includes(tool[1])) out.push(k);
    } else if (SECTIONS.some((s) => k.startsWith(s)) && !NOT_A_VERSION.has(k)) {
      out.push(k);
    }
  }
  return out;
}

const covered = (c) => [c.versionKey, ...(c.alsoKeys ?? [])];
const isProprietary = (c) => c.copyleft === 'proprietary';

test('the file is a non-empty components array with unique ids and complete entries', () => {
  assert.ok(Array.isArray(components) && components.length > 15);
  assert.equal(new Set(components.map((c) => c.id)).size, components.length);
  for (const c of components) {
    for (const f of ['id', 'name', 'versionKey', 'licence', 'copyleft', 'upstream']) {
      assert.ok(typeof c[f] === 'string' && c[f], `${c.id}: ${f}`);
    }
    assert.ok(KINDS.has(c.copyleft), `${c.id}: copyleft ${c.copyleft}`);
    assert.match(c.upstream, /^https:\/\//, c.id);
  }
});

test('every installed versions.toml entry maps to a component', () => {
  const have = new Set(components.flatMap(covered));
  const missing = required().filter((k) => !have.has(k));
  assert.deepEqual(missing, []);
});

test('no component points at a missing versionKey', () => {
  const known = new Set(keys);
  for (const c of components) {
    for (const k of covered(c)) assert.ok(known.has(k), `${c.id}: ${k} is not in versions.toml`);
  }
});

test('CI-only scanners are listed explicitly and no provision.d script installs them', () => {
  assert.deepEqual([...ciOnly].sort(), ['gitleaks', 'grype', 'syft']);
  for (const t of ciOnly) assert.ok(keys.includes(`tools.${t}.version`), t);
  const dir = join(thread, 'provision.d');
  for (const f of readdirSync(dir).filter((n) => n.endsWith('.sh'))) {
    const text = readFileSync(join(dir, f), 'utf8');
    for (const t of ciOnly) assert.ok(!text.includes(`tools.${t}`), `${f} installs ${t}`);
  }
  for (const t of ciOnly) assert.ok(!components.some((c) => c.id === t || c.versionKey === `tools.${t}.version`), t);
});

test('every non-proprietary component has existing, non-empty licence files', () => {
  for (const c of components.filter((x) => !isProprietary(x))) {
    assert.ok(Array.isArray(c.licenceFiles) && c.licenceFiles.length > 0, `${c.id}: licenceFiles`);
    for (const f of c.licenceFiles) {
      assert.ok(!f.startsWith('/') && !f.includes('..'), `${c.id}: ${f}`);
      const p = join(thirdParty, f);
      assert.ok(existsSync(p), `${c.id}: ${f} is missing`);
      assert.ok(statSync(p).size > 100, `${c.id}: ${f} is empty`);
    }
  }
});

test('every licence file under third-party belongs to a component', () => {
  const all = [...components, ...browsers, ...upstream];
  const generated = components.filter((c) => !c.partsTexts).map((c) => `${c.id}/PARTS.txt`);
  const listed = new Set([...generated, ...all.flatMap((c) => c.licenceFiles ?? []), ...all.flatMap((c) => c.parts ?? []).flatMap((p) => [p.text, ...(p.alsoText ?? [])])]);
  for (const dirName of readdirSync(thirdParty)) {
    for (const f of readdirSync(join(thirdParty, dirName))) assert.ok(listed.has(`${dirName}/${f}`), `${dirName}/${f}`);
  }
});

test('every copyleft component that is not proprietary has a source template', () => {
  for (const c of components.filter((x) => x.copyleft !== 'none' && !isProprietary(x))) {
    assert.ok(typeof c.source === 'string' && c.source.startsWith('https://'), `${c.id}: source`);
    assert.ok(c.source.includes('{version}') || c.note, `${c.id}: source needs {version} or a note`);
  }
});

test('proprietary components are excluded from publication and carry no licence file', () => {
  const prop = components.filter(isProprietary);
  // Claude Code and its SDK are in layers/anthropic/components.json (OS7d-3b).
  assert.equal(prop.length, 0);
  for (const c of prop) {
    assert.equal(c.excludedFromPublication, true, c.id);
    assert.ok(!c.licenceFiles || c.licenceFiles.length === 0, c.id);
    assert.ok(/ADR-0114 D7/.test(c.note ?? '') && /OS1c-2/.test(c.note ?? ''), `${c.id}: note names ADR-0114 D7 and OS1c-2`);
  }
  for (const c of components.filter((x) => !isProprietary(x))) assert.ok(!c.excludedFromPublication, c.id);
});

test('Playwright browsers are components of the browsers layer, not of the base (OS1c-4)', () => {
  const byId = Object.fromEntries(browsers.map((c) => [c.id, c]));
  assert.equal(byId['playwright-ffmpeg'].copyleft, 'weak');
  assert.equal(byId['playwright-chromium'].copyleft, 'mixed');
  for (const id of ['playwright-chromium', 'playwright-ffmpeg']) {
    assert.ok(byId[id], id);
    assert.ok(!components.some((c) => c.id === id), `${id} is not in the base list`);
    assert.equal(byId[id].installedFragment, '50-browsers', id);
    assert.equal(byId[id].versionKey, 'playwright.version', id);
    assert.equal(byId[id].versionFrom, 'base', id);
    assert.ok(!byId[id].blocked, `${id} is no longer blocked`);
    assert.match(byId[id].note, /OS1c-4/, id);
    for (const f of byId[id].licenceFiles) assert.ok(statSync(join(thirdParty, f)).size > 100, f);
  }
  assert.ok(components.some((c) => c.id === 'playwright'), 'the playwright package stays in the base list');
});

test('the base has no component whose source we would have to pass on ourselves', () => {
  assert.deepEqual(components.filter((c) => c.copyleft !== 'none').map((c) => c.id), []);
  assert.deepEqual(Object.fromEntries(upstream.map((c) => [c.id, c.copyleft])), { opencode: 'weak', 'cargo-binstall': 'strong', bun: 'weak' });
});

// What is inside a program changes only with its version, and the pins have checksums. So this needs no network: a pin
// that moved has to go through the review again.
test('the parts inside every program were reviewed for the pinned versions', () => {
  const versions = readVersions(readFileSync(join(thread, 'versions.toml'), 'utf8'));
  const old = components.flatMap((c) => {
    const pinned = Object.fromEntries(covered(c).map((k) => [k, versions[k]]));
    return JSON.stringify(c.partsReviewed) === JSON.stringify(pinned) ? [] : [`${c.id}: pinned ${JSON.stringify(pinned)}, reviewed ${JSON.stringify(c.partsReviewed)}`];
  });
  assert.deepEqual(old, [], 'run: node dev/licences/parts.mjs review --write');
  for (const c of components) assert.ok(c.partsFrom || c.partsNote, `${c.id}: says how its parts were found`);
  // The licence texts of all parts: in a file that the review writes, or `partsTexts` says where they are.
  for (const c of components.filter((x) => !x.partsTexts)) {
    const text = readFileSync(join(thirdParty, c.id, 'PARTS.txt'), 'utf8');
    for (const k of covered(c)) assert.ok(text.includes(`${k} ${versions[k]}`), `${c.id}/PARTS.txt is not for ${k} ${versions[k]}: node dev/licences/parts.mjs review --write`);
    for (const p of c.parts ?? []) if (!p.byHand) assert.ok(text.includes(`\n${p.name} ${p.version}, `), `${c.id}/PARTS.txt: ${p.name}`);
  }
});

// Whoever passes a program on passes on the licence of every part: its text, and not only its name.
const partsFiles = components.filter((c) => !c.partsTexts).map((c) => [c.id, readFileSync(join(thirdParty, c.id, 'PARTS.txt'), 'utf8')]);
// The file has a title, what it was reviewed for, the list with one part in a line, and the texts.
const listedParts = (text) => text.split('\n\n')[2].split('\n');

test('every part inside every program has a licence text', () => {
  const without = partsFiles.flatMap(([id, text]) => {
    const numbers = new Set([...text.matchAll(/^======== text (\d+) ========$/gm)].map((m) => m[1]));
    assert.ok(numbers.size > 0, id);
    return listedParts(text)
      .filter((l) => {
        const texts = [...(/: ((?:text \d+(?:, )?)+)(?: \(.+\))?$/.exec(l)?.[1] ?? '').matchAll(/\d+/g)].map((m) => m[0]);
        return texts.length === 0 || texts.some((n) => !numbers.has(n));
      })
      .map((l) => `${id}: ${l}`);
  });
  assert.deepEqual(without, []);
});

test('the reviewed list of texts has an address and a checksum for each, and nothing that no program needs', () => {
  const { texts } = JSON.parse(readFileSync(join(here, 'parts-texts.json'), 'utf8'));
  for (const { parts, from } of texts) {
    assert.ok(from.length > 0, parts.join(', '));
    for (const f of from) {
      assert.match(f.url, /^https:\/\//, parts.join(', '));
      assert.match(f.sha256, /^[0-9a-f]{64}$/, f.url);
      assert.equal(Boolean(f.standard), Boolean(f.authors), `${f.url}: a standard text names the authors`);
    }
    for (const p of parts) assert.ok(partsFiles.some(([, text]) => text.includes(`\n${p}, `)), `${p} is in no program`);
  }
});

test('every part has a version, a licence text, and a source that is checked', () => {
  const parts = components.flatMap((c) => (c.parts ?? []).map((p) => ({ ...p, of: c.id })));
  assert.ok(parts.length > 40);
  for (const p of parts) {
    const name = `${p.of}: ${p.name}`;
    assert.ok(p.version && p.licence && p.in.length > 0, name);
    for (const f of [p.text, ...(p.alsoText ?? [])]) assert.ok(statSync(join(thirdParty, f)).size > 100, `${name}: ${f}`);
    // A package that is inside a program can be older than the image's own; the image's date may not have it any more.
    if (p.apt) assert.equal(`${p.apt} ${/^\d{8}T000000Z$/.test(p.snapshot)}`, `${p.name}=${p.version} true`, name);
    else assert.match(p.url, /^https:\/\//, name);
    assert.match(p.sha256, /^[0-9a-f]{64}$/, name);
    // The licence asks for its own text and that of the GPL.
    if (p.licence.startsWith('LGPL-3.0') && !p.licence.includes('MPL')) assert.deepEqual([p.text, ...p.alsoText], ['licences/LGPL-3.0.txt', 'licences/GPL-3.0.txt'], name);
  }
  for (const c of doc.partsCleared) assert.ok(c.match && c.in.length > 0 && c.reason, c.match);
});

test('every licence text is the one of the pinned version', () => {
  // A note that says so was the sign of a stand-in; the files are now those of the pinned versions.
  const standIn = /could not be read|not the verbatim|must be replaced|is the standard|copied from the|SPDX copy/i;
  assert.deepEqual([...components, ...upstream].filter((c) => standIn.test(c.note ?? '')).map((c) => c.id), []);
  // Bun's says which libraries it links; the stand-in did not.
  assert.match(readFileSync(join(thirdParty, 'bun', 'LICENSE'), 'utf8'), /JavaScriptCore/);
  // "Copyright 2025 OpenAI" is in the file of the project, not in the standard text of the licence.
  for (const id of ['codex', 'codex-sdk']) assert.match(readFileSync(join(thirdParty, id, 'LICENSE'), 'utf8'), /Copyright 2025 OpenAI/);
});
