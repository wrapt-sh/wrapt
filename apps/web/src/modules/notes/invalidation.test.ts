import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

/*
 * Every refresh in the Notes module goes through the SDK's `invalidateQueries`, which moves the
 * read epoch so a read already in flight is sent again. TanStack's own `invalidateQueries` would
 * let a stale response win (ADR-0021).
 */
function sources(dir: string): string[] {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) return sources(path);
    return /\.tsx?$/.test(name) && !/\.(test|stories)\.tsx?$/.test(name) ? [path] : [];
  });
}

describe('Notes invalidation', () => {
  it('never calls queryClient.invalidateQueries directly', () => {
    const offenders = sources(import.meta.dirname).filter((p) =>
      /queryClient\s*\.\s*invalidateQueries/.test(readFileSync(p, 'utf8')),
    );
    expect(offenders).toEqual([]);
  });

  it('no whole-module predicate on the notes key remains outside invalidation.ts', () => {
    const offenders = sources(import.meta.dirname).filter(
      (p) =>
        !p.endsWith('invalidation.ts') &&
        /queryKey\[0\]\s*===\s*'notes'/.test(readFileSync(p, 'utf8')),
    );
    expect(offenders).toEqual([]);
  });
});
