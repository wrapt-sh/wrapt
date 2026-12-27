import type { Paths } from '@wrapt/api-client/client';
import type { Deal, Pipeline } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { STAGES } from './crm-fixtures';
import { authenticate, decodeCursor, encodeCursor, problem } from './http';

/**
 * CRM pricing from Stripe for `pnpm dev:mock` and the tests (CP2 T1, ADR-0111 amendments of
 * 2026-11-11 and 2026-11-12): the fictional Stripe catalog and its three read paths
 * (`/revenue/catalog/*`, CP0), the pipeline's pricing rule and its validation, the win-probability
 * history hints, and the test-support evaluator that turns a price snapshot and a quantity into a
 * value (the way `pricing::evaluate` does in the backend). The pipeline and deal handlers that use
 * these live in `crm.ts`; this file never imports it.
 *
 * Catalog read: by default inactive prices, prices of archived products and one-time prices are
 * left out; `include_inactive=true` returns every price with `not_offered` set, and one-time prices
 * need `include_one_time=true` (with `include_inactive=true` and no `include_one_time` they come
 * back as `one_time_excluded`). Fictional data only.
 */

// ------------------------------------------------------------------------------------------------
// Types, derived from the generated contract (the mocks may not import `src/modules/**`)
// ------------------------------------------------------------------------------------------------

type Json200<T> = T extends { responses: { 200: { content: { 'application/json': infer R } } } }
  ? R
  : never;

export type PricingRule = NonNullable<Pipeline['pricing']>;
export type PricingOffer = NonNullable<PricingRule['offer']>[number];
export type DealPriceView = NonNullable<Deal['price']>;
export type CatalogPrice = Json200<Paths['/api/v1/revenue/catalog/prices/{price_id}']['get']>;
export type CatalogPage = Json200<Paths['/api/v1/revenue/catalog/prices']['get']>;
export type CatalogProduct = Json200<
  Paths['/api/v1/revenue/catalog/products']['get']
>['items'][number];
export type NotOffered = NonNullable<CatalogPrice['not_offered']>;
export type PricingPreview = Json200<Paths['/api/v1/crm/pipelines/{slug}:previewPricing']['post']>;
export type StageHints = Json200<Paths['/api/v1/crm/pipelines/{slug}/stage-hints']['get']>;
export type LinkDealsResult = Json200<Paths['/api/v1/crm/pipelines/{slug}:linkDeals']['post']>;

/** The project currency (one pipeline, one project until ADR-0112's isolation). */
export const PROJECT_CURRENCY = 'USD';
/** The ladder of the existing pipeline's open stages (ADR-0111 "CP1 as built"). */
export const LADDER: Readonly<Record<string, number>> = {
  inbound: 10,
  contacted: 35,
  demo: 55,
  pilot: 80,
};
/** The fictional Stripe source of the catalog (Revenue's `/sources` serves its status). */
export const SOURCE_KEY = 'acme';

// ------------------------------------------------------------------------------------------------
// The catalog (fictional Stripe products and prices)
// ------------------------------------------------------------------------------------------------

interface ProductDef {
  id: string;
  name: string;
  active: boolean;
  unit_label: string | null;
}

/** Product ids. */
const PRODUCTS: readonly ProductDef[] = [
  { id: 'prod_seats', name: 'Acme seats', active: true, unit_label: 'seat' },
  { id: 'prod_plans', name: 'Acme plans', active: true, unit_label: null },
  { id: 'prod_services', name: 'Services', active: true, unit_label: null },
  { id: 'prod_addons', name: 'Retired add-ons', active: false, unit_label: null },
];

type Tier = readonly [upTo: number | null, unit: number, flat: number];

interface PriceDef {
  id: string;
  product: string;
  nickname: string;
  lookup: string;
  /** Unit amount in minor units; null for a custom amount. */
  unit: number | null;
  tiers?: readonly Tier[];
  mode?: 'graduated' | 'volume';
  currency: string;
  /** Another currency the price lists (`currency_options`). */
  options?: Readonly<Record<string, { unit?: number | null; tiers?: readonly Tier[] }>>;
  type: 'recurring' | 'one_time';
  interval?: 'day' | 'week' | 'month' | 'year';
  count?: number;
  active: boolean;
  usage?: 'licensed' | 'metered';
  transform?: { divide_by: number; round: 'up' | 'down' };
}

