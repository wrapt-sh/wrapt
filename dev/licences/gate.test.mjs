// Unit tests for the third-party licence gate (OS1d). Run: node --test dev/licences/
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { checkEntries, evaluateExpression, parseInput, validateAllowlist } from './gate.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const fixture = (name) => readFileSync(join(here, 'fixtures', name), 'utf8');

const allowlist = (overrides = {}) => ({
  allowed: {
    js: ['MIT', 'Apache-2.0', 'ISC'],
    go: ['MIT', 'Apache-2.0'],
    pip: ['MIT', 'Apache-2.0', 'BSD-3-Clause'],
    'npm-lock': ['MIT', 'Apache-2.0', 'ISC'],
  },
  aliases: {
    pip: { 'MIT License': 'MIT', 'Apache Software License': 'Apache-2.0', 'BSD License': 'BSD-3-Clause' },
  },
  exceptions: [],
  ...overrides,
});

const run = (ecosystem, name, version, licence) => ({ ecosystem, name, version, licence });

test('an allowed single id passes', () => {
  const { findings } = checkEntries([run('js', 'a', '1.0.0', 'MIT')], allowlist());
  assert.deepEqual(findings, []);
});

test('OR passes when one branch is allowed', () => {
  assert.equal(evaluateExpression('(MIT OR GPL-3.0-only)', new Set(['MIT'])), true);
  assert.equal(evaluateExpression('GPL-3.0-only OR MIT', new Set(['MIT'])), true);
});

test('AND fails when one branch is not allowed', () => {
  assert.equal(evaluateExpression('MIT AND GPL-3.0-only', new Set(['MIT'])), false);
  assert.equal(evaluateExpression('MIT AND (ISC OR GPL-3.0-only)', new Set(['MIT', 'ISC'])), true);
});

test('AND binds tighter than OR', () => {
  assert.equal(evaluateExpression('GPL-3.0-only AND MIT OR ISC', new Set(['MIT', 'ISC'])), true);
  assert.equal(evaluateExpression('GPL-3.0-only AND MIT OR GPL-2.0-only', new Set(['MIT'])), false);
});

test('WITH exception suffix is ignored for matching the base id', () => {
  assert.equal(evaluateExpression('Apache-2.0 WITH LLVM-exception', new Set(['Apache-2.0'])), true);
});

test('UNKNOWN, empty, missing and unlisted fail', () => {
  const entries = [
    run('js', 'u', '1.0.0', 'UNKNOWN'),
    run('js', 'e', '1.0.0', ''),
    run('js', 'm', '1.0.0', undefined),
    run('js', 'x', '1.0.0', 'WTFPL'),
    run('js', 'p', '1.0.0', 'MIT AND'),
  ];
  const { findings } = checkEntries(entries, allowlist());
  assert.equal(findings.length, 5);
});

test('a GPL-3.0 fixture fails through the CLI', () => {
  const result = cli('pnpm', 'pnpm-gpl.json');
  assert.equal(result.status, 1);
  assert.match(result.stdout, /copyleft-example/);
});

test('an exception by name passes the entry and is not unused', () => {
  const list = allowlist({
    exceptions: [{ ecosystem: 'js', name: 'caniuse-lite', licence: 'CC-BY-4.0', reason: 'data only' }],
  });
  const { findings, warnings } = checkEntries([run('js', 'caniuse-lite', '1.0.1', 'CC-BY-4.0')], list);
  assert.deepEqual(findings, []);
  assert.deepEqual(warnings, []);
});

test('an exception with a version does not apply to another version', () => {
  const list = allowlist({
    exceptions: [
      { ecosystem: 'go', name: 'm', version: 'v1.0.0', licence: 'GPL-3.0-only', reason: 'reviewed' },
    ],
  });
  const ok = checkEntries([run('go', 'm', 'v1.0.0', 'GPL-3.0-only')], list);
  assert.deepEqual(ok.findings, []);
  const bad = checkEntries([run('go', 'm', 'v1.0.1', 'GPL-3.0-only')], list);
  assert.equal(bad.findings.length, 1);
  assert.equal(bad.warnings.length, 1);
});

test('an exception does not apply when the seen licence differs', () => {
  const list = allowlist({
    exceptions: [{ ecosystem: 'js', name: 'p', licence: 'CC-BY-4.0', reason: 'reviewed' }],
  });
  const { findings } = checkEntries([run('js', 'p', '1.0.0', 'GPL-3.0-only')], list);
  assert.equal(findings.length, 1);
});

test('an exception that matched nothing is a warning, not a finding', () => {
  const list = allowlist({
    exceptions: [{ ecosystem: 'js', name: 'gone', licence: 'X', reason: 'reviewed' }],
  });
  const { findings, warnings } = checkEntries([run('js', 'a', '1.0.0', 'MIT')], list);
  assert.deepEqual(findings, []);
  assert.match(warnings[0], /unused exception/);
});

test('an exception without a reason is a config error', () => {
  const list = allowlist({ exceptions: [{ ecosystem: 'js', name: 'p', licence: 'X' }] });
  assert.throws(() => validateAllowlist(list), /reason/);
});

