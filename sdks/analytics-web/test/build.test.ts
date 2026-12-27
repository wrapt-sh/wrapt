import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

const root = join(import.meta.dirname, '..');
let out = '';
const read = (f: string): string => readFileSync(join(out, f), 'utf8');

beforeAll(() => {
  out = mkdtempSync(join(tmpdir(), 'hx-build-'));
  execFileSync('node', [join(root, 'scripts', 'build.mjs'), '--out', out], { stdio: 'pipe' });
}, 60_000);
afterAll(() => {
  rmSync(out, { recursive: true, force: true });
});

describe('build', () => {
  it('writes every artefact', () => {
    for (const f of [
      's.js',
      'a.js',
      'f.js',
      'esm/index.js',
      'esm/autocapture.js',
      'esm/forms.js',
    ]) {
      expect(existsSync(join(out, f)), f).toBe(true);
    }
  });

  it('the IIFE bundles have no import or require', () => {
    for (const f of ['s.js', 'a.js', 'f.js']) {
      const src = read(f);
      expect(src, f).not.toMatch(/(^|[^\w$.])import\s*[({"'*]/);
      expect(src, f).not.toMatch(/(^|[^\w$.])import\s+[\w$]+\s+from\b/);
      expect(src, f).not.toMatch(/\brequire\s*\(/);
      expect(src, f).not.toMatch(/^\s*export\s/m);
    }
  });

  it('keeps module-only code out of s.js and core code out of the modules', () => {
    expect(read('a.js')).toContain('$form_submit');
    expect(read('f.js')).toContain('data-hx-consent');
    expect(read('s.js')).not.toContain('data-hx-consent');
    expect(read('s.js')).not.toContain('link_path'); // autocapture-only property
    expect(read('a.js')).not.toContain('_hx_consent');
    expect(read('f.js')).not.toContain('_hx_consent');
  });

  it('targets ES2019: no optional chaining or nullish coalescing survives', () => {
    for (const f of ['s.js', 'a.js', 'f.js']) {
      expect(read(f), f).not.toMatch(/\?\?|\?\./);
    }
  });

  it('the ESM builds export the entry points with the core bundled in', () => {
    expect(read('esm/index.js')).toMatch(/export\s*\{[^}]*createTracker/);
    expect(read('esm/autocapture.js')).toMatch(/export\s*\{[^}]*createAutocapture/);
    expect(read('esm/forms.js')).toMatch(/export\s*\{[^}]*createForms/);
    for (const f of ['esm/index.js', 'esm/autocapture.js', 'esm/forms.js']) {
      expect(read(f), f).not.toMatch(/from\s*["']@wrapt\//);
    }
  });
});
