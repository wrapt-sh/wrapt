// The country table of the visits collector (crates/modules/analytics/country-table.sh, ADR-0133):
// the script with a stand-in for the network.
// Node built-ins only. Run: node --test .github/tests/country-table.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { gzipSync } from 'node:zlib';

const SCRIPT = 'crates/modules/analytics/country-table.sh';

/** Runs the script; `months` is what the site has (month -> content of the table). */
function run({ months = {}, month, release }) {
  const dir = mkdtempSync(join(tmpdir(), 'country-table-'));
  const site = join(dir, 'site');
  const bin = join(dir, 'bin');
  mkdirSync(site);
  mkdirSync(bin);
  for (const [m, text] of Object.entries(months)) writeFileSync(join(site, `dbip-country-lite-${m}.mmdb.gz`), gzipSync(text));
  const program = (name, body) => writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  // The last argument is the address, the one after -o the file; an unknown file is a 404.
  program(
    'curl',
    `echo "$*" >> '${dir}/asked'
while [ $# -gt 1 ]; do [ "$1" = -o ] && out=$2; shift; done
[ -f '${site}'/"\${1##*/}" ] || { echo "curl: (22) 404" >&2; exit 22; }
cp '${site}'/"\${1##*/}" "$out"`,
  );
  // As the real one: a file that is no MaxMind file is exit 2.
  program(
    'mmdblookup',
    `[ "$1" = --file ] || exit 9
case "$(cat "$2")" in MMDB*) printf '\\n  "US" <utf8_string>\\n\\n' ;; *) echo "invalid metadata" >&2; exit 2 ;; esac`,
  );
  const env = { PATH: `${bin}:${process.env.PATH}` };
  if (month !== undefined) env.COUNTRY_TABLE_MONTH = month;
  if (release !== undefined) env.HARNESS_RELEASE = release;
  const out = join(dir, 'out');
  const r = spawnSync('sh', [SCRIPT, out], { encoding: 'utf8', env });
  const table = join(out, 'country.mmdb');
  return {
    code: r.status,
    stderr: r.stderr,
    asked: existsSync(join(dir, 'asked')) ? [...readFileSync(join(dir, 'asked'), 'utf8').matchAll(/lite-(\d{4}-\d{2})/g)].map((m) => m[1]) : [],
    table: existsSync(table) ? readFileSync(table, 'utf8') : null,
    files: existsSync(out) ? readdirSync(out) : null,
  };
}

test('the table of the month is taken, and nothing else is left beside it', () => {
  const r = run({ months: { '2026-12': 'MMDB december', '2026-11': 'MMDB november' }, month: '2026-12', release: '1.2.3' });
  assert.equal(r.code, 0, r.stderr);
  assert.equal(r.table, 'MMDB december');
  assert.deepEqual(r.files, ['country.mmdb']);
  assert.deepEqual(r.asked, ['2026-12']);
});

test('while a month is not out yet the month before is taken, across the turn of a year', () => {
  for (const [month, before] of [['2027-01', '2026-12'], ['2026-10', '2026-09'], ['2026-09', '2026-08'], ['2026-12', '2026-11']]) {
    const r = run({ months: { [before]: `MMDB ${before}` }, month, release: '1.2.3' });
    assert.equal(r.code, 0, r.stderr);
    assert.equal(r.table, `MMDB ${before}`);
    assert.deepEqual(r.asked, [month, before]);
  }
});

test('a file that does not open as a MaxMind file is not taken', () => {
  const r = run({ months: { '2026-12': '<html>busy</html>', '2026-11': 'MMDB november' }, month: '2026-12', release: '1.2.3' });
  assert.equal(r.code, 0, r.stderr);
  assert.equal(r.table, 'MMDB november');
  const none = run({ months: { '2026-12': '<html>busy</html>' }, month: '2026-12', release: '1.2.3' });
  assert.equal(none.code, 1);
  assert.equal(none.table, null);
});

test('a release fails without a table, any other build warns and goes on with an empty folder', () => {
  const release = run({ month: '2026-12', release: '1.2.3' });
  assert.equal(release.code, 1);
  assert.match(release.stderr, /2026-12.*2026-11/s);
  for (const other of ['dev', undefined]) {
    const r = run({ month: '2026-12', release: other });
    assert.equal(r.code, 0, r.stderr);
    assert.match(r.stderr, /warning/i);
    assert.deepEqual(r.files, []);
  }
});

test('a release names its month, another build may leave it out, and a month has the form YYYY-MM', () => {
  const months = Object.fromEntries([0, 1].map((n) => {
    const now = new Date();
    return [new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() - n, 1)).toISOString().slice(0, 7), 'MMDB now'];
  }));
  for (const month of [undefined, '']) {
    const release = run({ months, month, release: '1.2.3' });
    assert.equal(release.code, 1);
    assert.match(release.stderr, /COUNTRY_TABLE_MONTH/);
    const other = run({ months, month, release: 'dev' });
    assert.equal(other.code, 0, other.stderr);
    assert.equal(other.table, 'MMDB now');
  }
  for (const month of ['2026-13', '2026-00', '2026-1', '202612', '../2026-12']) {
    for (const release of ['1.2.3', 'dev']) assert.equal(run({ months, month, release }).code, 2, `${month} ${release}`);
  }
});
