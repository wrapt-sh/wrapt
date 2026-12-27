import { describe, expect, it } from 'vitest';
import { resetMockCrm, seedMockPricingDemo } from './crm';
import { evaluateSnapshot, mockPricing, snapshotOf, catalogPrices } from './crm-pricing';
import { startMockSession } from './state';
import { maya, mockServer, request, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface Price {
  price_id: string;
  product_id: string;
  product_name: string;
  nickname: string | null;
  active: boolean;
  currency: string;
  currencies: string[];
  price_type: string;
  interval: string | null;
  billing_scheme: string;
  tiers_mode: string | null;
  tiers: { up_to: number | null; unit_amount_decimal: string }[];
  unit_amount_decimal: string | null;
  transform_quantity: { divide_by: number; round: string } | null;
  not_offered?: string;
}
interface Page {
  items: Price[];
  next_cursor: string | null;
}
type Rule = {
  mode: string;
  counted_field?: { entity: string; key: string };
  include_one_time: boolean;
  offer: { product_id: string; price_id?: string; quantity_one?: boolean }[];
  stage_probabilities: Record<string, number>;
  unit_label: string;
  unit_label_plural: string;
};
interface PipelineDto {
  version: number;
  value_mode: string;
  currency: string;
  pricing: Rule;
  unit_price_cents: number | null;
}
interface DealView {
  key: string;
  version: number;
  value_cents: number | null;
  value_one_time_cents: number | null;
  computed_value_cents: number | null;
  computed_one_time_cents: number | null;
  value_overridden: boolean;
  value_is_manual: boolean;
  weighted_value_cents: number | null;
  billed_cents: number | null;
  effective_quantity: number | null;
  quantity: number | null;
  price: {
    price_id: string;
    nickname: string | null;
    active_in_stripe: boolean;
    quantity_one: boolean;
    price_type: string;
  } | null;
}
interface Column {
  key: string;
  count: number;
  value_cents: number;
  total_cents: number;
  weighted_cents: number;
  one_time_cents: number;
  without_value: number;
  cards: (DealView & { deal: string })[];
}
interface Problem {
  code: string;
  status: number;
  current_version?: number;
  errors?: { pointer: string; code: string; message: string }[];
}
interface Preview {
  open: number;
  changed: number;
  kept: number;
  gone: number;
  old_total_cents: number;
  new_total_cents: number;
  old_weighted_cents: number;
  new_weighted_cents: number;
  old_one_time_cents: number;
  new_one_time_cents: number;
}
interface Link {
  linked: string[];
  skipped: { deal: string; reason: string }[];
}

mockServer(resetMockCrm);

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `pr-${String((counter += 1))}` });
const post = (path: string, body: unknown = {}) => request(path, 'POST', body, key());
const patch = (path: string, body: unknown, headers: Record<string, string> = {}) =>
  request(path, 'PATCH', body, { ...key(), ...headers });
const match = (version: number): Record<string, string> => ({ 'If-Match': `"${String(version)}"` });

const PIPELINE = 'crm/pipelines/sales';
const pipeline = async () => json<PipelineDto>(await request(PIPELINE));
const deal = async (k: string) => json<DealView>(await request(`deals/${k}`));
const board = async () =>
  (await json<{ stages: Column[] }>(await request(`${PIPELINE}/board`))).stages;
const column = async (stage: string) => {
  const found = (await board()).find((c) => c.key === stage);
  if (!found) throw new Error(`No ${stage} column`);
  return found;
};

/** A stripe rule offering the seat prices (and plans as one unit each), one-time prices optional. */
const rule = (over: Partial<Rule> = {}): Rule => ({
  mode: 'stripe',
  counted_field: { entity: 'company', key: 'seats' },
  include_one_time: false,
  offer: [
    { product_id: 'prod_seats', quantity_one: false },
    { product_id: 'prod_plans', quantity_one: true },
  ],
  stage_probabilities: {},
  unit_label: 'seat',
  unit_label_plural: 'seats',
  ...over,
});
const WITH_SERVICES = rule({
  include_one_time: true,
  offer: [
    { product_id: 'prod_seats', quantity_one: false },
    { product_id: 'prod_plans', quantity_one: true },
    { product_id: 'prod_services', quantity_one: true },
  ],
});
/** Saves a rule at the pipeline's current version; returns the new pipeline. */
const save = async (pricing: Rule | Record<string, unknown>, version?: number) => {
  const v = version ?? (await pipeline()).version;
  const response = await patch(PIPELINE, { pricing }, match(v));
  expect(response.status).toBe(200);
  return json<PipelineDto>(response);
};
const pick = async (k: string, price: string, quantity?: number) => {
  const response = await patch(`deals/${k}`, {
    price_id: price,
    ...(quantity === undefined ? {} : { quantity }),
  });
  expect(response.status).toBe(200);
  return json<DealView>(response);
};

