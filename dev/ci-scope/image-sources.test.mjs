// Run: node --test dev/ci-scope/image-sources.test.mjs
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { sourcesOf } from './image-sources.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..');

test('the sources of a stage: its COPY paths, without other stages and flags', () => {
  const text = 'FROM a AS one\nCOPY x/ x/\nFROM b AS two\nCOPY --from=one /out/ /bin/\nCOPY --chmod=0644 a.txt \\\n  b.txt ./\nRUN true\nFROM c AS three\nCOPY y/ y/\n';
  assert.deepEqual(sourcesOf(text, 'two'), ['a.txt', 'b.txt']);
  assert.throws(() => sourcesOf(text, 'four'), /no stage/);
});

test('the server image builds Rust from paths that exist', () => {
  const paths = sourcesOf(readFileSync(join(root, 'images/harness/Dockerfile'), 'utf8'), 'rust-build');
  for (const p of ['crates/', 'Cargo.lock', 'compose.selfhost.yaml']) assert.ok(paths.includes(p), p);
  for (const p of paths) assert.ok(existsSync(join(root, p)), p);
});
