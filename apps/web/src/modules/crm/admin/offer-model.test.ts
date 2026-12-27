import { describe, expect, it } from 'vitest';
import type { CatalogPrice, PricingOffer } from '../pricing-api';
import { isQuantityOne, setQuantityOne, togglePrice, toggleProduct } from './offer-model';

// Local fixtures: a module may not import `src/mocks` (depcruise `module-allowed-targets`).
// The offer model reads only the price and product ids and the price type.
const base: CatalogPrice = {
  source_key: 'stripe:main',
  price_id: '',
  product_id: '',
  product_name: '',
  currency: 'USD',
  billing_scheme: 'per_unit',
  tiers: [],
  price_type: 'recurring',
  active: true,
  currencies: ['USD'],
  snapshot_hash: 'fixture',
};
const FIXTURES: Record<string, CatalogPrice> = {
  price_seat_month: {
    ...base,
    price_id: 'price_seat_month',
    product_id: 'prod_seats',
    product_name: 'Seats',
  },
  price_onboarding: {
    ...base,
    price_id: 'price_onboarding',
    product_id: 'prod_services',
    product_name: 'Services',
    price_type: 'one_time',
  },
};

const price = (id: string): CatalogPrice => {
  const found = FIXTURES[id];
  if (!found) throw new Error(`no fixture price ${id}`);
  return found;
};

describe('offer model: one-time prices count one unit', () => {
  it('ticking a one-time price offers it as one unit, a recurring price per counted unit', () => {
    const onboarding = price('price_onboarding');
    const seat = price('price_seat_month');
    const one = togglePrice([], onboarding, [onboarding]);
    expect(one).toEqual([
      { product_id: onboarding.product_id, price_id: onboarding.price_id, quantity_one: true },
    ]);
    expect(isQuantityOne(one, onboarding)).toBe(true);
    const per = togglePrice([], seat, [seat]);
    expect(per[0]?.quantity_one).toBe(false);
  });

  it('ticking a product keeps its one-time prices at one unit while the others follow the product entry', () => {
    const seat = price('price_seat_month');
    const oneTime: CatalogPrice = { ...price('price_onboarding'), product_id: seat.product_id };
    const next = toggleProduct([], seat.product_id, [seat, oneTime]);
    expect(next).toContainEqual<PricingOffer>({
      product_id: seat.product_id,
      quantity_one: false,
    });
    expect(next).toContainEqual<PricingOffer>({
      product_id: seat.product_id,
      price_id: oneTime.price_id,
      quantity_one: true,
    });
    expect(isQuantityOne(next, oneTime)).toBe(true);
    expect(isQuantityOne(next, seat)).toBe(false);
  });

  it('splitting a whole-product entry into prices keeps one-time prices at one unit', () => {
    const seat = price('price_seat_month');
    const oneTime: CatalogPrice = { ...price('price_onboarding'), product_id: seat.product_id };
    const whole: PricingOffer[] = [{ product_id: seat.product_id, quantity_one: false }];
    const next = setQuantityOne(whole, seat, true, [seat, oneTime]);
    expect(isQuantityOne(next, seat)).toBe(true);
    expect(isQuantityOne(next, oneTime)).toBe(true);
  });
});