describe('the catalog read (CP0 paths)', () => {
  it('lists the active prices with the reason a price cannot be offered', async () => {
    const page = await json<Page>(await request('revenue/catalog/prices'));
    const byId = new Map(page.items.map((p) => [p.price_id, p]));
    expect(page.items.map((p) => p.price_id)).toEqual(
      [...page.items.map((p) => p.price_id)].sort(),
    );
    // Not in the default list: archived, in an archived product, one time.
    expect(byId.has('price_seat_2025')).toBe(false);
    expect(byId.has('price_addon_legacy')).toBe(false);
    expect(byId.has('price_onboarding')).toBe(false);
    // Offerable, and the reasons for the rest.
    expect(byId.get('price_seat_month')?.not_offered).toBeUndefined();
    expect(byId.get('price_runs_metered')?.not_offered).toBe('metered');
    expect(byId.get('price_custom')?.not_offered).toBe('custom_amount');
    // With no currency the API answers each price in its own (native) currency, like the real one.
    expect(byId.get('price_seat_eur')).toMatchObject({
      currency: 'EUR',
      unit_amount_decimal: '5500',
      currencies: ['EUR', 'USD'],
    });
    expect(byId.get('price_seat_gbp')).toMatchObject({
      currency: 'GBP',
      unit_amount_decimal: '4800',
    });
    expect(byId.get('price_seat_gbp')?.not_offered).toBeUndefined();
    // A price listed in another currency is read through its currency option when one is asked for.
    const usd = (await json<Page>(await request('revenue/catalog/prices?currency=USD'))).items;
    expect(usd.find((p) => p.price_id === 'price_seat_eur')).toMatchObject({
      currency: 'USD',
      unit_amount_decimal: '8000',
    });
    expect(usd.find((p) => p.price_id === 'price_seat_eur')?.not_offered).toBeUndefined();
    expect(usd.find((p) => p.price_id === 'price_seat_gbp')?.not_offered).toBe(
      'no_price_in_currency',
    );
    expect(
      (await json<Page>(await request('revenue/catalog/prices?currency=EUR'))).items.find(
        (p) => p.price_id === 'price_seat_gbp',
      )?.not_offered,
    ).toBe('no_price_in_currency');
    // One price by id follows the same default.
    expect(
      (await json<Price>(await request('revenue/catalog/prices/price_seat_eur'))).currency,
    ).toBe('EUR');
  });

  it('serves tiered, graduated and transform_quantity prices', async () => {
    const { items } = await json<Page>(await request('revenue/catalog/prices'));
    const volume = items.find((p) => p.price_id === 'price_seat_volume');
    expect(volume).toMatchObject({ billing_scheme: 'tiered', tiers_mode: 'volume' });
    expect(volume?.tiers.map((t) => [t.up_to, t.unit_amount_decimal])).toEqual([
      [99, '8000'],
      [249, '5000'],
      [null, '4000'],
    ]);
    expect(items.find((p) => p.price_id === 'price_seat_graduated')?.tiers_mode).toBe('graduated');
    expect(items.find((p) => p.price_id === 'price_seat_pack')?.transform_quantity).toEqual({
      divide_by: 10,
      round: 'up',
    });
    expect(items.find((p) => p.price_id === 'price_seat_year')).toMatchObject({
      interval: 'year',
      price_type: 'recurring',
    });
  });

  it('adds archived prices on include_inactive and one-time prices on include_one_time', async () => {
    const all = await json<Page>(
      await request('revenue/catalog/prices?include_inactive=true&include_one_time=true'),
    );
    const byId = new Map(all.items.map((p) => [p.price_id, p]));
    expect(byId.get('price_seat_2025')).toMatchObject({ active: false, not_offered: 'archived' });
    expect(byId.get('price_addon_legacy')?.not_offered).toBe('product_archived');
    expect(byId.get('price_onboarding')).toMatchObject({ price_type: 'one_time', interval: null });
    expect(byId.get('price_onboarding')?.not_offered).toBeUndefined();
    const noOneTime = await json<Page>(
      await request('revenue/catalog/prices?include_inactive=true'),
    );
    expect(noOneTime.items.find((p) => p.price_id === 'price_onboarding')?.not_offered).toBe(
      'one_time_excluded',
    );
    const withOneTime = await json<Page>(
      await request('revenue/catalog/prices?include_one_time=true'),
    );
    expect(withOneTime.items.some((p) => p.price_id === 'price_onboarding')).toBe(true);
  });

  it('filters by product and text, and pages by cursor', async () => {
    const plans = await json<Page>(await request('revenue/catalog/prices?product=prod_plans'));
    expect(plans.items.every((p) => p.product_id === 'prod_plans')).toBe(true);
    const text = await json<Page>(await request('revenue/catalog/prices?q=enterprise'));
    expect(text.items.map((p) => p.price_id)).toEqual([
      'price_plan_enterprise',
      'price_plan_enterprise_year',
    ]);
    const first = await json<Page>(await request('revenue/catalog/prices?limit=4'));
    expect(first.items).toHaveLength(4);
    expect(first.next_cursor).not.toBeNull();
    const second = await json<Page>(
      await request(`revenue/catalog/prices?limit=4&cursor=${first.next_cursor ?? ''}`),
    );
    expect((second.items[0]?.price_id ?? '') > (first.items[3]?.price_id ?? '')).toBe(true);
    const all = await json<Page>(await request('revenue/catalog/prices'));
    expect(all.items.length).toBeGreaterThan(8);
    expect((await request('revenue/catalog/prices?limit=0')).status).toBe(422);
  });

  it('reads one price and the products, and 404s an unknown price', async () => {
    const one = await json<Price>(await request('revenue/catalog/prices/price_seat_volume'));
    expect(one.product_name).toBe('Acme seats');
    expect((await request('revenue/catalog/prices/price_nope')).status).toBe(404);
    const { items } = await json<{
      items: { product_id: string; name: string; active: boolean }[];
    }>(await request('revenue/catalog/products'));
    expect(items.map((p) => p.product_id)).toEqual([
      'prod_addons',
      'prod_plans',
      'prod_seats',
      'prod_services',
    ]);
    expect(items.find((p) => p.product_id === 'prod_addons')?.active).toBe(false);
  });

  it('answers 409 revenue.no_source and 503 unavailable when told to, and 401 without a session', async () => {
    mockPricing.catalog = 'no_source';
    const none = await request('revenue/catalog/prices');
    expect(none.status).toBe(409);
    expect((await json<Problem>(none)).code).toBe('revenue.no_source');
    mockPricing.catalog = 'unavailable';
    expect((await request('revenue/catalog/products')).status).toBe(503);
    mockPricing.catalog = 'ok';
    const { endMockSession } = await import('./state');
    endMockSession();
    expect((await request('revenue/catalog/prices')).status).toBe(401);
  });

  it('shows a price archived in Stripe after the fact as inactive', async () => {
    mockPricing.archived.add('price_seat_month');
    const one = await json<Price>(await request('revenue/catalog/prices/price_seat_month'));
    expect(one).toMatchObject({ active: false, not_offered: 'archived' });
  });
});

