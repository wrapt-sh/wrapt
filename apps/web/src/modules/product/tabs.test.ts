import { describe, expect, it } from 'vitest';
import { PRODUCT_TABS } from './tabs';

describe('Product tabs (DT6b I5a, PRD-07 §6)', () => {
  it('keeps PRD-07 order and puts Workspaces after Retention and Explore and Catalog before Changes, as path segments', () => {
    expect(PRODUCT_TABS.map((t) => [t.id, t.to])).toEqual([
      ['metrics', '/product'],
      ['funnels', '/product/funnels'],
      ['retention', '/product/retention'],
      ['workspaces', '/product/workspaces'],
      ['explore', '/product/explore'],
      ['catalog', '/product/catalog'],
      ['changes', '/product/changes'],
    ]);
  });
});