/**
 * Price ids of the fixtures: `price_seat_month` ($80 per seat a month, what the old rate
 * charges), `price_seat_year` ($800 a year), `price_seat_volume` (volume 99/249/none at $60, $50,
 * $40), `price_seat_graduated` (100/250/none at $60, $50, $40), `price_seat_pack` ($500 a month per
 * 10 seats, rounded up), `price_seat_eur` (listed in EUR with a USD option),
 * `price_seat_gbp` (GBP only: no USD price), `price_seat_2025` (archived), `price_runs_metered`
 * (metered), `price_plan_team`, `price_plan_business`, `price_plan_enterprise` (monthly),
 * `price_plan_enterprise_year`, `price_onboarding` (one time $2,500), `price_custom` (customer
 * chooses the amount), `price_addon_legacy` (its product is archived).
 */
const PRICES: readonly PriceDef[] = [
  {
    id: 'price_seat_month',
    product: 'prod_seats',
    nickname: 'Per seat, monthly',
    lookup: 'dev_monthly',
    unit: 8000,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_seat_year',
    product: 'prod_seats',
    nickname: 'Per seat, annual',
    lookup: 'dev_annual',
    unit: 80000,
    currency: 'USD',
    type: 'recurring',
    interval: 'year',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_seat_volume',
    product: 'prod_seats',
    nickname: 'Volume, monthly',
    lookup: 'dev_volume',
    unit: null,
    tiers: [
      [99, 8000, 0],
      [249, 5000, 0],
      [null, 4000, 0],
    ],
    mode: 'volume',
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_seat_graduated',
    product: 'prod_seats',
    nickname: 'Graduated, monthly',
    lookup: 'dev_graduated',
    unit: null,
    tiers: [
      [100, 8000, 0],
      [250, 5000, 0],
      [null, 4000, 0],
    ],
    mode: 'graduated',
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_seat_pack',
    product: 'prod_seats',
    nickname: 'Pack of 10 seats, monthly',
    lookup: 'dev_pack',
    unit: 50000,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
    transform: { divide_by: 10, round: 'up' },
  },
  {
    id: 'price_seat_eur',
    product: 'prod_seats',
    nickname: 'Per seat, monthly (EUR list)',
    lookup: 'dev_monthly_eur',
    unit: 5500,
    currency: 'EUR',
    options: { USD: { unit: 8000 } },
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_seat_gbp',
    product: 'prod_seats',
    nickname: 'Per seat, monthly (GBP list)',
    lookup: 'dev_monthly_gbp',
    unit: 4800,
    currency: 'GBP',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_seat_2025',
    product: 'prod_seats',
    nickname: 'Per seat, monthly (2025)',
    lookup: 'dev_monthly_2025',
    unit: 4800,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: false,
    usage: 'licensed',
  },
  {
    id: 'price_runs_metered',
    product: 'prod_seats',
    nickname: 'Metered agent runs',
    lookup: 'runs_metered',
    unit: 50,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'metered',
  },
  {
    id: 'price_plan_team',
    product: 'prod_plans',
    nickname: 'Team, monthly',
    lookup: 'team_monthly',
    unit: 49900,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_plan_business',
    product: 'prod_plans',
    nickname: 'Business, monthly',
    lookup: 'business_monthly',
    unit: 149900,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_plan_enterprise',
    product: 'prod_plans',
    nickname: 'Enterprise, monthly',
    lookup: 'enterprise_monthly',
    unit: 420000,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_plan_enterprise_year',
    product: 'prod_plans',
    nickname: 'Enterprise, annual',
    lookup: 'enterprise_annual',
    unit: 4620000,
    currency: 'USD',
    type: 'recurring',
    interval: 'year',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_onboarding',
    product: 'prod_services',
    nickname: 'Onboarding, one time',
    lookup: 'onboarding',
    unit: 250000,
    currency: 'USD',
    type: 'one_time',
    active: true,
  },
  {
    id: 'price_custom',
    product: 'prod_services',
    nickname: 'Pay what you choose',
    lookup: 'custom_amount',
    unit: null,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
  {
    id: 'price_addon_legacy',
    product: 'prod_addons',
    nickname: 'Retired add-on, monthly',
    lookup: 'addon_legacy',
    unit: 9900,
    currency: 'USD',
    type: 'recurring',
    interval: 'month',
    count: 1,
    active: true,
    usage: 'licensed',
  },
];

const decimal = (n: number | null): string | null => (n === null ? null : String(n));
const tierView = (t: Tier) => ({
  up_to: t[0],
  unit_amount_decimal: decimal(t[1]),
  flat_amount_decimal: decimal(t[2]),
});

export const mockPricing = {
  /** The pipeline's pricing rule (a replacement object once saved). */
  rule: undefined as unknown as PricingRule,
  /** Whether an admin has saved a `pricing` rule. */
  saved: false,
  /** What the catalog read answers: set to `no_source` (409) or `unavailable` (503). */
  catalog: 'ok' as 'ok' | 'no_source' | 'unavailable',
  /** The account's products have not been read yet: the catalog answers an empty page. */
  reading: false,
  /** Price ids archived in Stripe by a test after the fixtures were built. */
  archived: new Set<string>(),
  /** The history of closed deals per open stage: the sample, the won deals and the suggestion. */
  hints: {} as Record<string, { closed: number; won: number; pct: number }>,
};

export function initialRule(): PricingRule {
  return {
    mode: 'stripe',
    counted_field: { entity: 'company', key: 'seats' },
    include_one_time: false,
    offer: [],
    stage_probabilities: { ...LADDER },
    unit_label: 'seat',
    unit_label_plural: 'seats',
  };
}

/** Restores the fixtures: the existing pipeline's rule, the ladder and the hints. */
export function resetMockPricing(): void {
  mockPricing.rule = initialRule();
  mockPricing.saved = false;
  mockPricing.catalog = 'ok';
  mockPricing.reading = false;
  mockPricing.archived = new Set();
  // The suggestion is the backend's `round(100 x won / closed)` below, except `contacted`, which
  // carries the figure the plan's tests read (42 closed, 35 %). `pilot` has too few closed deals.
  mockPricing.hints = {
    inbound: { closed: 48, won: 5, pct: 10 },
    contacted: { closed: 42, won: 15, pct: 35 },
    demo: { closed: 22, won: 12, pct: 55 },
    pilot: { closed: 12, won: 9, pct: 75 },
  };
}
resetMockPricing();

export const HINT_MIN_CLOSED = 20;

/** `GET /crm/pipelines/{slug}/stage-hints`: one hint per open stage in board order. */
export function stageHints(): StageHints {
  return {
    pipeline: 'sales',
    items: STAGES.filter((s) => s.kind === 'open').map((s) => {
      const h = mockPricing.hints[s.key] ?? { closed: 0, won: 0, pct: 0 };
      return {
        stage: s.key,
        closed: h.closed,
        won: h.won,
        min_closed: HINT_MIN_CLOSED,
        window_months: 12,
        suggested_pct: h.closed >= HINT_MIN_CLOSED ? h.pct : null,
      };
    }),
  };
}

// ------------------------------------------------------------------------------------------------
// The catalog read
// ------------------------------------------------------------------------------------------------

const productOf = (id: string): ProductDef | undefined => PRODUCTS.find((p) => p.id === id);
const isActive = (def: PriceDef): boolean => def.active && !mockPricing.archived.has(def.id);

interface CatalogOptions {
  /** The currency asked for; none is each price's own, like the real API. */
  currency: string | undefined;
  includeInactive: boolean;
  includeOneTime: boolean;
}

function notOffered(def: PriceDef, o: CatalogOptions): NotOffered | null {
  const product = productOf(def.product);
  const asked = o.currency ?? def.currency;
  const own = def.currency === asked;
  const option = def.options?.[asked];
  if (!isActive(def)) return 'archived';
  if (product && !product.active) return 'product_archived';
  if (def.usage === 'metered') return 'metered';
  if (def.unit === null && def.tiers === undefined && !option) return 'custom_amount';
  if (!own && !option) return 'no_price_in_currency';
  if (def.type === 'one_time' && !o.includeOneTime) return 'one_time_excluded';
  return null;
}

/** One catalog price in the asked currency (its own, or its `currency_options` entry). */
function catalogPrice(def: PriceDef, o: CatalogOptions): CatalogPrice {
  const product = productOf(def.product);
  const asked = o.currency ?? def.currency;
  const option = def.currency === asked ? undefined : def.options?.[asked];
  const unit = option && 'unit' in option ? (option.unit ?? null) : def.unit;
  const tiers = option?.tiers ?? def.tiers ?? [];
  const reason = notOffered(def, o);
  return {
    price_id: def.id,
    source_key: SOURCE_KEY,
    product_id: def.product,
    product_name: product?.name ?? def.product,
    nickname: def.nickname,
    lookup_key: def.lookup,
    active: isActive(def),
    billing_scheme: def.tiers ? 'tiered' : 'per_unit',
    currency: option ? asked : def.currency,
    currencies: [def.currency, ...Object.keys(def.options ?? {})],
    price_type: def.type,
    interval: def.type === 'recurring' ? (def.interval ?? 'month') : null,
    interval_count: def.type === 'recurring' ? (def.count ?? 1) : null,
    usage_type: def.type === 'recurring' ? (def.usage ?? 'licensed') : null,
    unit_amount_decimal: def.tiers ? null : decimal(unit),
    tiers: tiers.map(tierView),
    tiers_mode: def.tiers ? (def.mode ?? 'volume') : null,
    transform_quantity: def.transform ?? null,
    snapshot_hash: `hash-${def.id}`,
    ...(reason === null ? {} : { not_offered: reason }),
  };
}

const optionsOf = (currency?: string | null): CatalogOptions => ({
  currency: currency ?? PROJECT_CURRENCY,
  includeInactive: true,
  includeOneTime: true,
});

/** Every price of the catalog with `not_offered` set the way a rule with this `include_one_time` sees it. */
export function catalogPrices(
  includeOneTime: boolean,
  currency: string = PROJECT_CURRENCY,
): CatalogPrice[] {
  return PRICES.map((def) =>
    catalogPrice(def, { currency, includeInactive: true, includeOneTime }),
  );
}

/** One price by id with no `not_offered` filtering (what a deal picks or snapshots). */
export function catalogPriceById(id: string, currency?: string | null): CatalogPrice | undefined {
  const def = PRICES.find((p) => p.id === id);
  return def ? catalogPrice(def, optionsOf(currency)) : undefined;
}

export const knownProduct = (id: string): boolean => PRODUCTS.some((p) => p.id === id);

// ------------------------------------------------------------------------------------------------
// The rule: offers, snapshots, validation
// ------------------------------------------------------------------------------------------------

/** The offer entry that covers a price: its own entry first, then its product's open entry. */
export function offerFor(
  rule: PricingRule,
  price: { price_id: string; product_id: string },
): PricingOffer | undefined {
  const offers = rule.offer ?? [];
  return (
    offers.find((o) => o.price_id === price.price_id) ??
    offers.find((o) => (o.price_id ?? null) === null && o.product_id === price.product_id)
  );
}

/** Whether the rule offers the price: Stripe mode, an offer entry and a price nothing rules out. */
export function isOffered(rule: PricingRule, price: CatalogPrice): boolean {
  if (rule.mode !== 'stripe') return false;
  const reason = notOffered(PRICES.find((p) => p.id === price.price_id) as PriceDef, {
    currency: PROJECT_CURRENCY,
    includeInactive: true,
    includeOneTime: rule.include_one_time === true,
  });
  return reason === null && offerFor(rule, price) !== undefined;
}

export const offeredPrices = (rule: PricingRule): CatalogPrice[] =>
  catalogPrices(rule.include_one_time === true).filter((p) => isOffered(rule, p));

/** The snapshot a deal stores when it picks a price (`DealPriceView`). */
export function snapshotOf(
  price: CatalogPrice,
  rule: PricingRule,
  at: string = new Date().toISOString(),
): DealPriceView {
  return {
    price_id: price.price_id,
    product_id: price.product_id,
    product_name: price.product_name,
    nickname: price.nickname ?? null,
    billing_scheme: price.billing_scheme,
    currency: price.currency,
    interval: price.interval ?? null,
    interval_count: price.interval_count ?? null,
    price_type: price.price_type,
    tiers: price.tiers.map((t) => ({
      up_to: t.up_to ?? null,
      unit_amount_decimal: t.unit_amount_decimal ?? null,
      flat_amount_decimal: t.flat_amount_decimal ?? null,
    })),
    tiers_mode: price.tiers_mode ?? null,
    transform_quantity: price.transform_quantity ?? null,
    unit_amount_decimal: price.unit_amount_decimal ?? null,
    quantity_one: offerFor(rule, price)?.quantity_one === true,
    active_in_stripe: price.active,
    snapshotted_at: at,
  };
}

/** The snapshot as a deal shows it: `active_in_stripe` follows the catalog now. */
export function liveSnapshot(snapshot: DealPriceView): DealPriceView {
  const def = PRICES.find((p) => p.id === snapshot.price_id);
  return def ? { ...snapshot, active_in_stripe: isActive(def) } : snapshot;
}

export interface FieldError {
  pointer: string;
  code: string;
  message: string;
}

/** The custom fields a counted field may name (integers on a company). */
const COUNTED_KEYS: Readonly<Record<string, readonly string[]>> = {
  company: ['seats', 'org_size'],
  deal: [],
  person: [],
};
const OPEN_STAGES = STAGES.filter((s) => s.kind === 'open').map((s) => s.key);

/**
 * Validates a replacement rule the way `422 crm.pricing_invalid` does: nothing half saved. A stage
 * left out of `stage_probabilities` keeps its value in `current`.
 */
export function validateRule(raw: unknown, current: PricingRule): PricingRule | FieldError[] {
  const errors: FieldError[] = [];
  const bad = (pointer: string, message: string): void => {
    errors.push({ pointer: `/pricing${pointer}`, code: 'invalid', message });
  };
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    return [{ pointer: '/pricing', code: 'invalid', message: 'Send the whole pricing rule.' }];
  }
  const r = raw as Record<string, unknown>;
  const mode = r['mode'];
  if (mode !== 'stripe' && mode !== 'manual') bad('/mode', 'The mode is stripe or manual.');
  const label = (key: 'unit_label' | 'unit_label_plural'): string => {
    const v = r[key];
    if (typeof v !== 'string' || v.trim() === '' || v.trim().length > 40)
      bad(`/${key}`, 'Give the counted unit a name of 1 to 40 characters.');
    return typeof v === 'string' ? v.trim() : '';
  };
  const unit = label('unit_label');
  const units = label('unit_label_plural');
  let counted: PricingRule['counted_field'];
  const cf = r['counted_field'];
  if (cf !== undefined && cf !== null) {
    const c = cf as { entity?: unknown; key?: unknown };
    const entity = typeof c.entity === 'string' ? c.entity : '';
    if (typeof c.key !== 'string' || !(COUNTED_KEYS[entity] ?? []).includes(c.key))
      bad('/counted_field', 'The counted field must be a number field.');
    else counted = { entity: entity as 'company', key: c.key };
  }
  const includeOneTime = r['include_one_time'] === true;
  const offer: PricingOffer[] = [];
  if (r['offer'] !== undefined && r['offer'] !== null) {
    if (!Array.isArray(r['offer'])) bad('/offer', 'The offer is a list.');
    else
      (r['offer'] as unknown[]).forEach((item, i) => {
        const o = item as { product_id?: unknown; price_id?: unknown; quantity_one?: unknown };
        if (typeof o.product_id !== 'string' || !knownProduct(o.product_id)) {
          bad(`/offer/${String(i)}/product_id`, 'This product is not in the catalog.');
          return;
        }
        const price =
          typeof o.price_id === 'string'
            ? catalogPriceById(o.price_id, PROJECT_CURRENCY)
            : undefined;
        if (o.price_id != null && (price === undefined || price.product_id !== o.product_id)) {
          bad(`/offer/${String(i)}/price_id`, 'This price is not a price of the product.');
          return;
        }
        offer.push({
          product_id: o.product_id,
          ...(typeof o.price_id === 'string' ? { price_id: o.price_id } : {}),
          quantity_one: o.quantity_one === true,
        });
      });
  }
  const probabilities = { ...(current.stage_probabilities ?? {}) };
  const given = r['stage_probabilities'];
  if (given !== undefined && given !== null) {
    if (typeof given !== 'object' || Array.isArray(given))
      bad('/stage_probabilities', 'Send a percent by stage.');
    else
      for (const [stage, pct] of Object.entries(given as Record<string, unknown>)) {
        if (!OPEN_STAGES.includes(stage))
          bad(`/stage_probabilities/${stage}`, 'Only open stages carry a probability.');
        else if (typeof pct !== 'number' || !Number.isInteger(pct) || pct < 0 || pct > 100)
          bad(`/stage_probabilities/${stage}`, 'A probability is a whole percent from 0 to 100.');
        else probabilities[stage] = pct;
      }
  }
  const rule: PricingRule = {
    mode: mode === 'manual' ? 'manual' : 'stripe',
    ...(counted === undefined ? {} : { counted_field: counted }),
    include_one_time: includeOneTime,
    offer,
    stage_probabilities: probabilities,
    unit_label: unit,
    unit_label_plural: units,
  };
  if (rule.mode === 'stripe' && errors.length === 0 && offeredPrices(rule).length === 0)
    bad('/offer', 'Offer at least one Stripe price, or switch the pipeline to Manual.');
  return errors.length > 0 ? errors : rule;
}

