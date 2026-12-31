import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, mkdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { hashOf, inlineScripts, main } from './csp-hash.ts';

const root = resolve(import.meta.dirname, '..');

describe('inlineScripts and hashOf', () => {
  it('extracts inline script bodies and skips scripts with src', () => {
    const html = `<script>var a = 1;</script><script type="module" src="/x.js"></script>
      <script data-x="1">var b = 2;</script>`;
    expect(inlineScripts(html)).toEqual(['var a = 1;', 'var b = 2;']);
  });

  it('hashes the exact body as a CSP sha256 source', () => {
    const body = 'var a = 1;';
    const expected = `'sha256-${createHash('sha256').update(body).digest('base64')}'`;
    expect(hashOf(body)).toBe(expected);
  });
});

describe('main --check', () => {
  let dir: string;
  const write = (rel: string, data: string) => {
    mkdirSync(join(dir, rel, '..'), { recursive: true });
    writeFileSync(join(dir, rel), data);
  };
  const run = (args: string[]) => {
    const lines: string[] = [];
    const code = main(args, dir, (l) => lines.push(l));
    return { code, out: lines.join('\n') };
  };
  const csp = (...hashes: string[]) => JSON.stringify({ 'script-src': hashes });

  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), 'csp-'));
  });
  afterEach(() => {
    rmSync(dir, { recursive: true, force: true });
  });

  it('passes for the real index.html and csp.json', () => {
    const lines: string[] = [];
    expect(main(['--check'], root, (l) => lines.push(l))).toBe(0);
    const html = readFileSync(join(root, 'index.html'), 'utf8');
    expect(inlineScripts(html).length).toBeGreaterThan(0);
  });

  it('passes when every inline script hash is recorded', () => {
    write('index.html', '<script>var a = 1;</script>');
    write('csp.json', csp(hashOf('var a = 1;')));
    expect(run(['--check']).code).toBe(0);
  });

  it('fails for a modified copy of index.html', () => {
    write('index.html', '<script>var a = 2;</script>');
    write('csp.json', csp(hashOf('var a = 1;')));
    const { code, out } = run(['--check']);
    expect(code).toBe(1);
    expect(out).toMatch(/not in csp\.json/);
  });

  it('fails for a stale csp.json entry', () => {
    write('index.html', '<script>var a = 1;</script>');
    write('csp.json', csp(hashOf('var a = 1;'), hashOf('old script')));
    const { code, out } = run(['--check']);
    expect(code).toBe(1);
    expect(out).toMatch(/stale/);
  });

  const headers = (...hashes: string[]) =>
    JSON.stringify({ content_security_policy: { 'script-src': ["'self'", ...hashes] } });

  it('--dist reads dist/index.html', () => {
    write('index.html', '<script>var a = 1;</script>');
    write('dist/index.html', '<script>var built = 1;</script>');
    write('dist/security-headers.json', headers(hashOf('var a = 1;')));
    write('csp.json', csp(hashOf('var a = 1;')));
    expect(run(['--check']).code).toBe(0);
    expect(run(['--check', '--dist']).code).toBe(1);
  });

  it('--dist reads the folder named after it', () => {
    write('dist/index.html', '<script>var a = 1;</script>');
    write('dist-core/index.html', '<script>var built = 1;</script>');
    write('csp.json', csp(hashOf('var a = 1;')));
    write('dist/security-headers.json', headers(hashOf('var a = 1;')));
    write('dist-core/security-headers.json', headers(hashOf('var a = 1;')));
    expect(run(['--check', '--dist']).code).toBe(0);
    expect(run(['--check', '--dist', 'dist-core']).code).toBe(1);
  });

  it('--dist wants the policy of the build to allow its inline blocks and nothing else', () => {
    const map = '{"imports":{"react":"/assets/react.js"}}';
    write('csp.json', csp(hashOf('var a = 1;')));
    write('dist/index.html', `<script type="importmap">${map}</script><script>var a = 1;</script>`);
    write('dist/security-headers.json', headers(hashOf('var a = 1;'), hashOf(map)));
    expect(run(['--check', '--dist'])).toMatchObject({ code: 0 });

    write('dist/security-headers.json', headers(hashOf('var a = 1;')));
    expect(run(['--check', '--dist']).out).toMatch(/does not allow the inline block/);

    write('dist/security-headers.json', headers(hashOf('var a = 1;'), hashOf(map), hashOf('x')));
    expect(run(['--check', '--dist']).out).toMatch(/the page has no such block/);
  });

  it('fails when the HTML file is missing', () => {
    write('csp.json', csp());
    expect(run(['--check']).code).toBe(1);
  });
});
