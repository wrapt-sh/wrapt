import { execFileSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { runInNewContext } from 'node:vm';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

const root = join(import.meta.dirname, '..');
let out = '';
const read = (f: string): string => readFileSync(join(out, f), 'utf8');

beforeAll(() => {
  out = mkdtempSync(join(tmpdir(), 'hxf-build-'));
  execFileSync('node', [join(root, 'scripts', 'build.mjs'), '--out', out], { stdio: 'pipe' });
}, 60_000);
afterAll(() => {
  rmSync(out, { recursive: true, force: true });
});

describe('build', () => {
  it('writes every artefact', () => {
    for (const f of ['x.js', 'sx.js', 'esm/index.js'])
      expect(existsSync(join(out, f)), f).toBe(true);
  });

  it('the IIFE bundles have no import or require and no unreplaced process.env', () => {
    for (const f of ['x.js', 'sx.js']) {
      const src = read(f);
      expect(src, f).not.toMatch(/(^|[^\w$.])import\s*[({"'*]/);
      expect(src, f).not.toMatch(/\brequire\s*\(/);
      expect(src, f).not.toMatch(/^\s*export\s/m);
      expect(src, f).not.toContain('process.env');
    }
  });

  it('targets ES2019: no optional chaining or nullish coalescing survives', () => {
    for (const f of ['x.js', 'sx.js']) expect(read(f), f).not.toMatch(/\?\?|\?\./);
  });

  it('the ESM build exports createFlagsModule with the engine bundled in', () => {
    expect(read('esm/index.js')).toMatch(/export\s*\{[^}]*createFlagsModule/);
    expect(read('esm/index.js')).not.toMatch(/from\s*["']@wrapt\//);
  });

  it('x.js loads in a bare browser-like context and queues the module on hxq', () => {
    const ctx: Record<string, unknown> = {
      document: {
        documentElement: { classList: { add() {}, remove() {} } },
        head: { appendChild() {} },
        createElement: () => ({ setAttribute() {} }),
        addEventListener() {},
        querySelectorAll: () => [],
        readyState: 'complete',
        cookie: '',
        visibilityState: 'visible',
      },
      location: { search: '', protocol: 'https:' },
    };
    ctx.self = ctx;
    ctx.globalThis = ctx;
    ctx.window = ctx;
    runInNewContext(read('x.js'), ctx);
    const q = ctx.hxq as { 0: ['use', { name: string; api: object }] };
    expect(q[0][0]).toBe('use');
    expect(q[0][1].name).toBe('flags');
    expect(Object.keys(q[0][1].api).sort()).toEqual(
      ['getValue', 'getVariant', 'isOn', 'ready', 'setAttributes', 'stats', 'track'].sort(),
    );
  });

  it('sx.js installs hx and hx.flags in one file', () => {
    const doc = {
      documentElement: { classList: { add() {}, remove() {} } },
      head: { appendChild() {} },
      createElement: () => ({ setAttribute() {} }),
      addEventListener() {},
      removeEventListener() {},
      querySelectorAll: () => [],
      querySelector: () => null,
      readyState: 'complete',
      cookie: '',
      referrer: '',
      title: '',
      visibilityState: 'visible',
      currentScript: null,
    };
    const ctx: Record<string, unknown> = {
      document: doc,
      location: {
        search: '',
        protocol: 'https:',
        href: 'https://example.test/',
        hostname: 'example.test',
      },
      navigator: { language: 'en' },
      history: { pushState() {}, replaceState() {} },
      addEventListener() {},
      removeEventListener() {},
      console,
      TextEncoder,
      TextDecoder,
      URL,
      URLSearchParams,
      setTimeout: () => 0,
      clearTimeout() {},
    };
    ctx.self = ctx;
    ctx.globalThis = ctx;
    ctx.window = ctx;
    runInNewContext(read('sx.js'), ctx);
    const hx = ctx.hx as { flags?: { isOn(k: string): boolean }; track: unknown };
    expect(typeof hx.track).toBe('function');
    expect(hx.flags?.isOn('anything')).toBe(false);
  });
});
