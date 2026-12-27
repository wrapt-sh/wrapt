// Host tests for the download helper of the thread image build (lib/common.sh fetch). Needs bash, curl and
// sha256sum only: a local HTTP server stands in for a release download host.
// Run: node --test images/thread/tests/driver/fetch-retries.test.mjs
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const thread = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const common = join(thread, 'lib', 'common.sh');
const body = 'release asset\n';
const sha = createHash('sha256').update(body).digest('hex');

// A server that answers its first `failures` requests with `status` and then serves `body`.
async function server(t, { failures, status }) {
  let requests = 0;
  const srv = createServer((_req, res) => {
    requests += 1;
    if (requests <= failures) {
      res.writeHead(status);
      res.end('try again\n');
    } else {
      res.writeHead(200, { 'content-type': 'application/octet-stream' });
      res.end(body);
    }
  });
  await new Promise((resolve) => srv.listen(0, '127.0.0.1', resolve));
  t.after(() => srv.close());
  return { url: `http://127.0.0.1:${srv.address().port}/asset`, requests: () => requests };
}

// Runs `fetch` from common.sh asynchronously (the server answers from this process's event loop).
function fetchWith(t, url, digest) {
  const root = mkdtempSync(join(tmpdir(), 'fetch-retries-test-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const dest = join(root, 'asset');
  return new Promise((resolve) => {
    const child = spawn('bash', ['-c', `set -euo pipefail; source "${common}"; fetch "$1" "$2" "$3"`, 'fetch', url, digest, dest], {
      env: { PATH: process.env.PATH, HOME: root, WRAPT_LIB_DIR: root, WRAPT_FETCH_RETRY_DELAY: '1' },
    });
    let stderr = '';
    child.stderr.on('data', (d) => {
      stderr += d;
    });
    const timer = setTimeout(() => child.kill('SIGKILL'), 120000);
    child.on('close', (code) => {
      clearTimeout(timer);
      resolve({ code, stderr, dest });
    });
  });
}

// GitHub's release download answered HTTP 618 on amd64 CI runs (2026-12-01); curl's --retry alone retries
// only timeouts, 408, 429 and 5xx, so one such answer failed the whole image build.
test('fetch retries an unusual HTTP error from the download host', async (t) => {
  const s = await server(t, { failures: 1, status: 618 });
  const r = await fetchWith(t, s.url, sha);
  assert.equal(r.code, 0, r.stderr);
  assert.equal(readFileSync(r.dest, 'utf8'), body);
  assert.equal(s.requests(), 2);
});

test('fetch still retries a 503', async (t) => {
  const s = await server(t, { failures: 2, status: 503 });
  const r = await fetchWith(t, s.url, sha);
  assert.equal(r.code, 0, r.stderr);
  assert.equal(s.requests(), 3);
});

test('fetch gives up after its retries and fails the step', async (t) => {
  const s = await server(t, { failures: 100, status: 618 });
  const r = await fetchWith(t, s.url, sha);
  assert.notEqual(r.code, 0);
  assert.equal(s.requests(), 21);
});

test('fetch still refuses content with the wrong checksum', async (t) => {
  const s = await server(t, { failures: 0, status: 200 });
  const r = await fetchWith(t, s.url, '0'.repeat(64));
  assert.notEqual(r.code, 0);
  assert.match(r.stderr, /sha256 mismatch/);
});

// GitHub's release host answered 500 six times in a row on 2026-12-01 (syft and grype); the window is now
// about three minutes (20 retries), not ten seconds.
test('fetch succeeds after eight consecutive 500s', async (t) => {
  const s = await server(t, { failures: 8, status: 500 });
  const r = await fetchWith(t, s.url, sha);
  assert.equal(r.code, 0, r.stderr);
  assert.equal(readFileSync(r.dest, 'utf8'), body);
  assert.equal(s.requests(), 9);
});
