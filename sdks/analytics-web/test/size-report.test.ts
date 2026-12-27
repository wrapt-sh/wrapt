import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomBytes } from 'node:crypto';
import { afterEach, describe, expect, it } from 'vitest';

const script = join(import.meta.dirname, '..', 'scripts', 'size-report.mjs');
const dirs: string[] = [];
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

function run(files: Record<string, Buffer | string>, env: Record<string, string> = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'hx-size-'));
  dirs.push(dir);
  for (const [n, c] of Object.entries(files)) writeFileSync(join(dir, n), c);
  return {
    dir,
    r: spawnSync('node', [script, '--dir', dir], {
      encoding: 'utf8',
      env: { PATH: process.env.PATH ?? '', ...env },
    }),
  };
}

describe('size report', () => {
  it('prints gzip sizes and the design budgets, exit 0', () => {
    const { r } = run({
      's.js': 'a'.repeat(5000),
      'a.js': 'b'.repeat(500),
      'f.js': 'c'.repeat(300),
    });
    expect(r.status).toBe(0);
    expect(r.stdout).toContain('s.js');
    expect(r.stdout).toContain('a.js');
    expect(r.stdout).toContain('f.js');
    expect(r.stdout).toMatch(/6 KB/);
    expect(r.stdout).toMatch(/2 KB/);
    expect(r.stdout).toMatch(/1 KB/);
  });

  it('exits 0 on an oversized (incompressible) file and says it is over', () => {
    const { r } = run({ 's.js': randomBytes(200_000), 'a.js': 'x', 'f.js': 'y' });
    expect(r.status).toBe(0);
    expect(r.stdout.toLowerCase()).toContain('over');
  });

  it('exits 0 when files are missing and prints a note', () => {
    const { r } = run({ 's.js': 'x' });
    expect(r.status).toBe(0);
    expect(r.stdout.toLowerCase()).toContain('missing');
  });

  it('appends a Markdown table to GITHUB_STEP_SUMMARY when set', () => {
    const dir = mkdtempSync(join(tmpdir(), 'hx-sum-'));
    dirs.push(dir);
    const summary = join(dir, 'summary.md');
    writeFileSync(summary, '# existing\n');
    run({ 's.js': 'a'.repeat(100), 'a.js': 'b', 'f.js': 'c' }, { GITHUB_STEP_SUMMARY: summary });
    const text = readFileSync(summary, 'utf8');
    expect(text).toContain('# existing');
    expect(text).toMatch(/\| File \| gzip \(bytes\)/);
    expect(text).toContain('s.js');
  });
});
