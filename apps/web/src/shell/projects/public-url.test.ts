import { afterEach, describe, expect, it } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import { toPublicPath } from './public-url';
import { initProjects, resetProjects, setCommittedSlug } from './store';

const MODULES = ['/tasks', '/revenue'];

afterEach(() => {
  resetProjects();
});

describe('toPublicPath', () => {
  it('is the path itself while projects are off', () => {
    initProjects({ ...mockBootstrap, isolation: false });
    expect(toPublicPath('/revenue/customers/c-1?x=1#h', MODULES)).toBe(
      '/revenue/customers/c-1?x=1#h',
    );
  });

  it('adds the committed project to a module path, keeping search and hash', () => {
    initProjects({ ...mockBootstrap, isolation: true });
    setCommittedSlug('halcyon');
    expect(toPublicPath('/revenue/customers/c-1?x=1#h', MODULES)).toBe(
      '/halcyon/revenue/customers/c-1?x=1#h',
    );
  });
});
