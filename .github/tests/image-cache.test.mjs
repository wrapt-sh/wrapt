// Static check: the image builds share one registry cache, which only `main` writes.
// Node built-ins only. Run: node --test .github/tests/image-cache.test.mjs
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const dir = join(dirname(fileURLToPath(import.meta.url)), '..', 'workflows');
const read = (f) => readFileSync(join(dir, f), 'utf8');
const files = readdirSync(dir).filter((f) => f.endsWith('.yml')).sort();

// Text of the job `id` under `jobs:` (2-space-indented key) up to the next job key.
function jobBlock(text, id) {
  const lines = text.split('\n');
  const start = lines.findIndex((l) => l === `  ${id}:`);
  if (start < 0 || !lines.slice(0, start).includes('jobs:')) return null;
  let end = lines.length;
  for (let i = start + 1; i < lines.length; i += 1) {
    if (/^  [A-Za-z0-9_-]+:\s*$/.test(lines[i]) || /^\S/.test(lines[i])) {
      end = i;
      break;
    }
  }
  return lines.slice(start, end).join('\n');
}

test('no workflow uses the GitHub Actions cache for Docker layers', () => {
  const bad = files.filter((f) => read(f).includes('type=gha'));
  assert.deepEqual(bad, [], `type=gha in: ${bad.join(', ')}`);
});

test('selfhost-boot builds read the ghcr registry cache and write it only on main', () => {
  const text = read('selfhost-boot.yml');
  const lines = text.split('\n');
  const reads = lines.filter((l) => /cache-from/.test(l) && !l.trim().startsWith('#'));
  assert.ok(reads.length > 0, 'cache-from present');
  for (const l of reads) assert.match(l, /type=registry,ref=ghcr\.io\//, l);
  const writes = lines.filter((l) => /cache-to/.test(l) && !l.trim().startsWith('#'));
  assert.ok(writes.length > 0, 'cache-to present');
  for (const l of writes) {
    assert.match(l, /github\.ref == 'refs\/heads\/main'/, l);
    assert.match(l, /mode=max/, l);
    // A failed cache write (for example package permissions not yet granted) must not fail the build.
    assert.match(l, /ignore-error=true/, l);
  }
});

test('only the selfhost-boot build job has packages: write', () => {
  const text = read('selfhost-boot.yml');
  const top = text.split(/^jobs:/m)[0];
  const perm = top.match(/^permissions:\n((?:  .*\n)+)/m);
  assert.ok(perm, 'workflow permissions');
  assert.equal(perm[1].trim(), 'contents: read');
  const bad = [];
  // release.yml publishes the images of a release, thread-image.yml the thread image, both to GHCR.
  for (const f of files.filter((x) => !['release.yml', 'thread-image.yml'].includes(x))) {
    const t = read(f);
    const ids = [...t.matchAll(/^  ([A-Za-z0-9_-]+):\s*$/gm)].map((m) => m[1]);
    for (const id of ids) {
      const b = jobBlock(t, id);
      // ci.yml has to grant what the workflow it calls asks for.
      const allowed = (f === 'selfhost-boot.yml' && id === 'build') || (f === 'ci.yml' && id === 'selfhost');
      if (b && /packages:\s*write/.test(b) && !allowed) bad.push(`${f}:${id}`);
    }
  }
  assert.ok(/packages:\s*write/.test(jobBlock(text, 'build') || ''), 'build has packages: write');
  assert.deepEqual(bad, [], `unexpected packages: write in ${bad.join(', ')}`);
});

test('notices needs build and cancel-in-progress is limited to pull requests', () => {
  const text = read('selfhost-boot.yml');
  const notices = jobBlock(text, 'notices');
  assert.ok(notices, 'notices job');
  assert.match(notices, /^    needs:\s*(build|\[[^\]]*\bbuild\b[^\]]*\])\s*$/m);
  assert.match(text, /cancel-in-progress:\s*\$\{\{\s*github\.event_name == 'pull_request'\s*\}\}/);
});

test('images-notices.yml is gone and selfhost-boot has notices and a push trigger on main', () => {
  assert.ok(!existsSync(join(dir, 'images-notices.yml')), 'images-notices.yml exists');
  const text = read('selfhost-boot.yml');
  assert.ok(jobBlock(text, 'notices'), 'notices job');
  const on = text.match(/^on:\n([\s\S]*?)^\S/m)[1];
  assert.match(on, /^  push:\n(?:    .*\n)*?    branches:\s*\[main\]/m);
});

// The thread image build-test job was cancelled at 90 minutes on 3-4 Dec, then at 150 minutes on every pull
// request on 9 Dec: snapshot.ubuntu.com answered slowly and with 503s, and the slowest run needed an estimated
// 240-274 minutes. Keep a timeout, never below this floor.
test('images-thread build-test has a timeout of at least 300 minutes', () => {
  const block = jobBlock(read('images-thread.yml'), 'build-test');
  assert.ok(block, 'build-test job');
  const m = block.match(/^ {4}timeout-minutes:\s*(\d+)\s*$/m);
  assert.ok(m, 'build-test must keep a job-level timeout-minutes');
  assert.ok(Number(m[1]) >= 300, `timeout-minutes is ${m[1]}, the floor is 300`);
});
