// node --test sdks/*/scripts/*.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { BANNER } from './banner.mjs';

test('the banner is a /*! */ comment that points at the notices file', () => {
  assert.ok(BANNER.startsWith('/*!') && BANNER.endsWith('*/'));
  assert.match(BANNER, /THIRD_PARTY_NOTICES\.md/);
});

test('build.mjs applies the banner to every bundle and keeps legalComments none', () => {
  const src = readFileSync(new URL('./build.mjs', import.meta.url), 'utf8');
  assert.match(src, /legalComments: 'none'/);
  assert.match(src, /banner: \{ js: BANNER \}/);
});
