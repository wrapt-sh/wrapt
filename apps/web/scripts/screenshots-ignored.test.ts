import { execFileSync } from 'node:child_process';
import { describe, expect, it } from 'vitest';

const git = (...args: string[]) =>
  execFileSync('git', args, { cwd: import.meta.dirname, encoding: 'utf8' });

describe('failure screenshots', () => {
  it('are never tracked', () => {
    const tracked = git('ls-files', '--full-name', '--', ':/')
      .split('\n')
      .filter((f) => f.includes('__screenshots__'));
    expect(tracked).toEqual([]);
  });

  it('are ignored under apps/web', () => {
    expect(() =>
      git('check-ignore', '-q', '../src/shell/palette/__screenshots__/x.browser.test.tsx/a.png'),
    ).not.toThrow();
  });
});
