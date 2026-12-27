#!/usr/bin/env node
// Re-vendors the GrowthBook JS evaluation core (plan D1). Usage:
//   node scripts/vendor-growthbook.mjs [--write]
// Downloads the pinned npm tarball into a fresh temp directory, checks its sha512
// integrity, and prints the SHA-256 manifest of the files that belong in
// vendor/growthbook/. With --write it also copies them (byte-identical) and
// fetches the upstream LICENSE. Paste the printed manifest into VENDOR.md.

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const VERSION = '1.8.0';
const TARBALL = `https://registry.npmjs.org/@growthbook/growthbook/-/growthbook-${VERSION}.tgz`;
const INTEGRITY =
  'sha512-WlS5bCwm0EJQDdTNkiPGE1X9EdvU7BIaAbHP8pg/5xP1stRyUI7sPQMpC21p6B2c/VvgxatGn/tM+r0SYnhfQw==';
const LICENSE_URL = 'https://raw.githubusercontent.com/growthbook/growthbook/main/LICENSE';
const UA = 'wrapt-build-agent';

/** Tarball path (under package/) -> vendored path (under vendor/growthbook/). */
export const FILES = {
  'dist/esm/core.mjs': 'core.mjs',
  'dist/esm/util.mjs': 'util.mjs',
  'dist/esm/mongrule.mjs': 'mongrule.mjs',
  'dist/esm/sticky-bucket-service.mjs': 'sticky-bucket-service.mjs',
  'dist/esm/core.mjs.map': 'core.mjs.map',
  'dist/esm/util.mjs.map': 'util.mjs.map',
  'dist/esm/mongrule.mjs.map': 'mongrule.mjs.map',
  'dist/esm/sticky-bucket-service.mjs.map': 'sticky-bucket-service.mjs.map',
  'dist/core.d.ts': 'core.d.ts',
  'dist/util.d.ts': 'util.d.ts',
  'dist/mongrule.d.ts': 'mongrule.d.ts',
  'dist/sticky-bucket-service.d.ts': 'sticky-bucket-service.d.ts',
  'dist/types/growthbook.d.ts': 'types/growthbook.d.ts',
  'dist/types/mongrule.d.ts': 'types/mongrule.d.ts',
};

const here = dirname(fileURLToPath(import.meta.url));
const vendorDir = join(here, '..', 'vendor', 'growthbook');
const write = process.argv.includes('--write');

async function download(url) {
  const res = await fetch(url, { headers: { 'user-agent': UA } });
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  return Buffer.from(await res.arrayBuffer());
}

const work = mkdtempSync(join(tmpdir(), 'gb-vendor-'));
const tgz = join(work, 'growthbook.tgz');
const buf = await download(TARBALL);
const integrity = `sha512-${createHash('sha512').update(buf).digest('base64')}`;
if (integrity !== INTEGRITY) {
  throw new Error(`integrity mismatch: got ${integrity}, expected ${INTEGRITY}`);
}
writeFileSync(tgz, buf);
const out = join(work, 'x');
mkdirSync(out);
const tar = spawnSync('tar', ['-xzf', tgz, '-C', out], { stdio: 'inherit' });
if (tar.status !== 0) throw new Error('tar failed');

for (const [from, to] of Object.entries(FILES)) {
  const src = join(out, 'package', from);
  const data = readFileSync(src);
  if (write) {
    const dest = join(vendorDir, to);
    mkdirSync(dirname(dest), { recursive: true });
    copyFileSync(src, dest);
  }
  console.log(`${createHash('sha256').update(data).digest('hex')}  ${to}  (${data.length} bytes)`);
}
if (write) {
  writeFileSync(join(vendorDir, 'LICENSE'), await download(LICENSE_URL));
}
console.log(`integrity ${integrity} ok; ${write ? 'files written' : 'dry run (use --write)'}`);
