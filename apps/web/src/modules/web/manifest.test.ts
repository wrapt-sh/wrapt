import { describe, expect, it } from 'vitest';
import manifest from './manifest';

describe('Web manifest (DT5a A9)', () => {
  it('is the web module: top menu, base path, gate and icon', () => {
    expect(manifest).toMatchObject({
      id: 'web',
      label: 'Web',
      icon: 'web',
      basePath: '/web',
      nav: { placement: 'top' },
    });
    expect(manifest.gate).toEqual({ feature: 'web.enabled' });
  });
});
