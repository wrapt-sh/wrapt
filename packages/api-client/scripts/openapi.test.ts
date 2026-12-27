import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

// The tests spawn the generator over the whole spec (about 2.3 MB); a busy CI runner needs far
// more than the 5 s default. A correctness check, not a timing gate: 180 s is only a hang guard.
const SPAWN = { timeout: 180_000 };

const here = dirname(fileURLToPath(import.meta.url));
const script = resolve(here, 'openapi.ts');
const committed = resolve(here, '../src/generated/schema.ts');
const committedWidgets = resolve(here, '../src/generated/fixtures/widgets.ts');

let dir: string;
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), 'wrapt-openapi-test-'));
});
afterEach(() => {
  rmSync(dir, { recursive: true, force: true });
});

/** Runs the script against a target path, never the committed file. */
function check(out: string, target = 'schema') {
  return spawnSync('node', [script, '--check', '--target', target, '--out', out], {
    encoding: 'utf8',
  });
}

/** Both targets against the committed files, as `pnpm openapi:check` runs them. */
function checkAll() {
  return spawnSync('node', [script, '--check'], { encoding: 'utf8' });
}

describe('openapi:check', SPAWN, () => {
  it('passes on the committed schema', () => {
    const r = check(committed);
    expect(r.stderr).toBe('');
    expect(r.status).toBe(0);
  });

  it('fails when one character of a copy differs, and says how to fix it', () => {
    const copy = join(dir, 'schema.ts');
    copyFileSync(committed, copy);
    writeFileSync(
      copy,
      readFileSync(copy, 'utf8').replace('export interface paths', 'export interface pathz'),
    );
    const r = check(copy);
    expect(r.status).toBe(1);
    expect(r.stderr).toContain('pnpm --filter @wrapt/api-client openapi:gen');
  });

  it('fails when the file is missing', () => {
    const r = check(join(dir, 'absent.ts'));
    expect(r.status).toBe(1);
    expect(r.stderr).toContain('is missing');
  });
});

describe('openapi targets (D24)', SPAWN, () => {
  it('checks both outputs by default', () => {
    const r = checkAll();
    expect(r.stderr).toBe('');
    expect(r.status).toBe(0);
  });

  it('fails the widgets target when its copy differs', () => {
    const copy = join(dir, 'widgets.ts');
    copyFileSync(committedWidgets, copy);
    writeFileSync(copy, readFileSync(copy, 'utf8') + '\n// drift\n');
    expect(check(copy, 'widgets').status).toBe(1);
  });

  it('keeps fixture paths out of the app schema and platform paths in it', () => {
    const app = readFileSync(committed, 'utf8');
    expect(app).not.toContain('/api/v1/widgets');
    expect(app).toContain("'/api/v1/bootstrap'");
    expect(app).toContain("'/api/v1/refs/{ref}'");
    expect(readFileSync(committedWidgets, 'utf8')).toContain('/api/v1/widgets/{key}');
  });

  it('rejects an unknown target', () => {
    const r = spawnSync('node', [script, '--target', 'nope'], { encoding: 'utf8' });
    expect(r.status).toBe(1);
  });
});

describe('openapi:gen', SPAWN, () => {
  it('writes what the committed file holds', () => {
    const out = join(dir, 'schema.ts');
    const r = spawnSync('node', [script, '--target', 'schema', '--out', out], { encoding: 'utf8' });
    expect(r.status).toBe(0);
    expect(readFileSync(out, 'utf8')).toBe(readFileSync(committed, 'utf8'));
  });
});
