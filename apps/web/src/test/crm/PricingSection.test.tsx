import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { mockCrm, seedMockPricingDemo } from '@/mocks/crm';
import { mockPricing } from '@/mocks/crm-pricing';
import { problem } from '@/mocks/http';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects, setCommittedSlug } from '@/shell/projects/store';
import { runAxe } from '../axe';
import { open, queryClient, server, setProjectCurrency, setupCrmWorld } from './harness';

setupCrmWorld();

/** Admin > CRM pricing (CP2 T2): the section is `/admin/crm.pricing` (plan D1). */
const URL_OF_SECTION = '/admin/crm.pricing';

interface Sent {
  method: string;
  path: string;
  query: URLSearchParams;
  headers: Headers;
  /** The JSON body, if any. */
  body: Promise<Record<string, unknown> | undefined>;
}

const stops: (() => void)[] = [];
afterEach(() => {
  for (const stop of stops.splice(0)) stop();
  resetProjects();
});

/** The one project of the workspace while isolation is off: the first of the bootstrap. */
function bootProject(slug: string, isolation = false) {
  initProjects({
    ...mockBootstrap,
    isolation,
    projects: [
      {
        id: '019a0000-0000-7000-8000-0000000000a1',
        slug,
        name: slug,
        role: 'admin',
        modules: [{ id: 'crm', enabled: true }],
      },
    ],
  });
}

/** The requests the app sends from now on. */
function watch(): Sent[] {
  const sent: Sent[] = [];
  const onStart = ({ request }: { request: Request }) => {
    const copy = request.clone();
    sent.push({
      method: request.method,
      path: new URL(request.url).pathname,
      query: new URL(request.url).searchParams,
      headers: request.headers,
      body: copy
        .text()
        .then((text) =>
          text === '' ? undefined : (JSON.parse(text) as Record<string, unknown> | undefined),
        ),
    });
  };
  server.events.on('request:start', onStart);
  stops.push(() => {
    server.events.removeListener('request:start', onStart);
  });
  return sent;
}

const isSave = (s: Sent) => s.method === 'PATCH' && /\/crm\/pipelines\/[^/:]+$/.test(s.path);
const isPreview = (s: Sent) => s.path.endsWith(':previewPricing');
const isLink = (s: Sent) => s.path.endsWith(':linkDeals');

const panel = async (name: string) => within(await screen.findByRole('region', { name }));
/** The row of an offered price, found by its checkbox. */
const priceRow = async (name: string) => {
  const box = await screen.findByRole('checkbox', { name: `Offer ${name}` });
  const row = box.closest('tr');
  if (!row) throw new Error(`no row for ${name}`);
  return within(row);
};
const saveButton = () => screen.queryByRole('button', { name: 'Save pricing' });
const field = (name: string) => screen.findByRole('textbox', { name });

async function setUnit(text: string) {
  const input = await field('Unit, singular');
  await userEvent.clear(input);
  await userEvent.type(input, text);
}

const problemJson = (status: number, code: string, message: string) =>
  problem(status, code, message, {
    errors: [{ pointer: '/pricing', code: 'invalid', message }],
  });