describe('the existing pipeline keeps its values and the ladder', () => {
  it('carries no per-unit rate, the unit labels and the ladder 10, 35, 55, 80', async () => {
    const p = await pipeline();
    expect(p.value_mode).toBe('stripe');
    expect(p).not.toHaveProperty('unit_price_cents');
    expect(p.pricing).toMatchObject({
      mode: 'stripe',
      unit_label: 'seat',
      unit_label_plural: 'seats',
      include_one_time: false,
      offer: [],
      counted_field: { entity: 'company', key: 'seats' },
      stage_probabilities: { inbound: 10, contacted: 35, demo: 55, pilot: 80 },
    });
  });

  it('keeps every deal value (seats times $80) and weighs by the ladder', async () => {
    const stages = await board();
    const pilot = stages.find((c) => c.key === 'pilot');
    expect(pilot).toMatchObject({
      value_cents: 360 * 8000,
      total_cents: 360 * 8000,
      one_time_cents: 0,
      without_value: 0,
      // Northwind 240 seats and Quillstack 120, each weighed at 80 %.
      weighted_cents: 1_536_000 + 768_000,
    });
    for (const col of stages) {
      const weighted = col.cards.reduce((sum, c) => sum + (c.weighted_value_cents ?? 0), 0);
      expect(col.weighted_cents).toBe(weighted);
      expect(col.total_cents).toBe(col.value_cents);
      for (const c of col.cards) {
        expect(c.value_one_time_cents ?? null).toBeNull();
        expect(c.price).toBeNull();
        // No price, so nothing is computed: the stored value stands.
        expect(c.computed_value_cents ?? null).toBeNull();
        expect(c.value_overridden).toBe(false);
        expect(c.computed_one_time_cents ?? null).toBeNull();
      }
    }
    const kestrel = await deal('D-1');
    expect(kestrel).toMatchObject({
      value_cents: 60 * 8000,
      effective_quantity: 60,
      price: null,
      value_overridden: false,
      weighted_value_cents: 48_000,
    });
    const won = stages.find((c) => c.key === 'won');
    expect(won?.weighted_cents).toBe(won?.total_cents);
    expect(stages.find((c) => c.key === 'lost')).toMatchObject({
      value_cents: 0,
      weighted_cents: 0,
      one_time_cents: 0,
    });
  });
});

