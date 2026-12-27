import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { blockingFailures, main, runModuleCheck } from './module-check.ts';

const webRoot = resolve(import.meta.dirname, '..');
const fixture = (name: string) => join(import.meta.dirname, 'fixtures', 'modules-check', name);

describe('module-check', { timeout: 60_000 }, () => {
  it('passes a conforming app and reports each module size', async () => {
    const result = await runModuleCheck(fixture('ok'));
    expect(result.failures).toEqual([]);
    expect(result.checked).toEqual(['tasks', 'notes']);
    expect(result.sizes.tasks).toBeGreaterThan(0);
    expect(result.sizes.tasks).toBeLessThan(3000);
  });

  it('fails a manifest over 3 KB gzip and names the module and the size', async () => {
    const { failures } = await runModuleCheck(fixture('big'));
    expect(failures).toHaveLength(1);
    expect(failures[0]).toMatchObject({ module: 'tasks', rule: 'size' });
    expect(failures[0]?.message).toMatch(/\d+\.\d+ KB gzip.*3 KB/);
  });

  it('keeps lazy() imports out of the manifest size', async () => {
    const result = await runModuleCheck(fixture('lazy'));
    expect(result.failures).toEqual([]);
  });

  it('fails a ref without Peek, HoverCard or a search row, naming the prefix', async () => {
    const { failures } = await runModuleCheck(fixture('ref-missing'));
    expect(failures.map((f) => f.message).sort()).toEqual([
      'ref "T" has no HoverCard',
      'ref "T" has no Peek',
      'ref "T" has no search row for kind "task"',
    ]);
    expect(failures.every((f) => f.module === 'tasks' && f.rule === 'refs')).toBe(true);
  });

  it('fails a route file without validateSearch, naming the file', async () => {
    const { failures } = await runModuleCheck(fixture('route-missing'));
    expect(failures).toHaveLength(1);
    expect(failures[0]).toMatchObject({ module: 'tasks', rule: 'routes' });
    expect(failures[0]?.message).toContain('routes/board.ts');
    expect(failures[0]?.message).toContain('validateSearch');
  });

  it('fails inbox keys that do not match <module>.<type>', async () => {
    const { failures } = await runModuleCheck(fixture('inbox-bad'));
    expect(failures.map((f) => f.rule)).toEqual(['inbox', 'inbox', 'inbox']);
    expect(failures.map((f) => f.message).join('\n')).toMatch(
      /"notes\.assigned".*"tasks\.Bad".*"tasks"/s,
    );
  });

  it('checks a plugin web folder under plugins/<id>/web like a first-party module', async () => {
    const root = fixture('plugin');
    const result = await runModuleCheck(root, { pluginsDir: join(root, 'plugins') });
    expect(result.failures).toEqual([]);
    expect(result.checked).toEqual(['acme']);
    expect(result.sizes.acme).toBeGreaterThan(0);
  });

  it('fails a plugin route file without validateSearch, naming the file', async () => {
    const root = fixture('plugin-bad');
    const { failures } = await runModuleCheck(root, { pluginsDir: join(root, 'plugins') });
    expect(failures).toHaveLength(1);
    expect(failures[0]).toMatchObject({ module: 'acme', rule: 'routes' });
    expect(failures[0]?.message).toContain('plugins/acme/web/routes/board.ts');
  });

  it('checks one module when named', async () => {
    const result = await runModuleCheck(fixture('ok'), { only: 'notes' });
    expect(result.checked).toEqual(['notes']);
    await expect(runModuleCheck(fixture('ok'), { only: 'nope' })).rejects.toThrow(/nope/);
  });

  it('writes the manifest index with --index', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'module-check-'));
    try {
      const file = join(dir, 'index.json');
      const code = await main([`--index`, file], fixture('ok'));
      expect(code).toBe(0);
      expect(JSON.parse(readFileSync(file, 'utf8'))).toEqual({
        modules: [
          {
            id: 'tasks',
            prefixes: ['T'],
            inbox: [
              { type: 'tasks.assigned', renderer: true },
              { type: 'tasks.due_soon', renderer: true },
            ],
            proposals: [{ kind: 'tasks.create', renderer: true }],
          },
          { id: 'notes', prefixes: [], inbox: [], proposals: [] },
        ],
      });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('counts a size overrun as reported, not blocking, and keeps structural rules blocking', async () => {
    const big = await runModuleCheck(fixture('big'));
    expect(big.failures.map((f) => f.rule)).toEqual(['size']);
    expect(blockingFailures(big.failures)).toEqual([]);
    const refs = await runModuleCheck(fixture('ref-missing'));
    expect(blockingFailures(refs.failures).length).toBeGreaterThan(0);
  });

  it('reports a manifest over 3 KB without blocking', async () => {
    const warnings: string[] = [];
    const original = console.warn;
    console.warn = (line: unknown) => void warnings.push(String(line));
    try {
      expect(await main([], fixture('big'))).toBe(0);
    } finally {
      console.warn = original;
    }
    expect(warnings.join('\n')).toMatch(/tasks: size \(not blocking\)/);
  });

  it('exits 1 with one line per failure', async () => {
    const lines: string[] = [];
    const original = console.error;
    console.error = (line: unknown) => void lines.push(String(line));
    try {
      expect(await main([], fixture('ref-missing'))).toBe(1);
    } finally {
      console.error = original;
    }
    expect(lines).toHaveLength(3);
    expect(lines.every((l) => l.startsWith('module-check: tasks: refs:'))).toBe(true);
  });

  // D17: CI enforces the rules on the app's own modules through this test.
  it("passes the app's own modules", async () => {
    const result = await runModuleCheck(webRoot);
    expect(blockingFailures(result.failures)).toEqual([]);
    expect(result.checked).toContain('tasks');
  });
});