export const pricingInvalid = (errors: FieldError[]): Response =>
  problem(422, 'crm.pricing_invalid', 'The pricing rule is not valid', { errors });

// ------------------------------------------------------------------------------------------------
// The evaluator (test support, not shipped code): a snapshot and a quantity give a value
// ------------------------------------------------------------------------------------------------

/** Rounds half up, like the backend's money arithmetic. */
const half = (x: number): number => Math.floor(x + 0.5);
const amount = (s: string | null | undefined): number => (s == null ? 0 : Number(s));

export interface Evaluated {
  /** What Stripe bills per interval (or once), minor units. */
  billed: number;
  /** The monthly value; null for a one-time price. */
  mrr: number | null;
  /** The one-time amount; null for a recurring price. */
  one: number | null;
}

/** Months by count, years by 12 x count, weeks 52/12, days 365/12 (Revenue's `cents_to_monthly_mrr`). */
function monthly(billed: number, interval: string | null | undefined, count: number): number {
  switch (interval) {
    case 'year':
      return half(billed / (12 * count));
    case 'week':
      return half((billed * 52) / 12 / count);
    case 'day':
      return half((billed * 365) / 12 / count);
    default:
      return half(billed / count);
  }
}

/** `null` when the price has no amount (a custom amount). `qty` is the quantity before `transform_quantity`. */
export function evaluateSnapshot(price: DealPriceView, qty: number): Evaluated | null {
  const t = price.transform_quantity;
  const q = t
    ? t.round === 'down'
      ? Math.floor(qty / t.divide_by)
      : Math.ceil(qty / t.divide_by)
    : qty;
  let billed: number;
  if (price.billing_scheme === 'tiered') {
    const tiers = price.tiers ?? [];
    if (tiers.length === 0) return null;
    if (q === 0) billed = amount(tiers[0]?.flat_amount_decimal);
    else if (price.tiers_mode === 'graduated') {
      let left = q;
      let prev = 0;
      billed = 0;
      for (const tier of tiers) {
        const span = tier.up_to == null ? left : Math.min(left, tier.up_to - prev);
        if (span > 0) {
          billed += span * amount(tier.unit_amount_decimal) + amount(tier.flat_amount_decimal);
          left -= span;
        }
        if (tier.up_to != null) prev = tier.up_to;
        if (left <= 0) break;
      }
    } else {
      const tier = tiers.find((x) => x.up_to == null || q <= x.up_to) ?? tiers[tiers.length - 1];
      billed = q * amount(tier?.unit_amount_decimal) + amount(tier?.flat_amount_decimal);
    }
  } else {
    if (price.unit_amount_decimal == null) return null;
    billed = q * amount(price.unit_amount_decimal);
  }
  billed = half(billed);
  return price.price_type === 'one_time'
    ? { billed, mrr: null, one: billed }
    : { billed, mrr: monthly(billed, price.interval, price.interval_count ?? 1), one: null };
}