describe('saving the pricing rule (M1: version and If-Match)', () => {
  it('replaces the rule, bumps the version and leaves out stages keep their value', async () => {
    const saved = await save(rule({ stage_probabilities: { pilot: 70 } }), 1);
    expect(saved.version).toBe(2);
    expect(saved.value_mode).toBe('stripe');
    expect(saved.pricing.offer.map((o) => o.product_id)).toEqual(['prod_seats', 'prod_plans']);
    expect(saved.pricing.stage_probabilities).toEqual({
      inbound: 10,
      contacted: 35,
      demo: 55,
      pilot: 70,
    });
    // A deal with no price keeps its stored value: no value changes.
    expect((await deal('D-1')).value_cents).toBe(480_000);
    expect((await column('pilot')).weighted_cents).toBe(1_344_000 + 672_000);
  });

  it('answers 412 to a stale If-Match with the current version, and applies nothing', async () => {
    await save(rule({ stage_probabilities: { pilot: 70 } }), 1);
    const stale = await patch(
      PIPELINE,
      { pricing: rule({ stage_probabilities: { pilot: 5 } }) },
      match(1),
    );
    expect(stale.status).toBe(412);
    expect((await json<Problem>(stale)).current_version).toBe(2);
    const p = await pipeline();
    expect(p.version).toBe(2);
    expect(p.pricing.stage_probabilities['pilot']).toBe(70);
  });

  it('refuses an invalid rule with 422 crm.pricing_invalid and saves nothing', async () => {
    const before = await pipeline();
    const cases: [Record<string, unknown>, string][] = [
      [rule({ offer: [] }), '/pricing/offer'],
      [{ ...rule(), mode: 'bogus' }, '/pricing/mode'],
      [{ ...rule(), unit_label: '  ' }, '/pricing/unit_label'],
      [{ ...rule(), stage_probabilities: { demo: 120 } }, '/pricing/stage_probabilities/demo'],
      [{ ...rule(), stage_probabilities: { won: 50 } }, '/pricing/stage_probabilities/won'],
      [{ ...rule(), counted_field: { entity: 'company', key: 'tools' } }, '/pricing/counted_field'],
      [{ ...rule(), offer: [{ product_id: 'prod_ghost' }] }, '/pricing/offer/0/product_id'],
      [
        { ...rule(), offer: [{ product_id: 'prod_plans', price_id: 'price_seat_month' }] },
        '/pricing/offer/0/price_id',
      ],
    ];
    for (const [pricing, pointer] of cases) {
      const response = await patch(PIPELINE, { pricing }, match(1));
      expect(response.status).toBe(422);
      const problem = await json<Problem>(response);
      expect(problem.code).toBe('crm.pricing_invalid');
      expect(problem.errors?.map((e) => e.pointer)).toContain(pointer);
    }
    expect((await patch(PIPELINE, { pricing: null }, match(1))).status).toBe(422);
    // Offering only prices that cannot be offered is the same refusal.
    const metered = rule({ offer: [{ product_id: 'prod_seats', price_id: 'price_runs_metered' }] });
    expect((await patch(PIPELINE, { pricing: metered }, match(1))).status).toBe(422);
    expect(await pipeline()).toEqual(before);
  });

  it('lets only admins change or preview the rule', async () => {
    startMockSession(tom);
    expect((await patch(PIPELINE, { pricing: rule() }, match(1))).status).toBe(403);
    expect((await post(`${PIPELINE}:previewPricing`, { pricing: rule() })).status).toBe(403);
    expect(
      (await post(`${PIPELINE}:linkDeals`, { price_id: 'price_seat_month', deals: [] })).status,
    ).toBe(403);
    startMockSession(maya);
    expect((await pipeline()).version).toBe(1);
  });
});

