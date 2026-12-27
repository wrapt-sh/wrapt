import { describe, expect, it } from 'vitest';
import type { CatalogPrice, PricingRule } from '../pricing-api';
import type { CustomFieldDefinition } from '../types';
import { countableFields, isRuleSet, NO_RULE, offerProducts, productsOf } from './pricing-rule';

const price = (id: string, product: string, notOffered: string | null = null) =>
  ({
    price_id: id,
    product_id: `prod_${product}`,
    product_name: product,
    not_offered: notOffered,
  }) as unknown as CatalogPrice;

const field = (entity: string, key: string, options: object, type = 'number') =>
  ({ entity, key, label: key, type, options }) as unknown as CustomFieldDefinition;

describe('the products of a catalog', () => {
  it('are listed by name with the prices a deal can use', () => {
    expect(
      productsOf([
        price('p1', 'Seats'),
        price('p2', 'Seats'),
        price('p3', 'Seats', 'metered'),
        price('p4', 'Plans'),
        price('p5', 'Old', 'inactive'),
      ]),
    ).toEqual([
      { id: 'prod_Plans', name: 'Plans', prices: 1 },
      { id: 'prod_Seats', name: 'Seats', prices: 2 },
    ]);
  });
});

describe('the fields a quantity can count', () => {
  it('are the whole numbers of companies and deals', () => {
    expect(
      countableFields([
        field('company', 'seats', { integer: true }),
        field('deal', 'sites', { integer: true }),
        field('person', 'age', { integer: true }),
        field('company', 'score', { integer: false }),
        field('company', 'tier', {}, 'text'),
      ]),
    ).toEqual([
      { entity: 'company', key: 'seats', label: 'seats' },
      { entity: 'deal', key: 'sites', label: 'sites' },
    ]);
  });
});

describe('whether somebody set the rule', () => {
  it.each<[string, PricingRule | undefined, boolean]>([
    ['no rule', undefined, false],
    ['the rule of a new pipeline', NO_RULE, false],
    ['Stripe', { ...NO_RULE, mode: 'stripe' }, true],
    ['an offer kept for later', { ...NO_RULE, offer: [{ product_id: 'prod_a' }] }, true],
    ['a counted field', { ...NO_RULE, counted_field: { entity: 'deal', key: 'sites' } }, true],
  ])('%s: %s', (_, rule, set) => {
    expect(isRuleSet(rule)).toBe(set);
  });
});

describe('offering whole products', () => {
  const listed = productsOf([price('p1', 'A'), price('p2', 'B'), price('p3', 'C')]);

  it('adds the chosen ones and takes away those that are not chosen any more', () => {
    const saved: PricingRule = {
      ...NO_RULE,
      unit_label: 'seat',
      offer: [{ product_id: 'prod_A' }, { product_id: 'prod_B' }],
    };
    expect(offerProducts(saved, listed, new Set(['prod_B', 'prod_C']), null)).toEqual({
      ...saved,
      mode: 'stripe',
      offer: [{ product_id: 'prod_B' }, { product_id: 'prod_C' }],
      counted_field: null,
    });
  });

  it('keeps what the settings said about a price, and products that cannot be listed now', () => {
    const offer = [{ product_id: 'prod_A', price_ids: ['p1'] }, { product_id: 'prod_gone' }];
    const saved = { ...NO_RULE, offer } as PricingRule;
    expect(offerProducts(saved, listed, new Set(['prod_A']), null).offer).toEqual(offer);
  });
});
