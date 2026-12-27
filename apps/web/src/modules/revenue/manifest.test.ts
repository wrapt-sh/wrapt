import { describe, expect, it } from 'vitest';
import manifest from './manifest';

describe('Revenue manifest (DT7c-b S1)', () => {
  it('is a top-menu module at /revenue with no refs (customers are stripe:<source>:<cus>)', () => {
    expect(manifest).toMatchObject({
      id: 'revenue',
      label: 'Revenue',
      icon: 'revenue',
      basePath: '/revenue',
      nav: { placement: 'top' },
    });
    expect(Object.hasOwn(manifest, 'refs')).toBe(false);
  });
});