describe(':previewPricing', () => {
  it('writes nothing and reports the old and new totals', async () => {
    const draft = rule({ stage_probabilities: { pilot: 50 } });
    const response = await post(`${PIPELINE}:previewPricing`, { pricing: draft });
    expect(response.status).toBe(200);
    const preview = await json<Preview>(response);
    expect(preview).toMatchObject({ open: 9, changed: 0, kept: 0, gone: 0 });
    expect(preview.old_total_cents).toBe(preview.new_total_cents);
    expect(preview.old_one_time_cents).toBe(0);
    expect(preview.new_weighted_cents).toBeLessThan(preview.old_weighted_cents);
    expect((await pipeline()).version).toBe(1);
  });

  it('counts the deals that change, the typed values that are kept and the prices no longer offered', async () => {
    await save(rule());
    // A deal with no price computes nothing, so only priced deals can change with the rule.
    const priced = [
      ['D-1', 'price_seat_month'],
      ['D-3', 'price_seat_month'],
      ['D-4', 'price_seat_volume'],
      ['D-6', 'price_seat_year'],
      ['D-7', 'price_seat_graduated'],
      ['D-8', 'price_seat_pack'],
    ] as const;
    for (const [k, price] of priced) await pick(k, price);
    // D-2 has a typed value (an override): it is kept whatever the rule says.
    expect((await patch('deals/D-2', { value_cents: 50_000 })).status).toBe(200);
    const bySize = await json<Preview>(
      await post(`${PIPELINE}:previewPricing`, {
        pricing: rule({ counted_field: { entity: 'company', key: 'org_size' } }),
      }),
    );
    expect(bySize.kept).toBe(1);
    expect(bySize.changed).toBeGreaterThan(5);
    expect(bySize.new_total_cents).not.toBe(bySize.old_total_cents);
    const plansOnly = await json<Preview>(
      await post(`${PIPELINE}:previewPricing`, {
        pricing: rule({ offer: [{ product_id: 'prod_plans', quantity_one: true }] }),
      }),
    );
    expect(plansOnly.gone).toBe(priced.length);
    expect(plansOnly.changed).toBe(0);
    // Switching to Manual freezes values: nothing changes, nothing is gone.
    const manual = await json<Preview>(
      await post(`${PIPELINE}:previewPricing`, { pricing: rule({ mode: 'manual', offer: [] }) }),
    );
    expect(manual).toMatchObject({ changed: 0, kept: 0, gone: 0 });
    expect(manual.new_total_cents).toBe(manual.old_total_cents);
  });

  it('refuses an invalid draft with the field errors', async () => {
    const response = await post(`${PIPELINE}:previewPricing`, { pricing: rule({ offer: [] }) });
    expect(response.status).toBe(422);
    expect((await json<Problem>(response)).code).toBe('crm.pricing_invalid');
  });
});

describe('stage hints', () => {
  it('returns one hint per open stage, counts only, null below 20 closed deals', async () => {
    const response = await request(`${PIPELINE}/stage-hints`);
    expect(response.status).toBe(200);
    const body = await json<{
      pipeline: string;
      items: {
        stage: string;
        closed: number;
        won: number;
        min_closed: number;
        window_months: number;
        suggested_pct: number | null;
      }[];
    }>(response);
    expect(body.pipeline).toBe('sales');
    expect(body.items.map((h) => h.stage)).toEqual(['inbound', 'contacted', 'demo', 'pilot']);
    expect(body.items.find((h) => h.stage === 'contacted')).toMatchObject({
      closed: 42,
      min_closed: 20,
      window_months: 12,
      suggested_pct: 35,
    });
    expect(body.items.find((h) => h.stage === 'pilot')).toMatchObject({
      closed: 12,
      suggested_pct: null,
    });
    expect(JSON.stringify(body)).not.toMatch(/D-\d/);
    expect((await request('crm/pipelines/other/stage-hints')).status).toBe(404);
  });
});

