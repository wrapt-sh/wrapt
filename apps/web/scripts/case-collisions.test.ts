import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

const repoRoot = resolve(import.meta.dirname, '..', '..', '..');
const SOURCE = /\.(ts|tsx|js|jsx|mts|mjs)$/;

describe('source file names on case-insensitive file systems', () => {
  it('has no two source files whose extensionless paths differ only by case', () => {
    const tracked = execFileSync('git', ['ls-files', '-z', '--', 'apps', 'packages'], {
      cwd: repoRoot,
      encoding: 'utf8',
      maxBuffer: 64 * 1024 * 1024,
    })
      .split('\0')
      .filter((f) => SOURCE.test(f));

    const byStem = new Map<string, string[]>();
    for (const file of tracked) {
      const key = file.replace(SOURCE, '').toLowerCase();
      byStem.set(key, [...(byStem.get(key) ?? []), file]);
    }
    const collisions = [...byStem.values()]
      .filter((files) => files.length > 1)
      .map((files) => `${files.join(' and ')} collide on a case-insensitive disk`);

    expect(collisions).toEqual([]);
  });
});
