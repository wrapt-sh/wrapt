import { describe, expect, it } from 'vitest';
import manifest from './manifest';

describe('Product manifest (DT6a E2, DT6b I5a)', () => {
  it('is the product module: top menu after Web, base path, gate and icon', () => {
    expect(manifest).toMatchObject({
      id: 'product',
      label: 'Product',
      icon: 'product',
      basePath: '/product',
      nav: { placement: 'top' },
    });
    expect(manifest.gate).toEqual({ feature: 'product.enabled' });
  });

  it('declares the MET ref with a chip glyph, hover card, peek and a metric search row', () => {
    expect(manifest.refs).toHaveLength(1);
    const [ref] = manifest.refs;
    expect(ref).toMatchObject({ prefix: 'MET', kind: 'metric', collection: 'metrics' });
    expect(ref.ChipIcon).toBeDefined();
    expect(ref.HoverCard).toBeDefined();
    expect(ref.Peek).toBeDefined();
    expect(Object.keys(manifest.search)).toEqual(['metric']);
  });

  it('routes a MET ref to the metric page and keys its entity query by the convention', () => {
    const [ref] = manifest.refs;
    expect((ref.route as (r: string) => unknown)('MET-4')).toEqual({
      to: '/product/metrics/$key',
      params: { key: 'MET-4' },
    });
    expect(ref.entityQuery('MET-4').queryKey).toEqual(['product', 'entity', 'MET-4']);
  });
});
