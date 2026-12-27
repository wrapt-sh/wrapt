import { moneyIn } from '../format';
import type { CatalogPrice, NotOffered, PricingOffer, PricingRule } from '../pricing-api';

/*
 * The pure parts of the admin pricing screen (CP2 T2, ADR-0111): which catalog prices a rule offers,
 * why a price cannot be offered, how a price reads in the table, and how a click changes the rule's
 * `offer` list. The web computes no value here; the catalog, the preview and the save are the
 * server's. An offer entry without `price_id` offers every eligible price of the product, later ones
 * included ("All eligible prices"); an entry with one is a single price. `quantity_one` is the
 * entry's: a price entry wins over its product's.
 */

/** The unit wording of the rule, for "per seat". */
export interface UnitLabels {
  unit: string;
  units: string;
}

/** The reason a price cannot be offered, as the table says it. */
export function reasonText(reason: NotOffered, currency: string): string {
  switch (reason) {
    case 'archived':
      return 'Archived in Stripe';
    case 'product_archived':
      return 'Its product is archived in Stripe';
    case 'metered':
      return 'Metered: there is no quantity to estimate';
    case 'custom_amount':
      return 'The customer chooses the amount';
    case 'no_price_in_currency':
      return `No ${currency} price; nothing is converted`;
    case 'tiers_unavailable':
      return `Its tiers are not available in ${currency}`;
    case 'one_time_excluded':
      return 'One-time prices are off for this pipeline';
  }
}

/**
 * Why `price` cannot be offered under `rule` (null: it can). The server names every reason except
 * the one the draft decides: whether one-time prices are on.
 */
export function whyNot(price: CatalogPrice, rule: PricingRule, currency: string): string | null {
  const reason = price.not_offered ?? null;
  if (reason !== null && reason !== 'one_time_excluded') return reasonText(reason, currency);
  if (price.price_type === 'one_time' && rule.include_one_time !== true)
    return reasonText('one_time_excluded', currency);
  return null;
}

/** The nickname, else the product and interval: never an id. */
export function priceName(price: CatalogPrice): string {
  if (price.nickname) return price.nickname;
  if (price.price_type === 'one_time') return `${price.product_name}, one time`;
  return `${price.product_name}, ${price.interval ?? 'month'}`;
}

const PER: Readonly<Record<string, string>> = { month: 'mo', year: 'yr', week: 'wk', day: 'day' };

/** `/ mo`, `/ yr`, `/ 3 mo`. */
function everyText(price: CatalogPrice): string {
  const word = PER[price.interval ?? 'month'] ?? '';
  const count = price.interval_count ?? 1;
  return `/ ${count > 1 ? `${String(count)} ` : ''}${word}`.trim();
}

/** How a price reads in the table: "$80 per seat / mo", "Volume $80 · $50 per seat / mo". */
export function priceText(price: CatalogPrice, labels: UnitLabels, quantityOne: boolean): string {
  const money = (decimal: string | null | undefined) =>
    moneyIn(Number(decimal ?? 0), price.currency);
  if (price.price_type === 'one_time') return `${money(price.unit_amount_decimal)} one time`;
  const every = everyText(price);
  const noAmount = price.unit_amount_decimal === null || price.unit_amount_decimal === undefined;
  if (price.billing_scheme !== 'tiered' && noAmount) return '–';
  if (price.billing_scheme === 'tiered') {
    const mode = price.tiers_mode === 'graduated' ? 'Graduated' : 'Volume';
    return `${mode} ${price.tiers.map((t) => money(t.unit_amount_decimal)).join(' · ')} per ${labels.unit} ${every}`;
  }
  const transform = price.transform_quantity;
  if (transform)
    return `${money(price.unit_amount_decimal)} per pack of ${String(transform.divide_by)} ${labels.units}, rounded ${transform.round} ${every}`;
  return quantityOne
    ? `${money(price.unit_amount_decimal)} ${every}`
    : `${money(price.unit_amount_decimal)} per ${labels.unit} ${every}`;
}

// ---- the offer list ---------------------------------------------------------------------------