test('an unknown ecosystem in an exception is a config error', () => {
  const list = allowlist({ exceptions: [{ ecosystem: 'ruby', name: 'p', reason: 'r' }] });
  assert.throws(() => validateAllowlist(list), /ecosystem/);
});

test('the CLI exits 2 on a config error', () => {
  const result = cli('pnpm', 'pnpm.json', ['--allowlist', join(here, 'fixtures', 'bad-allowlist.json')]);
  assert.equal(result.status, 2);
  assert.match(result.stderr, /reason/);
});

test('pnpm format: one entry per version, licence from the value', () => {
  const entries = parseInput('pnpm', fixture('pnpm.json'));
  assert.equal(entries.length, 4);
  assert.deepEqual(entries[0], run('js', 'left-pad-example', '1.0.0', 'MIT'));
  const { findings } = checkEntries(entries, allowlist());
  assert.deepEqual(findings, []);
});

test('go format: CSV of module,version,licence', () => {
  const entries = parseInput('go', fixture('go.csv'));
  assert.deepEqual(entries[0], run('go', 'example.test/mod-a', 'v1.2.3', 'MIT'));
  assert.equal(entries.length, 3);
  const { findings } = checkEntries(entries, allowlist());
  assert.equal(findings.length, 1);
  assert.match(findings[0], /mod-c/);
});

test('pip format: aliases map trove names, ; joins are AND', () => {
  const entries = parseInput('pip', fixture('pip.json'));
  assert.equal(entries.length, 4);
  const { findings } = checkEntries(entries, allowlist());
  assert.equal(findings.length, 1);
  assert.match(findings[0], /pkg-c/);
  const strict = allowlist();
  strict.allowed.pip = ['MIT', 'Apache-2.0'];
  assert.equal(checkEntries(entries, strict).findings.length, 2);
});

test('pip exception matches name and the full licence string', () => {
  const seen = 'Artistic License; GNU General Public License (GPL)';
  const list = allowlist({
    exceptions: [{ ecosystem: 'pip', name: 'text-unidecode', licence: seen, reason: 'Artistic' }],
  });
  const { findings } = checkEntries([run('pip', 'text-unidecode', '1.3', seen)], list);
  assert.deepEqual(findings, []);
});

test('npm-lock format: skips root and dev entries, name after the last node_modules/', () => {
  const entries = parseInput('npm-lock', fixture('package-lock.json'));
  assert.deepEqual(
    entries.map((e) => e.name),
    ['aaa', '@scope/bbb', 'ccc', 'nolicence'],
  );
  const { findings } = checkEntries(entries, allowlist());
  assert.equal(findings.length, 1);
  assert.match(findings[0], /nolicence/);
});

test('report-only exits 0 with findings; strict exits 1', () => {
  const strict = cli('go', 'go.csv');
  assert.equal(strict.status, 1);
  const report = cli('go', 'go.csv', ['--report-only']);
  assert.equal(report.status, 0);
  assert.match(report.stdout, /mod-c/);
});

test('the real allow-list is valid', () => {
  const list = JSON.parse(readFileSync(join(here, 'allowlist.json'), 'utf8'));
  validateAllowlist(list);
});

function cli(format, file, extra = []) {
  const args = [join(here, 'gate.mjs'), format, join(here, 'fixtures', file), ...extra];
  if (!extra.includes('--allowlist')) {
    args.push('--allowlist', join(here, 'fixtures', 'test-allowlist.json'));
  }
  return spawnSync(process.execPath, args, { encoding: 'utf8' });
}

test('SPDX ids compare case-insensitively (pnpm reports "apache-2.0")', () => {
  const { findings } = checkEntries([run('js', '@pierre/diffs', '1.5.2', 'apache-2.0')], allowlist());
  assert.deepEqual(findings, []);
  assert.equal(evaluateExpression('(mit OR gpl-3.0-only)', new Set(['MIT'])), true);
  assert.equal(evaluateExpression('gpl-3.0-only', new Set(['MIT'])), false);
});

test('pip free-text names map to SPDX, case-insensitively', () => {
  const list = allowlist();
  list.aliases.pip['3-Clause BSD License'] = 'BSD-3-Clause';
  const entries = [
    run('pip', 'protobuf', '6.33.6', '3-Clause BSD License'),
    run('pip', 'x', '1', '3-clause bsd license'),
    run('pip', 'y', '1', 'apache software license'),
  ];
  assert.deepEqual(checkEntries(entries, list).findings, []);
});

test('an unmapped free-text name fails with a readable finding', () => {
  const { findings } = checkEntries([run('pip', 'z', '1', 'Some Custom Terms')], allowlist());
  assert.equal(findings.length, 1);
  assert.match(findings[0], /z@1/);
});

test('an unsupported or empty npm lockfile is a config error, not a clean pass', () => {
  const v1 = JSON.stringify({ lockfileVersion: 1, dependencies: { gpl: { version: '1.0.0' } } });
  assert.throws(() => parseInput('npm-lock', v1), /lockfile/i);
  assert.throws(() => parseInput('npm-lock', '{}'), /lockfile/i);
  const ok = JSON.stringify({ lockfileVersion: 3, packages: { '': {} } });
  assert.deepEqual(parseInput('npm-lock', ok), []);
});
