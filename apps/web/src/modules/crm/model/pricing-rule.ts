import type { CatalogPrice, CountedField, PricingOffer, PricingRule } from '../pricing-api';
import type { CustomFieldDefinition } from '../types';

/** The pure parts of a pipeline's pricing rule that its settings and the CRM's setup share. */

/** The rule of a pipeline that has none yet: manual, so nothing is priced from Stripe. */
export const NO_RULE: PricingRule = {
  mode: 'manual',
  unit_label: 'unit',
  unit_label_plural: 'units',
};

/** A field a quantity can count. */
export interface CountableField {
  entity: 'company' | 'deal';
  key: string;
  label: string;
}

/** The company and deal fields that hold whole numbers: the server refuses any other counted field. */
export const countableFields = (fields: readonly CustomFieldDefinition[]): CountableField[] =>
  fields.flatMap((f) => {
    const whole =
      f.type === 'number' &&
      typeof f.options === 'object' &&
      f.options !== null &&
      (f.options as { integer?: unknown }).integer === true;
    return whole && (f.entity === 'company' || f.entity === 'deal')
      ? [{ entity: f.entity, key: f.key, label: f.label }]
      : [];
  });

/** Whether somebody chose something in the rule: a new pipeline types its values and offers nothing. */
export const isRuleSet = (rule: PricingRule | undefined): boolean =>
  rule !== undefined &&
  (rule.mode === 'stripe' ||
    (rule.offer ?? []).length > 0 ||
    (rule.counted_field ?? null) !== null);

/** A Stripe product with prices a deal can use. */
export interface OfferedProduct {
  id: string;
  name: string;
  /** How many of its prices a deal can use. */
  prices: number;
}

/** The products of the prices that can be offered, by name. */
export function productsOf(prices: readonly CatalogPrice[]): OfferedProduct[] {
  const byId = new Map<string, OfferedProduct>();
  for (const price of prices) {
    if ((price.not_offered ?? null) !== null) continue;
    const known = byId.get(price.product_id);
    byId.set(price.product_id, {
      id: price.product_id,
      name: price.product_name,
      prices: (known?.prices ?? 0) + 1,
    });
  }
  return [...byId.values()].sort((a, b) => a.name.localeCompare(b.name));
}

/**
 * The rule that offers whole products, later prices included. What was set in the settings before
 * stays: a product that was offered price by price keeps its prices, and so do products that
 * cannot be listed now.
 */
export function offerProducts(
  saved: PricingRule,
  listed: readonly OfferedProduct[],
  chosen: ReadonlySet<string>,
  counted: CountedField | null,
): PricingRule {
  const before = saved.offer ?? [];
  const isListed = (id: string) => listed.some((p) => p.id === id);
  const offer: PricingOffer[] = [
    ...before.filter((o) => chosen.has(o.product_id) || !isListed(o.product_id)),
    ...listed
      .filter((p) => chosen.has(p.id) && !before.some((o) => o.product_id === p.id))
      .map((p) => ({ product_id: p.id })),
  ];
  return { ...saved, mode: 'stripe', offer, counted_field: counted };
}
