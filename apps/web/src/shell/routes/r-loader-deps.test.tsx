import { waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import type { RefResolver } from '../refs/types';

describe('/r/$ loader dependencies', () => {
  it('a change of ?t= alone runs the loader again', async () => {
    const base = createFixtureServices({ role: 'admin' });
    const resolve = vi.fn(base.refs.resolve);
    const refs: RefResolver = { resolve };
    // An unknown prefix goes through the resolver; the mock answers "not found".
    const { router } = await renderLinks(() => null, {
      services: { ...base, refs },
      url: '/r/ZZ-9?t=1',
    });
    await waitFor(() => {
      expect(resolve).toHaveBeenCalledTimes(1);
    });
    await router.navigate({ to: '/r/$', params: { _splat: 'ZZ-9' }, search: { t: 2 } } as never);
    await waitFor(() => {
      expect(resolve).toHaveBeenCalledTimes(2);
    });
  });
});
