import { describe, expect, it } from 'vitest';

import { isAllowedNavigatePath } from './navigate.ts';

describe('isAllowedNavigatePath', () => {
  it.each(['/', '/tasks/T-1', '/plugins/x/panels/y', '/notes/N-2?tab=a#top', '/a%20b'])(
    'accepts %j',
    (path) => {
      expect(isAllowedNavigatePath(path)).toBe(true);
    },
  );

  it.each([
    'https://x',
    '//evil.example',
    'javascript:alert(1)',
    '/a/../b',
    '/a\\b',
    '/%2e%2e/x',
    '/%2E%2E',
    '/a/..?x=1',
    '/%2f%2fevil.example',
    '/%5cevil',
    '/%zz',
    '',
    ' /x',
    '/x\n',
    '/x\u0000y',
    'tasks/T-1',
    `/${'a'.repeat(512)}`,
  ])('rejects %j', (path) => {
    expect(isAllowedNavigatePath(path)).toBe(false);
  });

  it('accepts a path of exactly 512 characters', () => {
    expect(isAllowedNavigatePath(`/${'a'.repeat(511)}`)).toBe(true);
  });

  it('rejects values that are not strings', () => {
    expect(isAllowedNavigatePath(undefined)).toBe(false);
    expect(isAllowedNavigatePath(42)).toBe(false);
    expect(isAllowedNavigatePath(null)).toBe(false);
  });
});
