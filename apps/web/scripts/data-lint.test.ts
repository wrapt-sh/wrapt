import { join } from 'node:path';
import { ESLint } from 'eslint';
import { beforeAll, describe, expect, it } from 'vitest';

const fixtureRoot = join(import.meta.dirname, 'fixtures', 'data-lint');

/** ADR-0021 §1 (plan D5): no inline `queryKey` array outside `src/data/queries.ts` and tests. */
describe('inline queryKey lint rule', () => {
  let results: Map<string, ESLint.LintResult>;

  beforeAll(async () => {
    const eslint = new ESLint({ cwd: fixtureRoot });
    const all = await eslint.lintFiles(['src']);
    results = new Map(all.map((r) => [r.filePath.slice(fixtureRoot.length + 1), r]));
  }, 120_000);

  const ruleIds = (file: string) => {
    const result = results.get(file);
    if (!result) throw new Error(`Not linted: ${file}`);
    return result.messages.filter((m) => m.severity === 2).map((m) => m.ruleId);
  };

  it('rejects an inline queryKey array in a shell file', () => {
    expect(ruleIds('src/shell/lint-inline-key.ts')).toEqual(['no-restricted-syntax']);
  });

  it('rejects an inline queryKey array in a module file', () => {
    expect(ruleIds('src/modules/demo/lint-inline-key.tsx')).toEqual(['no-restricted-syntax']);
  });

  it('allows a key built by a helper, and other arrays', () => {
    expect(ruleIds('src/shell/ok-helper-key.ts')).toEqual([]);
  });

  it('allows src/data/queries.ts', () => {
    expect(ruleIds('src/data/queries.ts')).toEqual([]);
  });

  it('allows tests, src/test and stories', () => {
    expect(ruleIds('src/shell/inline-key.test.ts')).toEqual([]);
    expect(ruleIds('src/test/helper.ts')).toEqual([]);
    expect(ruleIds('src/shell/Thing.stories.tsx')).toEqual([]);
  });
});
