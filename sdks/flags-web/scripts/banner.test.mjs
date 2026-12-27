// node --test sdks/*/scripts/*.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { BANNER } from './banner.mjs';

const licence = readFileSync(
  new URL('../../flags-core/vendor/growthbook/LICENSE', import.meta.url),
  'utf8',
);
const normalise = (s) => s.replace(/^\s*\/?\*+!?\/?/gm, '').replace(/\s+/g, ' ');

test('the banner is a /*! */ comment that points at the notices file', () => {
  assert.ok(BANNER.startsWith('/*!') && BANNER.endsWith('*/'));
  assert.ok(!BANNER.slice(3, -2).includes('*/'));
  assert.match(BANNER, /THIRD_PARTY_NOTICES\.md/);
});

test('the banner carries the licence copyright line and the permission text', () => {
  const copyright = licence.split('\n').find((l) => l.startsWith('Copyright'));
  assert.ok(copyright);
  assert.ok(normalise(BANNER).includes(copyright));
  const permission = licence.split('\n').find((l) => l.startsWith('Permission is hereby'));
  assert.ok(normalise(BANNER).includes(normalise(permission.split('to deal in')[0])));
  assert.ok(normalise(BANNER).includes('The above copyright notice and this permission notice'));
  assert.ok(normalise(BANNER).includes('THE SOFTWARE IS PROVIDED "AS IS"'));
});

test('build.mjs applies the banner to every bundle and keeps legalComments none', () => {
  const src = readFileSync(new URL('./build.mjs', import.meta.url), 'utf8');
  assert.match(src, /legalComments: 'none'/);
  assert.match(src, /banner: \{ js: BANNER \}/);
});