/** What a deal contributes to the evaluator. */
export interface PricedInput {
  price: DealPriceView | null;
  /** The typed quantity. */
  quantity: number | null;
  /** The value of a counted field on the deal's company (or the deal), under the rule being evaluated. */
  counted: (field: PricingRule['counted_field']) => number | null;
  /** The value stored on a deal with no price (what it had before; nothing is computed for it). */
  stored: number | null;
  /** A typed amount: the manual value, or the override. */
  typed: { cents: number; kind: 'recurring' | 'one_time' } | null;
}

export interface Valued {
  mrr: number | null;
  one: number | null;
  computedMrr: number | null;
  computedOne: number | null;
  overridden: boolean;
  billed: number | null;
  quantity: number | null;
}

const quantityOne = (rule: PricingRule, price: DealPriceView): boolean =>
  offerFor(rule, price)?.quantity_one ?? price.quantity_one;

/**
 * The value of a deal under a rule: from the price, or the typed amount. A deal with no price
 * computes nothing; its stored value stands until someone picks a price or types one.
 */
export function valueDeal(rule: PricingRule, d: PricedInput): Valued {
  const none = {
    mrr: null,
    one: null,
    computedMrr: null,
    computedOne: null,
    overridden: false,
    billed: null,
    quantity: null,
  };
  if (rule.mode === 'manual') {
    if (d.typed === null) return none;
    return d.typed.kind === 'one_time'
      ? { ...none, one: d.typed.cents }
      : { ...none, mrr: d.typed.cents };
  }
  const qty =
    d.price && quantityOne(rule, d.price) ? 1 : (d.quantity ?? d.counted(rule.counted_field));
  let computed: Evaluated | null = null;
  if (qty !== null) {
    if (d.price) computed = evaluateSnapshot(d.price, qty);
  }
  const billed = d.price && computed ? computed.billed : null;
  const base = {
    computedMrr: computed?.mrr ?? null,
    computedOne: computed?.one ?? null,
    billed,
    quantity: qty,
  };
  if (d.typed === null)
    return {
      ...base,
      mrr: base.computedMrr ?? (d.price ? null : d.stored),
      one: base.computedOne,
      overridden: false,
    };
  return d.typed.kind === 'one_time'
    ? { ...base, mrr: null, one: d.typed.cents, overridden: true }
    : { ...base, mrr: d.typed.cents, one: null, overridden: true };
}