describe('Admin pricing: source and mode (CP2 T2)', { timeout: 30_000 }, () => {
  it('shows the Stripe account read from Revenue with its sync time and a way to open Revenue', async () => {
    await open(URL_OF_SECTION);
    const settings = await panel('Pipeline pricing');
    expect(await settings.findByText('Main account')).toBeVisible();
    expect(settings.getByText('Connected')).toBeVisible();
    expect(settings.getByText(/^synced \d{2}:\d{2}$/)).toBeVisible();
    expect(settings.getByRole('link', { name: 'Open Revenue' })).toHaveAttribute(
      'href',
      '/revenue',
    );
    // The currency has its own panel above.
    expect(settings.queryByText('Currency')).toBeNull();
  });

  it('says to connect Stripe in Revenue on 409 revenue.no_source, and the rest still works', async () => {
    mockPricing.catalog = 'no_source';
    await open(URL_OF_SECTION);
    const settings = await panel('Pipeline pricing');
    expect(
      await settings.findByRole('link', { name: 'Connect Stripe in Revenue' }),
    ).toHaveAttribute('href', '/revenue');
    expect(screen.queryByRole('region', { name: 'Offered prices' })).toBeNull();
    expect(await screen.findByRole('region', { name: 'Win probability by stage' })).toBeVisible();
  });

  it('says "Prices unavailable, try again" on a 503 and the rest of the screen still works', async () => {
    mockPricing.catalog = 'unavailable';
    await open(URL_OF_SECTION);
    expect(await screen.findByText('Prices unavailable, try again')).toBeVisible();
    expect(screen.queryByRole('region', { name: 'Offered prices' })).toBeNull();
    const settings = await panel('Pipeline pricing');
    await userEvent.click(settings.getByRole('button', { name: 'Manual' }));
    expect(await settings.findByText('Nothing to configure')).toBeVisible();
    expect(await screen.findByRole('region', { name: 'Win probability by stage' })).toBeVisible();
    expect(saveButton()).toBeVisible();
  });

  it('edits the unit label and the counted field in a draft, and saves the whole rule with If-Match and an idempotency key', async () => {
    // A Stripe rule must offer a price (the server refuses an empty offer), so start from the demo rule.
    seedMockPricingDemo();
    const baseVersion = mockCrm.pipelineVersion;
    const sent = watch();
    await open(URL_OF_SECTION);
    expect(saveButton()).toBeNull();
    await setUnit('licence');
    await userEvent.selectOptions(await screen.findByRole('combobox', { name: 'Counted field' }), [
      'Org size',
    ]);
    await userEvent.click(await screen.findByRole('button', { name: 'Save pricing' }));
    await waitFor(() => {
      expect(sent.some(isSave)).toBe(true);
    });
    const save = sent.find(isSave);
    expect(save?.headers.get('If-Match')).toBe(`"${String(baseVersion)}"`);
    expect(save?.headers.get('Idempotency-Key') ?? '').not.toBe('');
    expect(await save?.body).toMatchObject({
      pricing: {
        mode: 'stripe',
        unit_label: 'licence',
        counted_field: { entity: 'company', key: 'org_size' },
      },
    });
    await waitFor(() => {
      expect(saveButton()).toBeNull();
    });
    expect(mockPricing.rule.unit_label).toBe('licence');
  });

  it('offers the integer fields of companies and deals as the counted field, and no other number', async () => {
    const def = (entity: string, key: string, label: string, options: object) => ({
      entity,
      key,
      label,
      type: 'number',
      options,
      position: 0,
      required: false,
    });
    server.use(
      http.get('/api/v1/crm/fields', () =>
        HttpResponse.json([
          def('company', 'org_size', 'Org size', { integer: true }),
          def('company', 'budget', 'Budget', { integer: false }),
          def('deal', 'seats_asked', 'Seats asked', { integer: true }),
          def('deal', 'discount', 'Discount rate', {}),
        ]),
      ),
    );
    const sent = watch();
    await open(URL_OF_SECTION);
    const select = await screen.findByRole('combobox', { name: 'Counted field' });
    expect(await within(select).findByRole('option', { name: 'Org size' })).toBeVisible();
    expect(within(select).queryByRole('option', { name: 'Budget' })).toBeNull();
    expect(within(select).queryByRole('option', { name: 'Discount rate' })).toBeNull();
    expect(within(select).getByRole('option', { name: 'Seats asked (deal)' })).toBeVisible();

    await userEvent.selectOptions(select, 'Seats asked (deal)');
    await userEvent.click(await screen.findByRole('button', { name: 'Save pricing' }));
    await waitFor(() => {
      expect(sent.some(isSave)).toBe(true);
    });
    expect(await sent.find(isSave)?.body).toMatchObject({
      pricing: { counted_field: { entity: 'deal', key: 'seats_asked' } },
    });
  });

  it('gives a member no screen and no catalog read', async () => {
    const sent = watch();
    await open(URL_OF_SECTION, { user: 1 });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(sent.filter((s) => s.path.includes('/revenue/catalog'))).toHaveLength(0);
  });
});

