// Static check of the test legs in rust.yml: the build
// matrix has the legs of dev/test-legs/legs.mjs, and every leg has shards 1..of, each once.
// Node built-ins only. Run: node --test .github/tests/test-legs.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { legNames } from '../../dev/test-legs/legs.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const text = readFileSync(join(here, '..', 'workflows', 'rust.yml'), 'utf8');

// Text of the job `id` (two-space key under `jobs:`) up to the next job.
function jobBlock(id) {
  const lines = text.split('\n');
  const start = lines.findIndex((l) => l === `  ${id}:`);
  assert.ok(start >= 0, `job ${id} not found`);
  let end = lines.length;
  for (let i = start + 1; i < lines.length; i += 1) {
    if (/^ {2}[A-Za-z0-9_-]+:\s*$/.test(lines[i]) || /^\S/.test(lines[i])) {
      end = i;
      break;
    }
  }
  return lines.slice(start, end).join('\n');
}
const code = (block) => block.split('\n').filter((l) => !/^\s*#/.test(l)).join('\n');

test('the build-tests matrix lists the legs of dev/test-legs/legs.mjs', () => {
  const job = code(jobBlock('build-tests'));
  const m = /^ {6}matrix:\s*\n\s+leg:\s*\[([^\]]*)\]/m.exec(job);
  assert.ok(m, 'build-tests has no `leg: [...]` matrix');
  assert.deepEqual(m[1].split(',').map((s) => s.trim()).filter(Boolean), legNames());
  assert.match(job, /LEG:\s*\$\{\{\s*matrix\.leg\s*\}\}/);
  assert.match(job, /name:\s*nextest-archive-\$\{\{\s*matrix\.leg\s*\}\}\s*$/m);
});

// `- { leg: app-1, shard: 1, of: 6 }` entries of the test job's matrix.
function includeEntries() {
  const job = code(jobBlock('test'));
  const out = [];
  for (const m of job.matchAll(/^\s+- \{\s*leg:\s*(\S+?),\s*shard:\s*(\d+),\s*of:\s*(\d+)\s*\}\s*$/gm)) {
    out.push({ leg: m[1], shard: Number(m[2]), of: Number(m[3]) });
  }
  return out;
}

test('every leg has shards 1..of, each once, with one `of`', () => {
  const entries = includeEntries();
  assert.ok(entries.length > 0, 'no matrix include entries found');
  const legs = new Set(legNames());
  for (const e of entries) assert.ok(legs.has(e.leg), `unknown leg ${e.leg}`);
  for (const leg of legNames()) {
    const mine = entries.filter((e) => e.leg === leg);
    assert.ok(mine.length > 0, `leg ${leg} has no shards`);
    const of = mine[0].of;
    assert.ok(mine.every((e) => e.of === of), `leg ${leg}: \`of\` differs between entries`);
    assert.deepEqual(mine.map((e) => e.shard).sort((a, b) => a - b), Array.from({ length: of }, (_, i) => i + 1), `leg ${leg}: shards must be exactly 1..${of}`);
  }
});

test('the shard job runs its leg slice from its leg archive', () => {
  const job = code(jobBlock('test'));
  assert.match(job, /needs:\s*build-tests/);
  assert.match(job, /name:\s*test \(\$\{\{ matrix\.leg \}\} \$\{\{ matrix\.shard \}\}\/\$\{\{ matrix\.of \}\}\)/);
  for (const v of ['LEG', 'SHARD', 'OF']) assert.match(job, new RegExp(`${v}:\\s*\\$\\{\\{\\s*matrix\\.${v.toLowerCase()}\\s*\\}\\}`));
  assert.match(job, /--partition "slice:\$\{SHARD\}\/\$\{OF\}"/);
  assert.match(job, /--archive-file "\$RUNNER_TEMP\/nextest\/nextest-archive-\$LEG\.tar\.zst"/);
  const downloads = job.match(/name:\s*nextest-archive-\$\{\{\s*matrix\.leg\s*\}\}\s*$/gm) ?? [];
  assert.equal(downloads.length, 2, 'the download and its retry name the leg archive');
  assert.match(job, /name:\s*junit-\$\{\{ matrix\.leg \}\}-\$\{\{ matrix\.shard \}\}/);
});

test('the core build is archived by one leg and runs in the shards of that leg', () => {
  const build = code(jobBlock('build-tests'));
  const run = code(jobBlock('test'));
  const legOf = (job, step) => {
    const at = job.indexOf(`- name: ${step}`);
    assert.ok(at >= 0, `no step "${step}"`);
    const m = /if:.*matrix\.leg == '([a-z0-9-]+)'/.exec(job.slice(at, job.indexOf('run:', at)));
    assert.ok(m, `the step "${step}" is not bound to a leg`);
    return m[1];
  };
  const leg = legOf(build, 'Build the test archive of the core build');
  assert.equal(legOf(run, 'Tests of the core build'), leg);
  assert.match(build, /legs\.mjs core\)/);
  assert.match(build, /^\s+target\/nextest-archive-core\.tar\.zst$/m, 'the artifact of the leg holds the archive');
  const step = run.slice(run.indexOf('- name: Tests of the core build'));
  assert.match(step, /WRAPT_TEST_CORE_ONLY: "1"/);
  assert.match(step, /nextest-archive-core\.tar\.zst[^]*--partition "slice:\$\{SHARD\}\/\$\{OF\}"/);
});

test('the archive cleanup is skipped where the token is read-only (forks, Dependabot)', () => {
  const job = code(jobBlock('archive-cleanup'));
  const m = job.match(/^ {4}if:\s*(>-?|\|-?)?[ \t]*\n?((?:(?: {6,}.*|)\n?)*|.*)/m);
  assert.ok(m, 'archive-cleanup has a job-level if:');
  const cond = m[2].split('\n').map((l) => l.trim()).join(' ').replace(/\s+/g, ' ').trim();
  assert.ok(cond.includes("github.actor != 'dependabot[bot]'"), 'skips Dependabot runs');
  assert.ok(
    cond.includes('github.event.pull_request.head.repo.full_name == github.repository'),
    'skips pull requests from forks',
  );
  assert.doesNotMatch(cond, /\b(always|failure|cancelled)\s*\(/, 'no status function: success() stays implied');
});