/** The win probability of a stage: won 100, lost 0, an open stage's percent (the ladder by default). */
export function probability(
  rule: PricingRule,
  stage: string,
  kind: 'open' | 'won' | 'lost',
): number {
  if (kind === 'won') return 100;
  if (kind === 'lost') return 0;
  return rule.stage_probabilities?.[stage] ?? LADDER[stage] ?? 0;
}

/** The weighted monthly value of one deal, half up per deal; a lost deal weighs nothing. */
export const weightedOf = (
  rule: PricingRule,
  stage: string,
  kind: 'open' | 'won' | 'lost',
  mrr: number | null,
): number | null =>
  mrr === null || kind === 'lost' ? null : half((mrr * probability(rule, stage, kind)) / 100);

// ------------------------------------------------------------------------------------------------
// What saving a rule changes (`:previewPricing`) and what linking would do
// ------------------------------------------------------------------------------------------------

export interface PricingDeal {
  key: string;
  stage: string;
  kind: 'open' | 'won' | 'lost';
  input: PricedInput;
}

export function previewRule(
  current: PricingRule,
  next: PricingRule,
  deals: readonly PricingDeal[],
): PricingPreview {
  const out = {
    open: 0,
    changed: 0,
    kept: 0,
    gone: 0,
    old_total_cents: 0,
    new_total_cents: 0,
    old_weighted_cents: 0,
    new_weighted_cents: 0,
    old_one_time_cents: 0,
    new_one_time_cents: 0,
  };
  for (const d of deals) {
    if (d.kind !== 'open') continue;
    out.open += 1;
    const old = valueDeal(current, d.input);
    let after = old;
    if (next.mode === 'manual') {
      // Switching to manual freezes the values: nothing is recalculated, nothing counts as kept.
    } else if (d.input.typed !== null) {
      out.kept += 1;
    } else {
      after = valueDeal(next, d.input);
      if (after.mrr !== old.mrr || after.one !== old.one) out.changed += 1;
    }
    if (next.mode === 'stripe' && d.input.price) {
      const price = catalogPriceById(d.input.price.price_id);
      if (!price || !isOffered(next, price)) out.gone += 1;
    }
    out.old_total_cents += old.mrr ?? 0;
    out.new_total_cents += after.mrr ?? 0;
    out.old_one_time_cents += old.one ?? 0;
    out.new_one_time_cents += after.one ?? 0;
    out.old_weighted_cents += weightedOf(current, d.stage, 'open', old.mrr) ?? 0;
    out.new_weighted_cents += weightedOf(next, d.stage, 'open', after.mrr) ?? 0;
  }
  return out;
}