describe('Admin pricing: offered prices (CP2 T2)', { timeout: 30_000 }, () => {
  it('lists the products and prices with what Stripe bills and the quantity basis', async () => {
    await open(URL_OF_SECTION);
    const offered = await panel('Offered prices');
    expect(
      await offered.findByRole('checkbox', { name: 'Offer all prices of Acme seats' }),
    ).toBeVisible();
    expect(offered.getByRole('checkbox', { name: 'Offer all prices of Acme plans' })).toBeVisible();
    expect(offered.getByRole('checkbox', { name: 'Offer all prices of Services' })).toBeVisible();

    const monthly = await priceRow('Per seat, monthly');
    expect(monthly.getByText('$80 per seat / mo')).toBeVisible();
    expect(monthly.getByRole('combobox', { name: 'Quantity of Per seat, monthly' })).toHaveValue(
      'field',
    );
    expect((await priceRow('Per seat, annual')).getByText('$800 per seat / yr')).toBeVisible();
    expect(
      (await priceRow('Volume, monthly')).getByText('Volume $80 · $50 · $40 per seat / mo'),
    ).toBeVisible();
    expect(
      (await priceRow('Graduated, monthly')).getByText('Graduated $80 · $50 · $40 per seat / mo'),
    ).toBeVisible();
    expect(
      (await priceRow('Pack of 10 seats, monthly')).getByText(
        '$500 per pack of 10 seats, rounded up / mo',
      ),
    ).toBeVisible();
  });

  it('asks the catalog in the project currency, so prices read in it', async () => {
    const sent = watch();
    await open(URL_OF_SECTION);
    const eur = await priceRow('Per seat, monthly (EUR list)');
    expect(eur.getByText('$80 per seat / mo')).toBeVisible();
    const catalogReads = sent.filter((s) => s.path === '/api/v1/revenue/catalog/prices');
    expect(catalogReads.length).toBeGreaterThan(0);
    for (const read of catalogReads) expect(read.query.get('currency')).toBe('USD');
  });

  it('asks the catalog for the project currency: a project in EUR sends currency=EUR (CP3a)', async () => {
    setProjectCurrency('EUR');
    const sent = watch();
    await open(URL_OF_SECTION);
    await priceRow('Per seat, monthly (EUR list)');
    const catalogReads = sent.filter((s) => s.path === '/api/v1/revenue/catalog/prices');
    expect(catalogReads.length).toBeGreaterThan(0);
    for (const read of catalogReads) expect(read.query.get('currency')).toBe('EUR');
  });

  it('lists the prices that cannot be offered with their reasons, and one-time prices are off by default', async () => {
    await open(URL_OF_SECTION);
    const offered = await panel('Offered prices');
    await offered.findByRole('checkbox', { name: 'Offer Per seat, monthly' });
    const rowOf = (name: string) => {
      const row = offered.getByText(name).closest('tr');
      if (!row) throw new Error(`no row for ${name}`);
      return within(row);
    };
    expect(rowOf('Per seat, monthly (2025)').getByText('Archived in Stripe')).toBeVisible();
    expect(
      rowOf('Metered agent runs').getByText('Metered: there is no quantity to estimate'),
    ).toBeVisible();
    expect(
      rowOf('Per seat, monthly (GBP list)').getByText('No USD price; nothing is converted'),
    ).toBeVisible();
    expect(rowOf('Pay what you choose').getByText('The customer chooses the amount')).toBeVisible();
    expect(
      rowOf('Retired add-on, monthly').getByText('Its product is archived in Stripe'),
    ).toBeVisible();
    expect(
      rowOf('Onboarding, one time').getByText('One-time prices are off for this pipeline'),
    ).toBeVisible();
    expect(screen.queryByRole('checkbox', { name: 'Offer Onboarding, one time' })).toBeNull();

    const toggle = within(screen.getByRole('group', { name: 'One-time prices' }));
    await userEvent.click(toggle.getByRole('button', { name: 'Offer' }));
    const onboarding = await priceRow('Onboarding, one time');
    expect(onboarding.getByText('$2,500 one time')).toBeVisible();
    expect(onboarding.getByText('One time, not in MRR')).toBeVisible();
  });

  it('a price box and a product box change the draft, and one price can count one unit', async () => {
    const sent = watch();
    await open(URL_OF_SECTION);
    const offered = await panel('Offered prices');
    const monthly = await priceRow('Per seat, monthly');
    const quantity = monthly.getByRole('combobox', { name: 'Quantity of Per seat, monthly' });
    expect(quantity).toBeDisabled();

    await userEvent.click(monthly.getByRole('checkbox', { name: 'Offer Per seat, monthly' }));
    expect(quantity).toBeEnabled();
    expect(offered.getByText('Some prices')).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Save pricing' })).toBeEnabled();

    await userEvent.click(
      offered.getByRole('checkbox', { name: 'Offer all prices of Acme seats' }),
    );
    expect(offered.getByText('All eligible prices, including ones added later')).toBeVisible();

    await userEvent.selectOptions(
      (await priceRow('Per seat, annual')).getByRole('combobox', {
        name: 'Quantity of Per seat, annual',
      }),
      'One unit (a plan)',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Save pricing' }));
    await waitFor(() => {
      expect(sent.some(isSave)).toBe(true);
    });
    const body = (await sent.find(isSave)?.body) as {
      pricing: { offer: { product_id: string; price_id?: string; quantity_one: boolean }[] };
    };
    const seats = body.pricing.offer.filter((o) => o.product_id === 'prod_seats');
    // The product entry became one entry per eligible price so the annual price can differ.
    expect(seats.every((o) => o.price_id !== undefined)).toBe(true);
    expect(seats.find((o) => o.price_id === 'price_seat_year')?.quantity_one).toBe(true);
    expect(
      seats.filter((o) => o.price_id !== 'price_seat_year').every((o) => !o.quantity_one),
    ).toBe(true);
  });

  it('a product box offers every eligible price of the product, later ones too', async () => {
    const sent = watch();
    await open(URL_OF_SECTION);
    await userEvent.click(
      await screen.findByRole('checkbox', { name: 'Offer all prices of Acme plans' }),
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Save pricing' }));
    await waitFor(() => {
      expect(sent.some(isSave)).toBe(true);
    });
    const body = (await sent.find(isSave)?.body) as {
      pricing: { offer: Record<string, unknown>[] };
    };
    expect(body.pricing.offer).toEqual([{ product_id: 'prod_plans', quantity_one: false }]);
  });

  it('shows plans as one unit when the saved rule says so', async () => {
    seedMockPricingDemo();
    await open(URL_OF_SECTION);
    const team = await priceRow('Team, monthly');
    expect(team.getByRole('combobox', { name: 'Quantity of Team, monthly' })).toHaveValue('one');
    expect(team.getByText('$499 / mo')).toBeVisible();
    const month = await priceRow('Per seat, monthly');
    expect(month.getByRole('combobox', { name: 'Quantity of Per seat, monthly' })).toHaveValue(
      'field',
    );
  });
});

describe('Admin pricing: win probability and the preview (CP2 T2)', { timeout: 30_000 }, () => {
  it('suggests from history with Apply, says when there is too little history, and fixes won and lost', async () => {
    await open(URL_OF_SECTION);
    const stages = await panel('Win probability by stage');
    expect(await stages.findByText('History suggests 35 % (from 42 closed deals)')).toBeVisible();
    expect(stages.getByText('Not enough history yet (12 of 20)')).toBeVisible();
    // The ladder already equals three of the suggestions.
    expect(stages.getAllByText('Applied')).toHaveLength(3);
    expect(stages.queryByRole('button', { name: /^Apply / })).toBeNull();
    expect(stages.queryByRole('textbox', { name: 'Won win probability' })).toBeNull();
    expect(stages.queryByRole('textbox', { name: 'Lost win probability' })).toBeNull();
    expect(stages.getByText('100 %')).toBeVisible();
    expect(stages.getAllByText('fixed')).toHaveLength(2);

    const contacted = stages.getByRole('textbox', { name: 'Contacted win probability' });
    await userEvent.clear(contacted);
    await userEvent.type(contacted, '20');
    expect(contacted).toHaveValue('20');
    await userEvent.click(stages.getByRole('button', { name: 'Apply 35 % to Contacted' }));
    expect(contacted).toHaveValue('35');
    expect(await screen.findByRole('button', { name: 'Save pricing' })).toBeVisible();
    // Apply only edits the draft: nothing was saved.
    expect(mockPricing.saved).toBe(false);
  });

  it('shows what saving changes from the server, with old and new totals and the prices no longer offered', async () => {
    const sent = watch();
    server.use(
      http.post('/api/v1/crm/pipelines/:slug\\:previewPricing', () =>
        HttpResponse.json({
          open: 5,
          changed: 3,
          kept: 1,
          gone: 2,
          old_total_cents: 2_160_000,
          new_total_cents: 1_980_000,
          old_weighted_cents: 900_000,
          new_weighted_cents: 950_000,
          old_one_time_cents: 0,
          new_one_time_cents: 250_000,
        }),
      ),
    );
    await open(URL_OF_SECTION);
    await setUnit('licence');
    const region = await screen.findByRole('region', { name: 'What saving changes' });
    await waitFor(() => {
      expect(region).toHaveTextContent('3 open deals change value');
    });
    expect(region).toHaveTextContent('Unsaved changes');
    expect(region).toHaveTextContent('1 overridden or typed value keeps its value');
    expect(region).toHaveTextContent('2 open deals use prices you no longer offer');
    expect(region).toHaveTextContent('$21,600/mo → $19,800/mo (−$1,800/mo)');
    expect(region).toHaveTextContent('$9,000/mo → $9,500/mo (+$500/mo)');
    expect(region).toHaveTextContent('$0 → $2,500');
    // The last preview request carries the draft.
    const previews = sent.filter(isPreview);
    expect(previews.length).toBeGreaterThan(0);
    const last = previews[previews.length - 1];
    expect(await last?.body).toMatchObject({ pricing: { unit_label: 'licence' } });
  });

  it('blocks Save and says why when a unit name is blank', async () => {
    await open(URL_OF_SECTION);
    await userEvent.clear(await field('Unit, plural'));
    const region = await panel('What saving changes');
    expect(await region.findByText('Give the counted unit a name.')).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Save pricing' })).toBeDisabled();
  });
});

describe('Admin pricing: saving (CP2 T2)', { timeout: 30_000 }, () => {
  it('shows a 422 inline and keeps the draft', async () => {
    server.use(
      http.patch('/api/v1/crm/pipelines/:slug', () =>
        problemJson(
          422,
          'crm.pricing_invalid',
          'Offer at least one Stripe price, or switch the pipeline to Manual.',
        ),
      ),
    );
    await open(URL_OF_SECTION);
    await setUnit('licence');
    await userEvent.click(await screen.findByRole('button', { name: 'Save pricing' }));
    const alert = await screen.findByText(
      'Offer at least one Stripe price, or switch the pipeline to Manual.',
      { selector: '[role="alert"] span' },
    );
    expect(alert).toBeVisible();
    expect(await field('Unit, singular')).toHaveValue('licence');
    expect(screen.getByRole('button', { name: 'Save pricing' })).toBeEnabled();
  });

  it('ignores edits while a save is in flight, so a saved draft never hides an unsaved edit', async () => {
    seedMockPricingDemo();
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    // Holds the save, then falls through to the mock's own handler.
    server.use(
      http.patch('/api/v1/crm/pipelines/:slug', async () => {
        await gate;
      }),
    );
    await open(URL_OF_SECTION);
    await setUnit('licence');
    await userEvent.click(await screen.findByRole('button', { name: 'Save pricing' }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Save pricing' })).toBeDisabled();
    });
    // An edit made now is not part of the request in flight: it must not appear at all.
    await userEvent.type(await field('Unit, singular'), 'x');
    expect(await field('Unit, singular')).toHaveValue('licence');
    release();
    await waitFor(() => {
      expect(saveButton()).toBeNull();
    });
    expect(await field('Unit, singular')).toHaveValue('licence');
    expect(mockPricing.rule.unit_label).toBe('licence');
  });

  it('keeps the draft and its base version on a concurrent edit (412), and never resubmits by itself', async () => {
    const sent = watch();
    await open(URL_OF_SECTION);
    await setUnit('licence');
    // Someone else saves the rule; the screen reads the new version while the draft is dirty.
    mockCrm.pipelineVersion += 1;
    await queryClient.invalidateQueries();
    await userEvent.click(await screen.findByRole('button', { name: 'Save pricing' }));
    expect(
      await screen.findByText(/Someone else changed this rule/, {
        selector: '[role="alert"] span',
      }),
    ).toBeVisible();
    expect(await field('Unit, singular')).toHaveValue('licence');
    // The draft keeps the version it was started from, not the refreshed one.
    expect(sent.filter(isSave)).toHaveLength(1);
    expect(sent.filter(isSave)[0]?.headers.get('If-Match')).toBe('"1"');
    // No automatic retry.
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(sent.filter(isSave)).toHaveLength(1);

    // Reload their version asks first and then drops the draft.
    await userEvent.click(screen.getByRole('button', { name: 'Reload their version' }));
    await userEvent.click(screen.getByRole('button', { name: 'Keep my changes' }));
    expect(await field('Unit, singular')).toHaveValue('licence');
    await userEvent.click(screen.getByRole('button', { name: 'Reload their version' }));
    await userEvent.click(screen.getByRole('button', { name: 'Discard and reload' }));
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Save pricing' })).toBeNull();
    });
    expect(await field('Unit, singular')).toHaveValue(mockPricing.rule.unit_label);
    expect(sent.filter(isSave)).toHaveLength(1);
  });
});

