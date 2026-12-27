// Static check that every network download in the workflows survives a transient server error.
// Node built-ins only. Run: node --test .github/tests/download-retries.test.mjs
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const dir = join(dirname(fileURLToPath(import.meta.url)), '..', 'workflows');
const files = readdirSync(dir).filter((f) => f.endsWith('.yml')).sort();

// Physical lines of a workflow with `\` continuations joined, keeping the first line number.
function logicalLines(text) {
  const out = [];
  const raw = text.split('\n');
  for (let i = 0; i < raw.length; i += 1) {
    let line = raw[i];
    const start = i + 1;
    while (/\\\s*$/.test(line) && i + 1 < raw.length) {
      i += 1;
      line = `${line.replace(/\\\s*$/, ' ')}${raw[i].trim()}`;
    }
    out.push({ n: start, text: line });
  }
  return out;
}

const read = (f) => readFileSync(join(dir, f), 'utf8');

test('every curl download carries retry flags', () => {
  const bad = [];
  for (const f of files) {
    for (const { n, text } of logicalLines(read(f))) {
      const t = text.trim();
      if (t.startsWith('#')) continue;
      if (!/(^|[\s;&|(`'"])curl\s/.test(t)) continue;
      if (t.includes('retry-exempt') || t.includes('127.0.0.1')) continue;
      if (!/--retry\s/.test(t) || !t.includes('--retry-all-errors')) bad.push(`${f}:${n}: ${t}`);
    }
  }
  assert.deepEqual(bad, [], `curl without --retry and --retry-all-errors:\n${bad.join('\n')}`);
});

// apt-get with any options (`-o key=value` pairs and flags) before the sub-command.
const aptCommand = /apt-get\s+((?:-o\s+\S+|-\S+)\s+)*(update|install)\b/;

test('the apt check sees commands with -o options', () => {
  assert.ok(aptCommand.test('sudo apt-get -o Dpkg::Use-Pty=0 install -y tmux'));
  assert.ok(aptCommand.test('sudo apt-get -o Acquire::Retries=5 update'));
  assert.ok(!aptCommand.test('sudo apt-get remove -y moby-x'));
});

test('every apt-get update and install carries Acquire::Retries', () => {
  const bad = [];
  for (const f of files) {
    for (const { n, text } of logicalLines(read(f))) {
      const t = text.trim();
      if (t.startsWith('#')) continue;
      if (aptCommand.test(t) && !/Acquire::Retries=[1-9]/.test(t)) bad.push(`${f}:${n}: ${t}`);
    }
  }
  assert.deepEqual(bad, [], `apt-get without Acquire::Retries:\n${bad.join('\n')}`);
});

// A step is a `- ` list item; its block runs to the next item at the same indent.
function steps(text) {
  const lines = text.split('\n');
  const out = [];
  let cur = null;
  for (let i = 0; i < lines.length; i += 1) {
    const m = /^(\s*)- (\S.*)$/.exec(lines[i]);
    if (m && (!cur || m[1].length <= cur.indent)) {
      if (cur && m[1].length < cur.indent) cur = null;
      if (!cur || m[1].length === cur.indent) {
        cur = { indent: m[1].length, n: i + 1, lines: [] };
        out.push(cur);
      }
    }
    if (cur && /^\s*\S/.test(lines[i]) && !/^\s*#/.test(lines[i]) && lines[i].search(/\S/) <= cur.indent && !m) cur = null;
    if (cur) cur.lines.push(lines[i]);
  }
  return out.map((s) => ({ ...s, body: s.lines.join('\n') }));
}

const installRe = /uses:\s*taiki-e\/install-action@([0-9a-f]{40})/;

test('every taiki-e/install-action use is a retried three-step group', () => {
  let uses = 0;
  const problems = [];
  for (const f of files) {
    const all = steps(read(f));
    const consumed = new Set();
    all.forEach((s, i) => {
      if (!installRe.test(s.body) || consumed.has(i)) return;
      uses += 1;
      const where = `${f}:${s.n}`;
      const id = /^\s*(?:- )?id:\s*(\S+)/m.exec(s.body)?.[1];
      if (!id) return problems.push(`${where}: initial use has no id`);
      if (!/continue-on-error:\s*true/.test(s.body)) problems.push(`${where}: initial use lacks continue-on-error: true`);
      // The guard may be combined with a job-level condition: `if: <cond> && steps.<id>.outcome == 'failure'`.
      const guardRe = new RegExp(`if:\\s*(?:[^\\n]*&&\\s*)?steps\\.${id}\\.outcome == 'failure'`);
      const guard = `steps.${id}.outcome == 'failure'`;
      const pause = all[i + 1];
      const final = all[i + 2];
      if (!pause || !guardRe.test(pause.body) || !/run:\s*sleep\s+\d+/.test(pause.body)) problems.push(`${where}: step 2 is not a sleep under ${guard}`);
      if (!final || !installRe.test(final.body) || !guardRe.test(final.body)) {
        problems.push(`${where}: step 3 is not a final install-action use under ${guard}`);
        return;
      }
      if (/continue-on-error/.test(final.body)) problems.push(`${final.n}: final use must not have continue-on-error`);
      const sha = (b) => installRe.exec(b)[1];
      const tool = (b) => /tool:\s*(\S+)/.exec(b)?.[1];
      if (sha(s.body) !== sha(final.body) || tool(s.body) !== tool(final.body)) problems.push(`${where}: final use differs in SHA or tool`);
      consumed.add(i + 2);
    });
  }
  assert.deepEqual(problems, [], problems.join('\n'));
  assert.equal(uses, 9, 'expected the 9 known install-action groups');
});

// The test archives: one shard once sat in
// download-artifact for its whole 45-minute limit while the other downloads took 1.5 minutes. Every
// download of them is cut off by a step timeout and tried once more after a pause. Only the shards
// download them, each its leg's archive (`nextest-archive-${{ matrix.leg }}`).
const downloadRe = /uses:\s*actions\/download-artifact@[0-9a-f]{40}/;
const archiveRe = /^\s*(?:name|pattern):\s*nextest-archive-\S.*$/m;

test('every nextest-archive download has a step timeout and one guarded retry', () => {
  let uses = 0;
  const problems = [];
  for (const f of files) {
    const all = steps(read(f));
    const consumed = new Set();
    all.forEach((s, i) => {
      if (!downloadRe.test(s.body) || !archiveRe.test(s.body) || consumed.has(i)) return;
      uses += 1;
      const where = `${f}:${s.n}`;
      const id = /^\s*(?:- )?id:\s*(\S+)/m.exec(s.body)?.[1];
      if (!id) return problems.push(`${where}: first download has no id`);
      if (!/continue-on-error:\s*true/.test(s.body)) problems.push(`${where}: first download lacks continue-on-error: true`);
      if (!/^\s*timeout-minutes:\s*\d+\s*$/m.test(s.body)) problems.push(`${where}: first download has no step timeout-minutes`);
      const guardRe = new RegExp(`if:\\s*(?:[^\\n]*&&\\s*)?steps\\.${id}\\.outcome == 'failure'`);
      const [pause, final] = [all[i + 1], all[i + 2]];
      if (!pause || !guardRe.test(pause.body) || !/sleep\s+\d+/.test(pause.body)) problems.push(`${where}: step 2 is not a pause under the failure guard`);
      if (!final || !downloadRe.test(final.body) || !guardRe.test(final.body) || !archiveRe.test(final.body)) {
        problems.push(`${where}: step 3 is not the retried nextest-archive download under the failure guard`);
        return;
      }
      if (!/^\s*timeout-minutes:\s*\d+\s*$/m.test(final.body)) problems.push(`${final.n}: retried download has no step timeout-minutes`);
      if (/continue-on-error/.test(final.body)) problems.push(`${final.n}: retried download must not have continue-on-error`);
      consumed.add(i + 2);
    });
  }
  assert.deepEqual(problems, [], problems.join('\n'));
  assert.equal(uses, 1, 'expected the one nextest-archive download (the shards)');
});