/**
 * Why a deal is not linked to `price`, or `null` when it can be linked without changing its value:
 * a closed or overridden deal is always linked; an open one only when the price gives exactly its
 * current value at the quantity it keeps.
 */
export function linkSkip(
  rule: PricingRule,
  price: CatalogPrice,
  deal: PricingDeal,
): 'already_priced' | 'no_quantity' | 'value_differs' | null {
  if (deal.input.price) return 'already_priced';
  if (deal.kind !== 'open' || deal.input.typed !== null) return null;
  const snapshot = snapshotOf(price, rule);
  const qty = quantityOne(rule, snapshot)
    ? 1
    : (deal.input.quantity ?? deal.input.counted(rule.counted_field));
  if (qty === null) return 'no_quantity';
  const current = valueDeal(rule, deal.input);
  const computed = evaluateSnapshot(snapshot, qty);
  return computed !== null && computed.mrr === current.mrr && computed.one === current.one
    ? null
    : 'value_differs';
}

// ------------------------------------------------------------------------------------------------
// Handlers: `/revenue/catalog/*`
// ------------------------------------------------------------------------------------------------

function catalogGate(): Response | undefined {
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  if (mockPricing.catalog === 'no_source')
    return problem(409, 'revenue.no_source', 'No Stripe source is connected');
  if (mockPricing.catalog === 'unavailable')
    return problem(503, 'unavailable', 'The price catalog is unavailable');
  return undefined;
}