describe('Admin pricing: link existing deals (CP2 T2, plan D6)', { timeout: 30_000 }, () => {
  it('suggests the price that gives a deal exactly its value, closed deals included, by company name, and links on click', async () => {
    seedMockPricingDemo();
    const closed = mockCrm.deals.find(
      (d) => (d.status === 'won' || d.status === 'lost') && d.price === null,
    );
    const closedName = mockCrm.companies.find((c) => c.key === closed?.company)?.name;
    if (!closedName) throw new Error('the fixtures have no closed deal without a price');
    const sent = watch();
    await open(URL_OF_SECTION);
    const region = await screen.findByRole('region', { name: 'Link existing deals' });
    await waitFor(() => {
      expect(region).toHaveTextContent(/exactly the same value on/);
    });
    expect(region).toHaveTextContent(closedName);
    expect(region).toHaveTextContent('Linking changes no value.');
    expect(region.textContent).not.toMatch(/\bD-\d+\b/);
    expect(region.textContent).not.toMatch(/\bC-\d+\b/);
    // Only dry runs so far.
    const dry = sent.filter(isLink);
    expect(dry.length).toBeGreaterThan(0);
    for (const request of dry) expect(await request.body).toMatchObject({ dry_run: true });

    const before = sent.filter(isLink).length;
    const [first] = within(region).getAllByRole('button', { name: /^Link \d+ deals?$/ });
    if (!first) throw new Error('no Link button');
    await userEvent.click(first);
    await waitFor(() => {
      expect(sent.filter(isLink).length).toBeGreaterThan(before);
    });
    const real = sent.filter(isLink).slice(before)[0];
    const body = (await real?.body) as { dry_run?: boolean; deals: string[]; price_id: string };
    expect(body.dry_run).not.toBe(true);
    expect(body.deals.length).toBeGreaterThan(0);
    expect(typeof body.price_id).toBe('string');
    // The linked deals have a price now, so they are no longer suggested.
    await waitFor(() => {
      expect(
        mockCrm.deals.filter((d) => body.deals.includes(d.key)).every((d) => d.price !== null),
      ).toBe(true);
    });
  });

  it('says nothing of an old rule: a typed value stands until a deal has a price (CP3c)', async () => {
    seedMockPricingDemo();
    await open(URL_OF_SECTION);
    const region = await screen.findByRole('region', { name: 'Link existing deals' });
    await waitFor(() => {
      expect(region).toHaveTextContent(/exactly the same value on/);
    });
    expect(region).toHaveTextContent('Until a deal has a price, its typed value stands');
    expect(region.textContent).not.toMatch(/old rule/i);
    expect(region.textContent).not.toMatch(/×/);
  });

  it('shows what the server skips (a stale suggestion) with its reason, by company name', async () => {
    seedMockPricingDemo();
    let second = '';
    let answered = false;
    server.use(
      http.post('/api/v1/crm/pipelines/:slug\\:linkDeals', async ({ request }) => {
        const body = (await request.json()) as { deals: string[]; dry_run?: boolean };
        if (body.dry_run === true) {
          const first = !answered;
          answered = true;
          return HttpResponse.json({ linked: first ? body.deals : [], skipped: [] });
        }
        second = body.deals[1] ?? '';
        return HttpResponse.json({
          linked: body.deals.slice(0, 1),
          skipped: body.deals.slice(1, 2).map((deal) => ({ deal, reason: 'value_differs' })),
        });
      }),
    );
    await open(URL_OF_SECTION);
    const region = await screen.findByRole('region', { name: 'Link existing deals' });
    const button = await within(region).findByRole('button', { name: /^Link \d+ deals$/ });
    await userEvent.click(button);
    const status = await within(region).findByText(/^Not linked:/);
    const company = mockCrm.deals.find((d) => d.key === second)?.company;
    const name = mockCrm.companies.find((c) => c.key === company)?.name;
    expect(name).toBeDefined();
    expect(status).toHaveTextContent(
      `Not linked: ${name ?? ''} (its value no longer matches this price).`,
    );
    expect(status.textContent).not.toMatch(/\bD-\d+\b/);
  });

  it('sends dry runs in batches of at most 500 deal keys, closed and typed deals included', async () => {
    seedMockPricingDemo();
    const cards = Array.from({ length: 1100 }, (_, i) => ({
      deal: `D-${String(2000 + i)}`,
      company: `C-${String(2000 + i)}`,
      company_name: `Fictional Works ${String(i + 1)}`,
      // Closed and typed deals are candidates too.
      status: i % 3 === 0 ? 'won' : 'open',
      value_overridden: i % 5 === 0,
      price: null,
      value_cents: 8000,
    }));
    server.use(
      http.get('/api/v1/deals', ({ request }) => {
        const start = Number(new URL(request.url).searchParams.get('cursor') ?? '0');
        const items = cards.slice(start, start + 200);
        return HttpResponse.json({
          items,
          next_cursor: start + 200 < cards.length ? String(start + 200) : null,
        });
      }),
    );
    const sizes: number[] = [];
    const prices = new Set<string>();
    server.use(
      http.post('/api/v1/crm/pipelines/:slug\\:linkDeals', async ({ request }) => {
        const body = (await request.json()) as { deals: string[]; price_id: string };
        sizes.push(body.deals.length);
        const first = prices.size === 0 || prices.has(body.price_id);
        prices.add(body.price_id);
        return HttpResponse.json({ linked: first ? body.deals : [], skipped: [] });
      }),
    );
    await open(URL_OF_SECTION);
    const region = await screen.findByRole('region', { name: 'Link existing deals' });
    await waitFor(() => {
      expect(region).toHaveTextContent('1100 deals give exactly the same value on');
    });
    expect(sizes).toEqual([500, 500, 100]);
    expect(region).toHaveTextContent('Fictional Works 1');
    expect(region.textContent).not.toMatch(/\bD-\d+\b/);
  });
});

