// node --test apps/web/scripts/emit-notices.test.mjs
import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { emitNotices } from './emit-notices.mjs';

function fixture(withNotices = true) {
  const dir = mkdtempSync(join(tmpdir(), 'emit-notices-'));
  const fonts = join(dir, 'fonts');
  mkdirSync(join(fonts, 'inter'), { recursive: true });
  mkdirSync(join(fonts, 'jetbrains-mono'), { recursive: true });
  writeFileSync(join(fonts, 'inter', 'OFL.txt'), 'Inter OFL text\n');
  writeFileSync(join(fonts, 'jetbrains-mono', 'OFL.txt'), 'JetBrains Mono OFL text\n');
  const notices = join(dir, 'THIRD_PARTY_NOTICES.md');
  if (withNotices) writeFileSync(notices, '# Notices\n\nexample-package 1.0.0\n');
  return { dir, fonts, notices, outDir: join(dir, 'dist') };
}

test('writes the notices followed by both OFL texts into dist', () => {
  const f = fixture();
  const out = emitNotices({ notices: f.notices, fontsDir: f.fonts, outDir: f.outDir });
  assert.equal(out, join(f.outDir, 'THIRD_PARTY_NOTICES.txt'));
  const text = readFileSync(out, 'utf8');
  assert.ok(text.startsWith('# Notices'));
  assert.ok(text.includes('example-package 1.0.0'));
  assert.ok(text.indexOf('Inter OFL text') > text.indexOf('example-package'));
  assert.ok(text.includes('JetBrains Mono OFL text'));
});

test('fails clearly when the generated notices file is missing', () => {
  const f = fixture(false);
  assert.throws(
    () => emitNotices({ notices: f.notices, fontsDir: f.fonts, outDir: f.outDir }),
    /THIRD_PARTY_NOTICES\.md.*node dev\/licences\/notices\.mjs generate/s,
  );
});

test('without the fonts directory (Docker build context) it still writes the notices', () => {
  const f = fixture();
  const out = emitNotices({ notices: f.notices, fontsDir: join(f.dir, 'none'), outDir: f.outDir });
  const text = readFileSync(out, 'utf8');
  assert.ok(text.includes('example-package 1.0.0'));
  assert.ok(!text.includes('OFL text'));
});