const flag = (v: string | null): boolean => v === 'true';
const json = (value: unknown) =>
  HttpResponse.json(value as never, { headers: { 'Cache-Control': 'no-store' } });

export const crmPricingHandlers: HttpHandler[] = [
  http.get('/api/v1/revenue/catalog/prices', ({ request }) => {
    const refused = catalogGate();
    if (refused) return refused;
    const url = new URL(request.url).searchParams;
    const includeInactive = flag(url.get('include_inactive'));
    const includeOneTime = flag(url.get('include_one_time'));
    const limitRaw = url.get('limit');
    const limit = limitRaw === null ? 100 : Number(limitRaw);
    if (!Number.isInteger(limit) || limit < 1 || limit > 200)
      return problem(422, 'invalid_query', 'limit must be from 1 to 200');
    const o: CatalogOptions = {
      currency: url.get('currency') ?? undefined,
      includeInactive,
      includeOneTime,
    };
    const product = url.get('product');
    const text = (url.get('q') ?? '').trim().toLowerCase();
    let rows = PRICES.filter((def) => {
      if (mockPricing.reading) return false;
      if (product !== null && def.product !== product) return false;
      if (!includeInactive) {
        if (!isActive(def) || productOf(def.product)?.active === false) return false;
        if (def.type === 'one_time' && !includeOneTime) return false;
      }
      if (text === '') return true;
      const name = productOf(def.product)?.name ?? '';
      return [def.nickname, def.lookup, name].some((s) => s.toLowerCase().includes(text));
    })
      .map((def) => catalogPrice(def, o))
      .sort((a, b) => (a.price_id < b.price_id ? -1 : a.price_id > b.price_id ? 1 : 0));
    const cursor = url.get('cursor');
    if (cursor !== null) {
      const after = (decodeCursor(cursor) as { after?: string } | undefined)?.after;
      if (typeof after !== 'string') return problem(422, 'invalid_cursor', 'Invalid cursor');
      rows = rows.filter((p) => p.price_id > after);
    }
    const items = rows.slice(0, limit);
    const last = items[items.length - 1];
    const page: CatalogPage = {
      items,
      next_cursor: rows.length > limit && last ? encodeCursor({ after: last.price_id }) : null,
    };
    return json(page);
  }),
  http.get('/api/v1/revenue/catalog/prices/:price_id', ({ request, params }) => {
    const refused = catalogGate();
    if (refused) return refused;
    const id = String(params['price_id']);
    // No currency is the price's own, like the real API (the rest of the mock reads the project's).
    const currency =
      new URL(request.url).searchParams.get('currency') ??
      PRICES.find((p) => p.id === id)?.currency ??
      null;
    const price = catalogPriceById(id, currency);
    return price ? json(price) : problem(404, 'not_found', 'Price not found');
  }),
  http.get('/api/v1/revenue/catalog/products', ({ request }) => {
    const refused = catalogGate();
    if (refused) return refused;
    const text = (new URL(request.url).searchParams.get('q') ?? '').trim().toLowerCase();
    const items: CatalogProduct[] = PRODUCTS.filter(
      (p) => text === '' || p.name.toLowerCase().includes(text),
    )
      .map((p) => ({
        product_id: p.id,
        source_key: SOURCE_KEY,
        name: p.name,
        active: p.active,
        ...(p.unit_label === null ? {} : { unit_label: p.unit_label }),
      }))
      .sort((a, b) => (a.product_id < b.product_id ? -1 : 1));
    return json({ items });
  }),
];