describe('Admin pricing: names and accessibility (CP2 T2)', { timeout: 30_000 }, () => {
  it('shows names, never ids, in the whole screen', async () => {
    seedMockPricingDemo();
    await open(URL_OF_SECTION);
    const screenRegion = await screen.findByRole('region', { name: 'CRM pricing' });
    await screen.findByRole('region', { name: 'Offered prices' });
    await screen.findByRole('region', { name: 'Link existing deals' });
    expect(screenRegion.textContent).not.toMatch(/\b(price|prod|acct)_[A-Za-z0-9_]+/);
    expect(screenRegion.textContent).not.toMatch(/\b[CDP]-\d+\b/);
  });

  it('has no serious accessibility violations', async () => {
    seedMockPricingDemo();
    await open(URL_OF_SECTION);
    await screen.findByRole('region', { name: 'Offered prices' });
    await screen.findByRole('region', { name: 'Link existing deals' });
    const root = await screen.findByRole('region', { name: 'CRM pricing' });
    expect(await runAxe(root)).toEqual([]);
  });
});

describe('Admin pricing: project and pipeline (PJ6, M8)', { timeout: 30_000 }, () => {
  it('reads the pipelines of the current project and sends the project', async () => {
    bootProject('default', true);
    setCommittedSlug('default');
    const sent = watch();
    await open(URL_OF_SECTION);
    expect(await field('Unit, singular')).toBeVisible();
    const list = sent.find((s) => s.path === '/api/v1/crm/pipelines');
    expect(list?.query.get('project')).toBe('default');
    const read = sent.find((s) => /\/crm\/pipelines\/[^/:]+$/.test(s.path) && s.method === 'GET');
    expect(read?.query.get('project')).toBe('default');
    expect(screen.queryByRole('combobox', { name: 'Pipeline' })).toBeNull();
  });

  it('reads the Stripe prices of the current project, and those of another one afterwards', async () => {
    const reads = (sent: Sent[]) =>
      sent
        .filter((s) => s.path === '/api/v1/revenue/catalog/prices')
        .map((s) => s.query.get('project'));
    bootProject('default', true);
    setCommittedSlug('default');
    const sent = watch();
    await open(URL_OF_SECTION);
    expect(await field('Unit, singular')).toBeVisible();
    await waitFor(() => {
      expect(new Set(reads(sent))).toEqual(new Set(['default']));
    });
    act(() => {
      bootProject('halcyon', true);
      setCommittedSlug('halcyon');
    });
    await waitFor(() => {
      expect(reads(sent)).toContain('halcyon');
    });
  });

  it('opens the setup again, but not while a change is unsaved', async () => {
    bootProject('default');
    const { router } = await open(URL_OF_SECTION);
    const user = userEvent.setup();
    const again = await screen.findByRole('link', { name: 'Set up again' });
    await setUnit('licence');
    expect(screen.queryByRole('link', { name: 'Set up again' })).toBeNull();
    await user.click(await screen.findByRole('button', { name: 'Discard' }));
    expect(again).not.toBeInTheDocument();
    await user.click(await screen.findByRole('link', { name: 'Set up again' }));
    expect(
      await screen.findByRole('heading', { name: 'Where do deal values come from?' }),
    ).toBeVisible();
    expect(router.state.location.href).toBe('/crm?setup=1');
  });

  it('sends no project while isolation is off, so the server answers as before', async () => {
    bootProject('default');
    const sent = watch();
    await open(URL_OF_SECTION);
    expect(await field('Unit, singular')).toBeVisible();
    const list = sent.find((s) => s.path === '/api/v1/crm/pipelines');
    expect(list?.query.get('project')).toBeNull();
  });

  it('drops an unsaved draft when the project changes, so it is never sent to another project', async () => {
    bootProject('default');
    const sent = watch();
    await open(URL_OF_SECTION);
    await setUnit('licence');
    expect(await screen.findByRole('button', { name: 'Save pricing' })).toBeVisible();
    act(() => {
      bootProject('halcyon');
    });
    await waitFor(() => {
      expect(saveButton()).toBeNull();
    });
    expect(await field('Unit, singular')).not.toHaveValue('licence');
    expect(sent.some(isSave)).toBe(false);
  });
});

