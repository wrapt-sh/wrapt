import { describe, expect, it } from 'vitest';
import { renderApp } from '../render-app';

describe('loops routes (AG7b B1, D3)', () => {
  it('mounts the three module routes in the generated tree', async () => {
    const { router } = await renderApp('/', { routeTree: 'real' });
    const paths = Object.keys(router.routesByPath);
    for (const expected of ['/loops', '/loops/$key', '/loops/$key/runs/$run']) {
      expect(paths).toContain(expected);
    }
  });
});
