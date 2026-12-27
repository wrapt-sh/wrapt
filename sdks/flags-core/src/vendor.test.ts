import { createHash } from 'node:crypto';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const dir = fileURLToPath(new URL('../vendor/growthbook/', import.meta.url));

function walk(d: string, prefix = ''): string[] {
  return readdirSync(d).flatMap((n) =>
    statSync(join(d, n)).isDirectory() ? walk(join(d, n), `${prefix}${n}/`) : [`${prefix}${n}`],
  );
}

const manifest = [
  ...readFileSync(join(dir, 'VENDOR.md'), 'utf8').matchAll(
    /^\| `([^`]+)` \| `([0-9a-f]{64})` \| (\d+) \|/gm,
  ),
].map((m) => ({ file: m[1] ?? '', sha256: m[2] ?? '', bytes: Number(m[3]) }));

// Our own files and documents, which are not upstream and not hashed.
const OURS = new Set(['VENDOR.md', 'LICENSE', 'core.d.mts', 'util.d.mts', 'mongrule.d.mts']);
OURS.add('sticky-bucket-service.d.mts');

describe('vendored GrowthBook files', () => {
  it('lists the four core modules, their source maps and declarations', () => {
    expect(manifest.map((m) => m.file).sort()).toEqual(
      [
        'core.mjs.map',
        'util.mjs.map',
        'mongrule.mjs.map',
        'sticky-bucket-service.mjs.map',
        'core.mjs',
        'util.mjs',
        'mongrule.mjs',
        'sticky-bucket-service.mjs',
        'core.d.ts',
        'util.d.ts',
        'mongrule.d.ts',
        'sticky-bucket-service.d.ts',
        'types/growthbook.d.ts',
        'types/mongrule.d.ts',
      ].sort(),
    );
  });

  it.each(manifest)('$file is byte-identical to upstream (SHA-256 and size)', (m) => {
    const data = readFileSync(join(dir, m.file));
    expect(createHash('sha256').update(data).digest('hex')).toBe(m.sha256);
    expect(data.length).toBe(m.bytes);
  });

  it('has no unlisted file besides ours', () => {
    const listed = new Set(manifest.map((m) => m.file));
    const extra = walk(dir).filter((f) => !listed.has(f) && !OURS.has(f));
    expect(extra).toEqual([]);
  });

  it('carries the upstream MIT licence and pins version and integrity', () => {
    expect(readFileSync(join(dir, 'LICENSE'), 'utf8')).toContain('"MIT Expat" license');
    const md = readFileSync(join(dir, 'VENDOR.md'), 'utf8');
    expect(md).toContain('`1.8.0`');
    expect(md).toContain(
      'sha512-WlS5bCwm0EJQDdTNkiPGE1X9EdvU7BIaAbHP8pg/5xP1stRyUI7sPQMpC21p6B2c/VvgxatGn/tM+r0SYnhfQw==',
    );
  });
});
