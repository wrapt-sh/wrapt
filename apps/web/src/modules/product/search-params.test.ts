import { describe, expect, it } from 'vitest';
import { productSearchSchema } from './search-params';

describe('Product analytics search params (DT6a E2, ADR-0026)', () => {
  it('parses every field with a catch', () => {
    expect(productSearchSchema.parse({})).toEqual({});
    expect(productSearchSchema.parse({ range: 12 })).toEqual({});
    expect(productSearchSchema.parse({ range: 7, grain: 3 })).toEqual({});
    expect(productSearchSchema.parse({ range: 52, grain: 'month' })).toEqual({
      range: 52,
      grain: 'month',
    });
  });

  it('reads the catalog filters and the explore mode, and drops what does not fit', () => {
    expect(
      productSearchSchema.parse({ q: 'rate', status: 'draft', source: 'web', tag: 'growth' }),
    ).toEqual({ q: 'rate', status: 'draft', source: 'web', tag: 'growth' });
    expect(productSearchSchema.parse({ status: 'open', source: 'x', q: '' })).toEqual({});
    expect(productSearchSchema.parse({ mode: 'breakdown' })).toEqual({ mode: 'breakdown' });
    expect(productSearchSchema.parse({ mode: 'trend' })).toEqual({});
    expect(productSearchSchema.parse({ mode: 'funnel' })).toEqual({});
  });

  it('reads the Metrics filters, the funnel drop-off step and the Explore series (DT6b I5b)', () => {
    expect(productSearchSchema.parse({ filter: ['account.plan:eq:team'] })).toEqual({
      filter: ['account.plan:eq:team'],
    });
    expect(productSearchSchema.parse({ filter: [] })).toEqual({});
    expect(productSearchSchema.parse({ filter: 'x' })).toEqual({});
    expect(productSearchSchema.parse({ dropoff: '2' })).toEqual({ dropoff: 2 });
    expect(productSearchSchema.parse({ dropoff: 0 })).toEqual({});
    expect(
      productSearchSchema.parse({ series: ['A|repo_connected|count|'], formula: 'A / B' }),
    ).toEqual({ series: ['A|repo_connected|count|'], formula: 'A / B' });
  });
});
