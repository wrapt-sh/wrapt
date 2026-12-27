import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const source = readFileSync(join(import.meta.dirname, '..', 'src', 'boot', 'boot.ts'), 'utf8');

// The sign-in pages (PublicApp and its child pages, the passkey step-up card) are for people
// without a session; a signed-in person must not download them with the entry chunk. The
// build-based guard is budgets.json `mustBeLazy`; this test catches the import before a build.
describe('boot.ts keeps the sign-in pages out of the entry chunk', () => {
  it('imports neither PublicApp nor PasskeyConfirmPage statically', () => {
    const paths = [...source.matchAll(/^import\s[^;]*?from\s*'([^']+)';/gm)].map((m) => m[1] ?? '');
    expect(paths.length).toBeGreaterThan(0);
    expect(paths.filter((path) => /PublicApp|PasskeyConfirmPage/.test(path))).toEqual([]);
  });

  it('loads both with a dynamic import and reads the paths from the leaf module', () => {
    expect(source).toMatch(/import\('@\/shell\/onboarding\/public\/PublicApp'\)/);
    expect(source).toMatch(/import\('@\/shell\/onboarding\/public\/PasskeyConfirmPage'\)/);
    expect(source).toMatch(/from '@\/shell\/onboarding\/public\/public-paths'/);
  });
});