const wholeProduct = (o: PricingOffer, productId: string) =>
  o.product_id === productId && (o.price_id === undefined || o.price_id === null);

const entryOf = (offer: readonly PricingOffer[], price: CatalogPrice) =>
  offer.find((o) => o.product_id === price.product_id && o.price_id === price.price_id);

/** Whether the rule offers the price: by its own entry or by its product's. */
export const isSelected = (offer: readonly PricingOffer[], price: CatalogPrice): boolean =>
  entryOf(offer, price) !== undefined || offer.some((o) => wholeProduct(o, price.product_id));

/** Whether the price counts one unit (a plan) instead of the counted field. */
export function isQuantityOne(offer: readonly PricingOffer[], price: CatalogPrice): boolean {
  const entry = entryOf(offer, price) ?? offer.find((o) => wholeProduct(o, price.product_id));
  return entry?.quantity_one === true;
}

/** Whether the product is offered as a whole (every eligible price, later ones included). */
export const offersWholeProduct = (offer: readonly PricingOffer[], productId: string): boolean =>
  offer.some((o) => wholeProduct(o, productId));

/** A one-time price is one amount, never per counted unit (the server multiplies by the entry's quantity basis). */
const isOneTime = (price: CatalogPrice): boolean => price.price_type === 'one_time';

/** A whole-product entry becomes one entry per eligible price, so one price can differ. */
function explicit(
  offer: readonly PricingOffer[],
  productId: string,
  eligible: readonly CatalogPrice[],
): PricingOffer[] {
  const whole = offer.find((o) => wholeProduct(o, productId));
  if (!whole) return [...offer];
  const kept = offer.filter((o) => !wholeProduct(o, productId));
  const added = eligible
    .filter((p) => !kept.some((o) => o.price_id === p.price_id))
    .map<PricingOffer>((p) => ({
      product_id: productId,
      price_id: p.price_id,
      quantity_one: isOneTime(p) || whole.quantity_one === true,
    }));
  return [...kept, ...added];
}

/** Ticks or unticks one price. `eligible` are the product's prices that can be offered. */
export function togglePrice(
  offer: readonly PricingOffer[],
  price: CatalogPrice,
  eligible: readonly CatalogPrice[],
): PricingOffer[] {
  const base = explicit(offer, price.product_id, eligible);
  return base.some((o) => o.price_id === price.price_id)
    ? base.filter((o) => o.price_id !== price.price_id)
    : [
        ...base,
        { product_id: price.product_id, price_id: price.price_id, quantity_one: isOneTime(price) },
      ];
}

/** Ticks all of a product's eligible prices (later ones too), or unticks every one of them. */
export function toggleProduct(
  offer: readonly PricingOffer[],
  productId: string,
  eligible: readonly CatalogPrice[],
): PricingOffer[] {
  const rest = offer.filter((o) => o.product_id !== productId);
  const allOn = eligible.length > 0 && eligible.every((p) => isSelected(offer, p));
  if (allOn) return rest;
  const first = offer.find((o) => o.product_id === productId);
  // The product entry covers every price, one-time ones too, with one quantity basis; a one-time
  // price must not be multiplied by the counted field, so each gets its own one-unit entry (a
  // price entry wins over its product's). Ones added later take the product's basis.
  const oneTime = eligible.filter(isOneTime).map<PricingOffer>((p) => ({
    product_id: productId,
    price_id: p.price_id,
    quantity_one: true,
  }));
  return [
    ...rest,
    { product_id: productId, quantity_one: first?.quantity_one === true },
    ...oneTime,
  ];
}

/** The quantity basis of one offered price: the counted field, or one unit. */
export function setQuantityOne(
  offer: readonly PricingOffer[],
  price: CatalogPrice,
  one: boolean,
  eligible: readonly CatalogPrice[],
): PricingOffer[] {
  return explicit(offer, price.product_id, eligible).map((o) =>
    o.price_id === price.price_id && o.product_id === price.product_id
      ? { ...o, quantity_one: one }
      : o,
  );
}