describe('picking a price and a quantity on a deal', () => {
  it('refuses a price the pipeline does not offer with 422 crm.price_not_offered', async () => {
    // Nothing is offered until a rule is saved.
    const before = await patch('deals/D-1', { price_id: 'price_seat_month' });
    expect(before.status).toBe(422);
    expect((await json<Problem>(before)).code).toBe('crm.price_not_offered');
    await save(rule());
    for (const id of [
      'price_runs_metered',
      'price_seat_gbp',
      'price_seat_2025',
      'price_onboarding',
      'price_custom',
      'price_addon_legacy',
      'price_services_ghost',
    ]) {
      const response = await patch('deals/D-1', { price_id: id });
      expect(response.status).toBe(422);
      expect((await json<Problem>(response)).code).toBe('crm.price_not_offered');
    }
    expect((await deal('D-1')).price).toBeNull();
    await save(rule({ mode: 'manual', offer: [] }));
    expect((await patch('deals/D-1', { price_id: 'price_seat_month' })).status).toBe(422);
  });

  it('snapshots the price and computes the value, what Stripe bills and the weighted value', async () => {
    await save(rule());
    const d = await pick('D-1', 'price_seat_month');
    expect(d.price).toMatchObject({
      price_id: 'price_seat_month',
      nickname: 'Per seat, monthly',
      active_in_stripe: true,
      quantity_one: false,
    });
    expect(d).toMatchObject({
      value_cents: 480_000,
      computed_value_cents: 480_000,
      value_overridden: false,
      billed_cents: 480_000,
      effective_quantity: 60,
      quantity: null,
      weighted_value_cents: 48_000,
    });
    // Volume: 400 seats fall in the last bracket, so every unit costs $40.
    expect(await pick('D-4', 'price_seat_volume')).toMatchObject({
      billed_cents: 1_600_000,
      value_cents: 1_600_000,
      weighted_value_cents: 560_000,
    });
    // Graduated: 100 x $80 + 150 x $50 + 350 x $40.
    expect(await pick('D-7', 'price_seat_graduated')).toMatchObject({
      billed_cents: 2_950_000,
      value_cents: 2_950_000,
    });
    // Annual: $800 x 85 a year is $5,667 a month.
    expect(await pick('D-6', 'price_seat_year')).toMatchObject({
      billed_cents: 6_800_000,
      value_cents: 566_667,
      effective_quantity: 85,
    });
    // A pack per 10, rounded up: 240 seats are 24 packs.
    expect(await pick('D-8', 'price_seat_pack')).toMatchObject({
      billed_cents: 1_200_000,
      value_cents: 1_200_000,
      effective_quantity: 240,
    });
    // A plan counts one unit whatever the company's seat count.
    expect(await pick('D-9', 'price_plan_business')).toMatchObject({
      billed_cents: 149_900,
      value_cents: 149_900,
      effective_quantity: 1,
    });
    // The board follows: Brightline 400 seats at $40 and Mosaic 70 at its stored value.
    expect(await column('contacted')).toMatchObject({
      total_cents: 1_600_000 + 70 * 8000,
      weighted_cents: Math.round((1_600_000 + 70 * 8000) * 0.35),
    });
  });

  it('types a quantity and goes back to the field, and refuses a bad one', async () => {
    await save(rule());
    await pick('D-1', 'price_seat_month');
    const typed = await json<DealView>(await patch('deals/D-1', { quantity: 85 }));
    expect(typed).toMatchObject({ quantity: 85, effective_quantity: 85, value_cents: 680_000 });
    const field = await json<DealView>(await patch('deals/D-1', { quantity: null }));
    expect(field).toMatchObject({ quantity: null, effective_quantity: 60, value_cents: 480_000 });
    expect((await patch('deals/D-1', { quantity: -1 })).status).toBe(422);
    expect((await patch('deals/D-1', { quantity: 1.5 })).status).toBe(422);
    expect((await patch('deals/D-1', { quantity: 0 })).status).toBe(200);
    expect((await deal('D-1')).value_cents).toBe(0);
    // A pack price rounds the typed quantity up: 85 seats are 9 packs.
    await pick('D-2', 'price_seat_pack', 85);
    expect((await deal('D-2')).billed_cents).toBe(450_000);
  });

  it('overrides the value and resets it to the computed one', async () => {
    await save(rule());
    await pick('D-1', 'price_seat_month');
    const over = await json<DealView>(await patch('deals/D-1', { value_cents: 100_000 }));
    expect(over).toMatchObject({
      value_cents: 100_000,
      value_overridden: true,
      value_is_manual: true,
      computed_value_cents: 480_000,
      weighted_value_cents: 10_000,
    });
    const reset = await json<DealView>(await patch('deals/D-1', { value_cents: null }));
    expect(reset).toMatchObject({ value_cents: 480_000, value_overridden: false });
    expect(reset.value_is_manual).toBe(false);
  });

  it('removes the price with price_id null: the deal keeps its current amount, nothing is computed', async () => {
    await save(rule());
    // Brightline: 400 seats at $40 is $16,000 a month; the amount stays where it is.
    await pick('D-4', 'price_seat_volume');
    const gone = await json<DealView>(await patch('deals/D-4', { price_id: null }));
    expect(gone.price).toBeNull();
    expect(gone.value_cents).toBe(1_600_000);
    expect(gone.value_one_time_cents ?? null).toBeNull();
    expect(gone.computed_value_cents).toBeNull();
    expect(gone.effective_quantity).toBe(400);
  });

  it('removes a one-time price: the amount stays one-time', async () => {
    await save(WITH_SERVICES);
    await pick('D-5', 'price_onboarding');
    const gone = await json<DealView>(await patch('deals/D-5', { price_id: null }));
    expect(gone.price).toBeNull();
    expect(gone.value_cents).toBeNull();
    expect(gone.value_one_time_cents).toBe(250_000);
    expect(gone.computed_one_time_cents ?? null).toBeNull();
  });

  it('lets a deal keep a price archived in Stripe and re-pick it, but offers it to no other deal', async () => {
    await save(rule());
    await pick('D-1', 'price_seat_month');
    mockPricing.archived.add('price_seat_month');
    const d = await deal('D-1');
    expect(d.price?.active_in_stripe).toBe(false);
    expect(d.value_cents).toBe(480_000);
    expect((await patch('deals/D-1', { price_id: 'price_seat_month' })).status).toBe(200);
    expect((await patch('deals/D-2', { price_id: 'price_seat_month' })).status).toBe(422);
  });

  it('shows the price, quantity and marks on the card as well', async () => {
    await save(rule());
    await pick('D-1', 'price_seat_month', 70);
    const card = (await column('inbound')).cards.find((c) => c.deal === 'D-1');
    expect(card).toMatchObject({
      quantity: 70,
      effective_quantity: 70,
      billed_cents: 560_000,
      value_cents: 560_000,
      computed_value_cents: 560_000,
      value_overridden: false,
    });
    expect(card?.price?.price_id).toBe('price_seat_month');
  });
});

