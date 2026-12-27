// The sign-off check of commits from forks. Run: node --test .github/tests/signed-off.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const script = join(root, 'scripts/signed-off.sh');

/** Runs the check on a branch with these commit messages, on top of one unsigned commit. */
function check(messages) {
  const cwd = mkdtempSync(join(tmpdir(), 'signed-off-'));
  const git = (...args) => {
    const r = spawnSync('git', ['-c', 'user.name=Ada Fictional', '-c', 'user.email=ada@wrapt.example', '-c', 'commit.gpgsign=false', ...args], { cwd, encoding: 'utf8' });
    assert.equal(r.status, 0, r.stderr);
  };
  try {
    git('init', '-q', '-b', 'main');
    git('commit', '-q', '--allow-empty', '-m', 'Base, not signed');
    git('checkout', '-q', '-b', 'change');
    for (const m of messages) git('commit', '-q', '--allow-empty', '-m', m);
    return spawnSync(script, ['main..change'], { cwd, encoding: 'utf8' });
  } finally {
    rmSync(cwd, { recursive: true, force: true });
  }
}
const SIGNED = 'Signed-off-by: Ada Fictional <ada@wrapt.example>';

test('signed commits pass, also with other trailers', () => {
  const r = check([`One\n\n${SIGNED}`, `Two\n\nText.\n\nFixes: 1\n${SIGNED}`]);
  assert.equal(r.status, 0, r.stdout + r.stderr);
});

test('an unsigned commit fails and is named, the signed ones are not', () => {
  const r = check([`One\n\n${SIGNED}`, 'Two\twith a tab', 'Three\n\nSigned-off-by: nobody']);
  assert.equal(r.status, 1);
  assert.match(r.stdout, /Two/);
  assert.match(r.stdout, /Three/);
  assert.doesNotMatch(r.stdout, / One/);
});

test('CI checks the commits of a fork, without the merge commit of GitHub', () => {
  const ci = readFileSync(join(root, 'workflows/ci.yml'), 'utf8');
  assert.match(
    ci,
    /- name: Commits are signed off\n {8}if: github\.event_name == 'pull_request' && github\.event\.pull_request\.head\.repo\.full_name != github\.repository\n {8}env:\n {10}BASE_REF: \$\{\{ github\.base_ref \}\}\n {8}run: \.github\/scripts\/signed-off\.sh "origin\/\$BASE_REF\.\.HEAD\^2"\n/,
  );
});