/**
 * The project's currency, in a mutable mock: `GET /projects/{slug}` answers it and
 * `:changeCurrency` changes it, refusing like the server while a module holds amounts (until the
 * relabel is acknowledged) or while a guard is missing.
 */
function currencyServer(start: string, opts: { amounts?: boolean; guards?: 'missing' } = {}) {
  setProjectCurrency(start);
  let currency = start;
  server.use(
    http.get('/api/v1/projects/:slug', () => HttpResponse.json({ currency })),
    http.post('/api/v1/projects/:slug\\:changeCurrency', async ({ request }) => {
      const body = (await request.json()) as { currency: string; acknowledge_relabel?: boolean };
      if (opts.guards === 'missing')
        return problem(409, 'projects.currency_guards_missing', 'Currency guards are missing');
      if (opts.amounts === true && body.acknowledge_relabel !== true)
        return problem(409, 'project.currency_has_amounts', 'A module holds amounts');
      currency = body.currency;
      return HttpResponse.json({ currency });
    }),
  );
}

const isChange = (s: Sent) => s.method === 'POST' && s.path.endsWith(':changeCurrency');
const currencySelect = async () =>
  (await panel('Currency')).findByRole('combobox', { name: 'Currency' });

describe('Admin CRM: the project currency', { timeout: 30_000 }, () => {
  it('changes the currency at once when nothing holds amounts, and the CRM reads the new code', async () => {
    currencyServer('USD');
    const sent = watch();
    await open(URL_OF_SECTION);
    const select = await currencySelect();
    expect(select).toHaveValue('USD');
    await userEvent.selectOptions(select, 'EUR');
    await waitFor(() => {
      expect(sent.filter(isChange)).toHaveLength(1);
    });
    expect(await sent.filter(isChange)[0]?.body).toEqual({ currency: 'EUR' });
    expect(await screen.findByText(/now uses EUR\. No amount was converted\./)).toBeVisible();
    await waitFor(async () => {
      expect(await currencySelect()).toHaveValue('EUR');
    });
    // The pricing below follows: the catalog is read in the new currency.
    await waitFor(() => {
      const reads = sent.filter((s) => s.path === '/api/v1/revenue/catalog/prices');
      expect(reads.at(-1)?.query.get('currency')).toBe('EUR');
    });
  });

  it('offers the relabel acknowledgement while the project holds amounts, and sends it on Change anyway', async () => {
    currencyServer('USD', { amounts: true });
    const sent = watch();
    await open(URL_OF_SECTION);
    await userEvent.selectOptions(await currencySelect(), 'GBP');
    const currency = await panel('Currency');
    expect(
      await currency.findByText(/holds amounts\. Changing the currency to GBP would relabel them/),
    ).toBeVisible();
    await userEvent.click(currency.getByRole('button', { name: 'Change anyway' }));
    await waitFor(() => {
      expect(sent.filter(isChange)).toHaveLength(2);
    });
    expect(await sent.filter(isChange)[1]?.body).toEqual({
      currency: 'GBP',
      acknowledge_relabel: true,
    });
    await waitFor(async () => {
      expect(await currencySelect()).toHaveValue('GBP');
    });
    expect(currency.queryByText(/would relabel them/)).toBeNull();
  });

  it('keeps the currency when the relabel is declined', async () => {
    currencyServer('EUR', { amounts: true });
    const sent = watch();
    await open(URL_OF_SECTION);
    await userEvent.selectOptions(await currencySelect(), 'GBP');
    const currency = await panel('Currency');
    await userEvent.click(await currency.findByRole('button', { name: 'Keep EUR' }));
    expect(await currencySelect()).toHaveValue('EUR');
    expect(currency.queryByText(/would relabel them/)).toBeNull();
    expect(sent.filter(isChange)).toHaveLength(1);
  });

  it('explains that a change is unavailable while a module guard is missing, with no acknowledgement', async () => {
    currencyServer('EUR', { guards: 'missing' });
    const sent = watch();
    await open(URL_OF_SECTION);
    await userEvent.selectOptions(await currencySelect(), 'GBP');
    const currency = await panel('Currency');
    expect(
      await currency.findByText(/unavailable until every module reports its amounts/),
    ).toBeVisible();
    expect(currency.queryByRole('button', { name: 'Change anyway' })).toBeNull();
    expect(await currencySelect()).toHaveValue('EUR');
    expect(sent.filter(isChange)).toHaveLength(1);
  });

  it('asks the preview again after a currency change, and never shows the old figures in the new currency', async () => {
    currencyServer('USD', { amounts: true });
    // The server's preview answers in the project currency of the moment it is asked.
    let changed = false;
    server.use(
      http.post('/api/v1/projects/:slug\\:changeCurrency', async ({ request }) => {
        const body = (await request.json()) as { acknowledge_relabel?: boolean };
        if (body.acknowledge_relabel !== true)
          return problem(409, 'project.currency_has_amounts', 'A module holds amounts');
        changed = true;
        return HttpResponse.json({ currency: 'EUR' });
      }),
      http.get('/api/v1/projects/:slug', () =>
        HttpResponse.json({ currency: changed ? 'EUR' : 'USD' }),
      ),
      http.post('/api/v1/crm/pipelines/:slug\\:previewPricing', () =>
        HttpResponse.json({
          open: 5,
          changed: changed ? 1 : 3,
          kept: changed ? 4 : 1,
          gone: 0,
          old_total_cents: 2_160_000,
          new_total_cents: changed ? 2_160_000 : 1_980_000,
          old_weighted_cents: 900_000,
          new_weighted_cents: 900_000,
          old_one_time_cents: 0,
          new_one_time_cents: 0,
        }),
      ),
    );
    const sent = watch();
    await open(URL_OF_SECTION);
    await setUnit('licence');
    const region = await screen.findByRole('region', { name: 'What saving changes' });
    await waitFor(() => {
      expect(region).toHaveTextContent('3 open deals change value');
    });
    const before = sent.filter(isPreview).length;

    await userEvent.selectOptions(await currencySelect(), 'EUR');
    await userEvent.click(
      await (await panel('Currency')).findByRole('button', { name: 'Change anyway' }),
    );
    await waitFor(async () => {
      expect(await currencySelect()).toHaveValue('EUR');
    });
    // The USD figures are gone at once, and the server is asked again under EUR.
    expect(region).not.toHaveTextContent('3 open deals change value');
    await waitFor(() => {
      expect(sent.filter(isPreview).length).toBeGreaterThan(before);
    });
    await waitFor(() => {
      expect(region).toHaveTextContent('1 open deal changes value');
    });
    // The draft survives the change.
    expect(await field('Unit, singular')).toHaveValue('licence');
  });

  it('says why when the change is refused for another reason', async () => {
    currencyServer('USD');
    server.use(
      http.post('/api/v1/projects/:slug\\:changeCurrency', () =>
        problem(403, 'forbidden', 'Forbidden'),
      ),
    );
    await open(URL_OF_SECTION);
    await userEvent.selectOptions(await currencySelect(), 'EUR');
    expect(
      await (
        await panel('Currency')
      ).findByText('Only an admin of this project can change its currency.'),
    ).toBeVisible();
  });
});