describe(':linkDeals (M2: dry run and skipped)', () => {
  it('reports what would be linked and why a deal is skipped, and changes nothing on a dry run', async () => {
    await save(rule());
    const body = {
      price_id: 'price_seat_volume',
      deals: ['D-1', 'D-4', 'D-10', 'D-12', 'D-99'],
      dry_run: true,
    };
    const response = await post(`${PIPELINE}:linkDeals`, body);
    expect(response.status).toBe(200);
    const result = await json<Link>(response);
    // D-1 has 60 seats: volume gives $80 each, exactly its stored value. D-4 has 400: $40 each.
    // Closed deals (D-10 won, D-12 lost) are linked without touching their value.
    expect(result.linked).toEqual(['D-1', 'D-10', 'D-12']);
    expect(result.skipped).toEqual([
      { deal: 'D-4', reason: 'value_differs' },
      { deal: 'D-99', reason: 'not_found' },
    ]);
    expect((await deal('D-1')).price).toBeNull();
  });

  it('links without changing any value, then skips what is already priced', async () => {
    await save(rule());
    const before = await board();
    const body = { price_id: 'price_seat_volume', deals: ['D-1', 'D-2', 'D-10'] };
    const result = await json<Link>(await post(`${PIPELINE}:linkDeals`, body));
    expect(result.linked).toEqual(['D-1', 'D-2', 'D-10']);
    expect((await deal('D-1')).price?.price_id).toBe('price_seat_volume');
    const after = await board();
    expect(after.map((c) => [c.key, c.total_cents, c.weighted_cents])).toEqual(
      before.map((c) => [c.key, c.total_cents, c.weighted_cents]),
    );
    const again = await json<Link>(await post(`${PIPELINE}:linkDeals`, body));
    expect(again.linked).toEqual([]);
    expect(again.skipped.map((s) => s.reason)).toEqual([
      'already_priced',
      'already_priced',
      'already_priced',
    ]);
  });

  it('links an overridden deal and keeps its typed value, and skips a deal with no quantity', async () => {
    await save(rule());
    await patch('deals/D-4', { value_cents: 1 });
    const created = await post('companies', {
      name: 'Alder Software',
      website: 'https://www.alder-software.example/pricing',
      deal: { stage: 'inbound' },
    });
    expect(created.status).toBe(201);
    const company = await json<{ deal: { key: string } }>(created);
    const result = await json<Link>(
      await post(`${PIPELINE}:linkDeals`, {
        price_id: 'price_seat_volume',
        deals: ['D-4', company.deal.key],
      }),
    );
    expect(result.linked).toEqual(['D-4']);
    expect(result.skipped).toEqual([{ deal: company.deal.key, reason: 'no_quantity' }]);
    expect(await deal('D-4')).toMatchObject({ value_cents: 1, value_overridden: true });
  });

  it('refuses a price that is not offered and a body that is not valid', async () => {
    await save(rule());
    const notOffered = await post(`${PIPELINE}:linkDeals`, {
      price_id: 'price_onboarding',
      deals: ['D-1'],
    });
    expect(notOffered.status).toBe(422);
    expect((await json<Problem>(notOffered)).code).toBe('crm.price_not_offered');
    const many = Array.from({ length: 501 }, (_, i) => `D-${String(i + 1)}`);
    expect(
      (await post(`${PIPELINE}:linkDeals`, { price_id: 'price_seat_month', deals: many })).status,
    ).toBe(422);
    expect((await post(`${PIPELINE}:linkDeals`, { deals: ['D-1'] })).status).toBe(422);
  });
});

describe('totals, one-time amounts and closed deals', () => {
  it('keeps a one-time $2,500 deal out of the MRR figures and through Manual and back (M4)', async () => {
    await save(WITH_SERVICES);
    const picked = await pick('D-5', 'price_onboarding');
    expect(picked).toMatchObject({
      value_cents: null,
      value_one_time_cents: 250_000,
      computed_one_time_cents: 250_000,
      computed_value_cents: null,
      billed_cents: 250_000,
      effective_quantity: 1,
      value_overridden: false,
      weighted_value_cents: null,
    });
    const contacted = await column('contacted');
    // Brightline's 400 seats only; the one-time amount is its own figure.
    expect(contacted).toMatchObject({
      total_cents: 400 * 8000,
      one_time_cents: 250_000,
      without_value: 0,
    });
    expect(contacted.weighted_cents).toBe(Math.round(400 * 8000 * 0.35));

    // Manual: the amount freezes as a typed one-time amount.
    await save({ ...WITH_SERVICES, mode: 'manual', offer: [] });
    expect(await deal('D-5')).toMatchObject({
      value_cents: null,
      value_one_time_cents: 250_000,
      computed_one_time_cents: null,
      value_overridden: false,
      value_is_manual: true,
    });
    expect(await deal('D-1')).toMatchObject({ value_cents: 480_000, computed_value_cents: null });
    expect((await column('contacted')).one_time_cents).toBe(250_000);

    // Back to Stripe: the typed amount is kept as an override of the price's one-time value.
    await save(WITH_SERVICES);
    expect(await deal('D-5')).toMatchObject({
      value_cents: null,
      value_one_time_cents: 250_000,
      computed_one_time_cents: 250_000,
      value_overridden: true,
    });
    const edited = await json<DealView>(await patch('deals/D-5', { value_cents: 300_000 }));
    expect(edited).toMatchObject({
      value_cents: null,
      value_one_time_cents: 300_000,
      computed_one_time_cents: 250_000,
      value_overridden: true,
    });
    const reset = await json<DealView>(await patch('deals/D-5', { value_cents: null }));
    expect(reset).toMatchObject({
      value_cents: null,
      value_one_time_cents: 250_000,
      computed_one_time_cents: 250_000,
      value_overridden: false,
    });
    expect(await column('contacted')).toMatchObject({
      total_cents: 400 * 8000,
      one_time_cents: 250_000,
    });
  });

  it('counts deals with neither a monthly nor a one-time value as without a value', async () => {
    await save(rule());
    await pick('D-1', 'price_seat_month');
    const created = await post('companies', {
      name: 'Alder Software',
      website: 'https://www.alder-software.example/pricing',
      deal: { stage: 'inbound' },
    });
    expect(created.status).toBe(201);
    const inbound = await column('inbound');
    expect(inbound.without_value).toBe(1);
    expect(inbound.total_cents).toBe((60 + 30 + 25) * 8000);
  });

  it('lets a closed deal keep its value when the rule changes (ADR-0111 j)', async () => {
    await save(rule());
    // Priced deals follow the rule; a deal with no price computes nothing.
    await pick('D-1', 'price_seat_month');
    await pick('D-2', 'price_seat_month');
    expect((await post('deals/D-1:close', { outcome: 'won' })).status).toBe(200);
    const closedBefore = await deal('D-1');
    const wonBefore = await deal('D-10');
    await save(rule({ counted_field: { entity: 'company', key: 'org_size' } }), 2);
    expect((await deal('D-1')).value_cents).toBe(closedBefore.value_cents);
    expect((await deal('D-10')).value_cents).toBe(wonBefore.value_cents);
    // An open deal follows the rule: Tessellate counts 45 people now, not 30 seats.
    expect((await deal('D-2')).value_cents).toBe(45 * 8000);
    // Reopened, a deal is valued again.
    expect((await post('deals/D-1:reopen', { stage: 'inbound' })).status).toBe(200);
    expect((await deal('D-1')).value_cents).toBe(220 * 8000);
  });
});

describe('the evaluator and the demo seed', () => {
  it('rounds MRR half up and handles weekly, daily and zero quantity', () => {
    const base = catalogPrices(true).find((p) => p.price_id === 'price_seat_month');
    if (!base) throw new Error('No seat price');
    const snap = snapshotOf(base, mockPricing.rule);
    expect(
      evaluateSnapshot({ ...snap, interval: 'week', unit_amount_decimal: '12000' }, 1),
    ).toMatchObject({ billed: 12_000, mrr: 52_000 });
    expect(
      evaluateSnapshot({ ...snap, interval: 'day', unit_amount_decimal: '1000' }, 1)?.mrr,
    ).toBe(30_417);
    expect(evaluateSnapshot(snap, 0)).toMatchObject({ billed: 0, mrr: 0 });
    const volume = catalogPrices(true).find((p) => p.price_id === 'price_seat_volume');
    if (!volume) throw new Error('No volume price');
    const tiered = snapshotOf(volume, mockPricing.rule);
    expect(evaluateSnapshot(tiered, 99)?.billed).toBe(792_000);
    expect(evaluateSnapshot(tiered, 100)?.billed).toBe(500_000);
  });

  it('seeds a pipeline of priced deals for the visual cases', async () => {
    seedMockPricingDemo();
    const p = await pipeline();
    expect(p.value_mode).toBe('stripe');
    expect((await deal('D-4')).price?.price_id).toBe('price_seat_volume');
    expect(await deal('D-7')).toMatchObject({ value_cents: 2_000_000, value_overridden: true });
    expect((await deal('D-5')).value_one_time_cents).toBe(250_000);
  });
});
