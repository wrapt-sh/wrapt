import { describe, expect, it } from 'vitest';
import { mockCampaigns, resetMockCampaigns } from './campaigns';
import { setMockCompanyCurrency } from './campaigns-v1-fixtures';
import { campaignV1Handlers } from './campaigns-v1';
import { handlerPaths } from './handlers';
import { startMockSession } from './state';
import { gwen, maya, mockServer, request, required, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface Money {
  amount_minor: number;
  currency: string;
}
interface Problem {
  code: string;
  module_code?: string;
  current_version?: number;
  errors?: { pointer: string }[];
}
interface CurrencyDto {
  currency: string;
  other_currency_rows: {
    campaigns: { key: string; name: string; budget: Money }[];
    spend: { campaign_key: string; spend_id: string; date: string; amount: Money }[];
    truncated: boolean;
  } | null;
}
interface CalendarDto {
  from: string;
  to: string;
  today: string;
  undated: number;
  items: {
    key: string;
    name: string;
    type: string;
    status: string;
    owner: { id: string; name: string };
    start: string | null;
    end: string | null;
    markers: { kind: string; date: string; label: string; window: string | null }[];
    pins: { kind: string; date: string; label: string; partner_key: string }[];
  }[];
}
interface Figures {
  campaigns: number;
  live: number;
  spend: Money | null;
  budget_planned: Money | null;
  leads: number;
  cost_per_lead: Money | null;
  pipeline: Money | null;
  won: number;
  goal_attainment: number | null;
}
interface PortfolioDto {
  from: string | null;
  to: string | null;
  currency: string;
  totals: Figures;
  by_type: { type: string; figures: Figures }[];
  rows: { key: string; name: string; type: string; status: string; figures: Figures }[];
  caveat: string;
}
interface ImportDto {
  dry_run: boolean;
  rows: number;
  linked: { row: number; person_key: string; name: string }[];
  already_linked: { row: number; person_key: string; name: string }[];
  suggested: { row: number; email: string; name: string | null }[];
  invalid: { row: number; reason: string }[];
  erased: number;
}
interface ExperimentDto {
  ab: { key: string; title: string; status: string; url: string } | null;
  holdout: {
    audience: string;
    size_pct: number;
    duration_days: number;
    note: string | null;
  } | null;
  lift: {
    metric: string;
    relative_lift: number;
    ci_low: number;
    ci_high: number;
    variant: string;
    level: number;
    interim: boolean;
    label: string;
  } | null;
  lift_unavailable: 'no_results' | 'srm' | 'multiple_treatments' | 'no_primary_metric' | null;
}
interface TemplateDto {
  id: string;
  type: string;
  label: string;
  channels: string[];
  funnel_emphasis: string | null;
  goal_suggestion: { metric_key: string } | null;
  milestone_tasks: string[];
  sections: string[];
  built_in: boolean;
  version: number;
  updated_at: string;
}
interface CampaignDto {
  key: string;
  version: number;
  launched_at: string | null;
  goal: { due_date: string } | null;
}

mockServer(resetMockCampaigns);

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `v1-${String((counter += 1))}` });
const post = (path: string, body: unknown = {}, headers: Record<string, string> = {}) =>
  request(path, 'POST', body, { ...key(), ...headers });
const patch = (path: string, body: unknown, headers: Record<string, string> = {}) =>
  request(path, 'PATCH', body, { ...key(), ...headers });
const del = (path: string) => request(path, 'DELETE', undefined, key());
const match = (version: number): Record<string, string> => ({ 'If-Match': `"${String(version)}"` });
const usd = (amount_minor: number): Money => ({ amount_minor, currency: 'USD' });
const problemOf = (response: Response) => json<Problem>(response);
const keysOf = (calendar: CalendarDto) => calendar.items.map((i) => i.key);

describe('the registration', () => {
  it('serves exactly the CM7a paths', () => {
    const served = handlerPaths(campaignV1Handlers);
    expect([...new Set(served)].sort()).toEqual([
      '/api/v1/campaigns/calendar',
      '/api/v1/campaigns/currency',
      '/api/v1/campaigns/currency:change',
      '/api/v1/campaigns/portfolio',
      '/api/v1/campaigns/templates',
      '/api/v1/campaigns/templates/{id}',
      '/api/v1/campaigns/{key}/attendees:import',
      '/api/v1/campaigns/{key}/experiment',
      '/api/v1/campaigns/{key}:setExperiment',
    ]);
  });
});

describe('GET /campaigns/currency', () => {
  it('answers USD by default, and no row list to a member', async () => {
    startMockSession(tom);
    const dto = await json<CurrencyDto>(await request('campaigns/currency'));
    expect(dto).toEqual({ currency: 'USD', other_currency_rows: null });
  });

  it('answers an admin an empty list while nothing is in another currency', async () => {
    const dto = await json<CurrencyDto>(await request('campaigns/currency'));
    expect(dto.currency).toBe('USD');
    expect(dto.other_currency_rows).toEqual({ campaigns: [], spend: [], truncated: false });
  });

  it('is stateful: a company currency of EUR turns every USD row into a mismatch (admin only)', async () => {
    setMockCompanyCurrency('EUR');
    const admin = await json<CurrencyDto>(await request('campaigns/currency'));
    expect(admin.currency).toBe('EUR');
    const rows = admin.other_currency_rows;
    expect(rows?.truncated).toBe(false);
    expect(rows?.campaigns).toContainEqual({
      key: 'MC-2',
      name: 'LinkedIn ads: pilot program',
      budget: usd(600000),
    });
    const entries = [...mockCampaigns.items.values()].flatMap((r) => r.spend);
    expect(rows?.spend).toHaveLength(entries.length);
    expect(rows?.spend[0]).toMatchObject({
      campaign_key: expect.stringMatching(/^MC-\d+$/) as string,
      amount: { currency: 'USD' },
    });
    startMockSession(tom);
    const member = await json<CurrencyDto>(await request('campaigns/currency'));
    expect(member).toEqual({ currency: 'EUR', other_currency_rows: null });
  });

  it('shows a guest the currency and no row list', async () => {
    startMockSession(gwen);
    const dto = await json<CurrencyDto>(await request('campaigns/currency'));
    expect(dto.other_currency_rows).toBeNull();
  });
});

describe('GET /campaigns/currency?currency= (preview)', () => {
  it('lists, for an admin, the rows that differ from the previewed target', async () => {
    const eur = await json<CurrencyDto>(await request('campaigns/currency?currency=EUR'));
    expect(eur.currency).toBe('USD');
    const entries = [...mockCampaigns.items.values()].flatMap((r) => r.spend);
    expect(eur.other_currency_rows?.spend).toHaveLength(entries.length);
    const usdRows = await json<CurrencyDto>(await request('campaigns/currency?currency=USD'));
    expect(usdRows.other_currency_rows).toEqual({ campaigns: [], spend: [], truncated: false });
  });

  it('keeps the company currency in the answer and sends a member no rows', async () => {
    startMockSession(tom);
    const dto = await json<CurrencyDto>(await request('campaigns/currency?currency=EUR'));
    expect(dto).toEqual({ currency: 'USD', other_currency_rows: null });
  });

  it('refuses a target that is not a currency code', async () => {
    for (const bad of ['eur', 'EURO', 'E1R'])
      expect((await request(`campaigns/currency?currency=${bad}`)).status, bad).toBe(422);
  });
});

describe('POST /campaigns/currency:change', () => {
  it('is refused with 409 currency_rows_differ while rows are in another currency', async () => {
    const response = await post('campaigns/currency:change', { currency: 'EUR' });
    expect(response.status).toBe(409);
    expect((await problemOf(response)).module_code).toBe('campaigns.currency_rows_differ');
    expect((await json<CurrencyDto>(await request('campaigns/currency'))).currency).toBe('USD');
  });

  it('changes the company currency when no row differs, and answers the new read', async () => {
    for (const record of mockCampaigns.items.values()) {
      record.spend = [];
      record.budget = null;
    }
    const response = await post('campaigns/currency:change', { currency: 'EUR' });
    expect(response.status).toBe(200);
    expect(await json<CurrencyDto>(response)).toEqual({
      currency: 'EUR',
      other_currency_rows: { campaigns: [], spend: [], truncated: false },
    });
    expect((await json<CurrencyDto>(await request('campaigns/currency'))).currency).toBe('EUR');
  });

  it('is for an admin, and checks the code', async () => {
    startMockSession(tom);
    expect((await post('campaigns/currency:change', { currency: 'EUR' })).status).toBe(403);
    startMockSession(maya);
    expect((await post('campaigns/currency:change', { currency: 'eur' })).status).toBe(422);
    expect((await post('campaigns/currency:change', {})).status).toBe(422);
  });
});

describe('currency_mismatch on the existing writes', () => {
  it('refuses a spend entry in another currency with the pointer', async () => {
    const response = await post('campaigns/MC-2/spend', {
      date: '2026-10-21',
      amount: { amount_minor: 5000, currency: 'EUR' },
    });
    expect(response.status).toBe(422);
    const problem = await problemOf(response);
    expect(problem.module_code).toBe('campaigns.currency_mismatch');
    expect(problem.errors?.[0]?.pointer).toBe('/amount/currency');
  });

  it('refuses a spend edit and a budget on create or patch', async () => {
    const spend = await json<{ items: { id: string; version: number }[] }>(
      await request('campaigns/MC-2/spend'),
    );
    const entry = spend.items[0] as { id: string; version: number };
    const edit = await patch(
      `campaigns/MC-2/spend/${entry.id}`,
      { amount: { amount_minor: 100, currency: 'GBP' } },
      match(entry.version),
    );
    expect(edit.status).toBe(422);
    expect((await problemOf(edit)).errors?.[0]?.pointer).toBe('/amount/currency');
    const created = await post('campaigns', {
      name: 'Budget in euro',
      budget_planned: { amount_minor: 1000, currency: 'EUR' },
    });
    expect(created.status).toBe(422);
    expect((await problemOf(created)).module_code).toBe('campaigns.currency_mismatch');
    const campaign = await json<CampaignDto>(await request('campaigns/MC-2'));
    const patched = await patch(
      'campaigns/MC-2',
      { budget_planned: { amount_minor: 1000, currency: 'EUR' } },
      match(campaign.version),
    );
    expect(patched.status).toBe(422);
    expect((await problemOf(patched)).errors?.[0]?.pointer).toBe('/budget_planned/currency');
  });

  it('accepts the company currency, whatever it is', async () => {
    setMockCompanyCurrency('EUR');
    const ok = await post('campaigns/MC-2/spend', {
      date: '2026-10-21',
      amount: { amount_minor: 5000, currency: 'EUR' },
    });
    expect(ok.status).toBe(201);
    const refused = await post('campaigns/MC-2/spend', {
      date: '2026-10-21',
      amount: usd(5000),
    });
    expect(refused.status).toBe(422);
  });
});

const RANGE = 'from=2026-08-01&to=2026-12-31';
const calendar = async (query = RANGE) =>
  json<CalendarDto>(await request(`campaigns/calendar?${query}`));

describe('GET /campaigns/calendar', () => {
  it('needs from and to, and a sane range', async () => {
    for (const query of [
      '',
      'from=2026-10-01',
      'to=2026-10-31',
      'from=2026-10-31&to=2026-10-01',
      'from=2026-01-01&to=2029-01-01',
      'from=nope&to=2026-10-01',
    ]) {
      const response = await request(`campaigns/calendar?${query}`);
      expect(response.status, query).toBe(422);
    }
  });

  it('lists the campaigns that overlap the range, ordered by start then key', async () => {
    const c = await calendar('from=2026-10-14&to=2026-10-31');
    expect(c).toMatchObject({ from: '2026-10-14', to: '2026-10-31', undated: 0 });
    expect(keysOf(c)).toEqual(['MC-1', 'MC-7', 'MC-5', 'MC-2', 'MC-3']);
    expect(c.today).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    expect(c.items[0]).toMatchObject({
      key: 'MC-1',
      name: 'Thought leadership: dev-tool bloggers',
      type: 'thought_leadership',
      status: 'live',
      start: '2026-09-28',
      end: '2026-12-18',
      owner: { name: 'Sofia Reyes' },
    });
  });

  it('counts a campaign with an open end as in the range', async () => {
    required(mockCampaigns.items.get('MC-5')).end = null;
    const c = await calendar('from=2027-03-01&to=2027-03-31');
    expect(keysOf(c)).toEqual(['MC-5']);
    expect(c.items[0]?.end).toBeNull();
  });

  it('filters by type, status and owner, and repeats a filter', async () => {
    expect(keysOf(await calendar(`${RANGE}&type=webinar`))).toEqual(['MC-3']);
    expect(keysOf(await calendar(`${RANGE}&status=paused`))).toEqual(['MC-5']);
    expect(keysOf(await calendar(`${RANGE}&status=paused&status=planned`))).toEqual([
      'MC-5',
      'MC-4',
    ]);
    expect(keysOf(await calendar(`from=2026-11-01&to=2026-11-30&owner=${tom}`))).toEqual([
      'MC-5',
      'MC-4',
    ]);
  });

  it('puts the launch, readout and goal markers and the partner pins inside the range', async () => {
    const mc1 = await json<CampaignDto>(await request('campaigns/MC-1'));
    const c = await calendar();
    const item = c.items.find((i) => i.key === 'MC-1');
    const launched = (mc1.launched_at ?? '').slice(0, 10);
    expect(item?.markers).toContainEqual(
      expect.objectContaining({ kind: 'launch', date: launched }) as unknown,
    );
    const thirty = item?.markers.find((m) => m.window === 'launch_30');
    expect(thirty).toMatchObject({ kind: 'readout' });
    expect(thirty?.date).toBe(
      new Date(Date.parse(`${launched}T00:00:00Z`) + 30 * 86_400_000).toISOString().slice(0, 10),
    );
    expect(item?.markers).toContainEqual(
      expect.objectContaining({ kind: 'goal_due', date: mc1.goal?.due_date }) as unknown,
    );
    expect(item?.pins.length).toBeGreaterThan(0);
    for (const pin of item?.pins ?? []) {
      expect(['access_start', 'access_expiry', 'published']).toContain(pin.kind);
      expect(pin.label).not.toBe('');
      expect(pin.partner_key).not.toBe('');
    }
  });

  it('leaves out markers and pins outside the range', async () => {
    const c = await calendar('from=2026-10-14&to=2026-10-14');
    for (const i of c.items) {
      for (const m of i.markers) expect(m.date).toBe('2026-10-14');
      for (const p of i.pins) expect(p.date).toBe('2026-10-14');
    }
  });

  it('shows a guest nothing', async () => {
    startMockSession(gwen);
    expect((await calendar()).items).toEqual([]);
  });
});

const portfolio = async (query = '') =>
  json<PortfolioDto>(await request(`campaigns/portfolio${query === '' ? '' : `?${query}`}`));

describe('GET /campaigns/portfolio', () => {
  it('answers every visible campaign with no range, in the company currency', async () => {
    const p = await portfolio();
    expect(p).toMatchObject({ from: null, to: null, currency: 'USD' });
    expect(p.rows).toHaveLength(8);
    expect(p.totals).toMatchObject({ campaigns: 8, live: 3 });
    expect(p.caveat).toBe(
      'Influenced numbers are not additive across campaigns: a person can be influenced by several.',
    );
    expect(p.by_type.map((g) => g.type)).toContain('paid_ads');
    expect(p.by_type.find((g) => g.type === 'paid_ads')?.figures.campaigns).toBe(2);
  });

  it('sums the spend of the rows, and a campaign with no spend has null, never zero', async () => {
    const p = await portfolio();
    const mc2 = p.rows.find((r) => r.key === 'MC-2');
    expect(mc2?.figures.spend).toEqual(usd(278000));
    expect(mc2?.figures.budget_planned).toEqual(usd(600000));
    const mc4 = p.rows.find((r) => r.key === 'MC-4');
    expect(mc4?.figures.spend).toBeNull();
    expect(mc4?.figures.cost_per_lead).toBeNull();
    const sum = p.rows.reduce((total, r) => total + (r.figures.spend?.amount_minor ?? 0), 0);
    expect(p.totals.spend).toEqual(usd(sum));
  });

  it('counts only spend dated inside the range', async () => {
    const spend = await json<{ items: { date: string; amount: Money }[] }>(
      await request('campaigns/MC-2/spend'),
    );
    const day = spend.items.find((e) => e.date === '2026-10-15');
    const p = await portfolio('from=2026-10-15&to=2026-10-15&type=paid_ads');
    expect(p).toMatchObject({ from: '2026-10-15', to: '2026-10-15' });
    expect(p.rows.find((r) => r.key === 'MC-2')?.figures.spend).toEqual(day?.amount);
  });

  it('works out cost per lead from the spend and the active leads', async () => {
    const leads = await json<{ items: unknown[] }>(await request('campaigns/MC-1/leads'));
    const p = await portfolio();
    const figures = p.rows.find((r) => r.key === 'MC-1')?.figures;
    expect(figures?.leads).toBe(leads.items.length);
    const spend = figures?.spend?.amount_minor ?? 0;
    expect(figures?.cost_per_lead).toEqual(usd(Math.round(spend / leads.items.length)));
  });

  it('filters like the calendar and keeps totals for the same set', async () => {
    const p = await portfolio('type=paid_ads&status=live');
    expect(p.rows.map((r) => r.key)).toEqual(['MC-2']);
    expect(p.totals.campaigns).toBe(1);
    expect(p.by_type).toHaveLength(1);
    const owned = await portfolio(`owner=${tom}`);
    expect(owned.rows.map((r) => r.key).sort()).toEqual(['MC-4', 'MC-5']);
  });

  it('refuses a bad range and shows a guest nothing', async () => {
    expect((await request('campaigns/portfolio?from=2026-10-31&to=2026-10-01')).status).toBe(422);
    expect((await request('campaigns/portfolio?from=nope')).status).toBe(422);
    startMockSession(gwen);
    expect((await portfolio()).rows).toEqual([]);
  });

  it('leaves out an amount in another currency than the company one', async () => {
    setMockCompanyCurrency('EUR');
    const p = await portfolio();
    expect(p.currency).toBe('EUR');
    expect(p.totals.spend).toBeNull();
    expect(p.rows.find((r) => r.key === 'MC-2')?.figures.budget_planned).toBeNull();
  });
});

const CSV = [
  'Email,Name',
  'dana.whitfield@attendees.example,Dana Whitfield',
  'newcomer@attendees.example,Nia Newcomer',
  'not-an-email,Bad Row',
  ',No Email',
  'DANA.WHITFIELD@attendees.example,Dana again',
].join('\n');
const importBody = (over: Record<string, unknown> = {}) => ({
  csv: CSV,
  source_label: 'Webinar sign-ups, 12 Oct',
  url: null,
  dry_run: true,
  ...over,
});
const importTo = (k: string, body: unknown, headers: Record<string, string> = {}) =>
  post(`campaigns/${k}/attendees:import`, body, headers);

describe('POST /campaigns/{key}/attendees:import', () => {
  it('previews with a dry run: groups the rows and creates nothing', async () => {
    const before = await json<{ items: unknown[] }>(await request('campaigns/MC-3/leads'));
    const response = await importTo('MC-3', importBody());
    expect(response.status).toBe(200);
    expect(response.headers.get('Content-Type')).toContain('application/json');
    const result = await json<ImportDto>(response);
    expect(result).toEqual({
      dry_run: true,
      rows: 5,
      linked: [{ row: 1, person_key: 'P-801', name: 'Dana Whitfield' }],
      already_linked: [],
      suggested: [{ row: 2, email: 'newcomer@attendees.example', name: 'Nia Newcomer' }],
      invalid: [
        { row: 3, reason: 'bad_email' },
        { row: 4, reason: 'missing_email' },
        { row: 5, reason: 'duplicate_in_file' },
      ],
      erased: 0,
    });
    const after = await json<{ items: unknown[] }>(await request('campaigns/MC-3/leads'));
    expect(after.items).toHaveLength(before.items.length);
  });

  it('links on a real run, and answers already_linked the second time', async () => {
    const run = await json<ImportDto>(await importTo('MC-3', importBody({ dry_run: false })));
    expect(run).toMatchObject({
      dry_run: false,
      linked: [{ person_key: 'P-801' }],
      suggested: [{ email: 'newcomer@attendees.example' }],
    });
    const leads = await json<{
      items: {
        person_key: string;
        bases: { basis: string; evidence: { text: string } | null }[];
      }[];
    }>(await request('campaigns/MC-3/leads'));
    const lead = leads.items.find((l) => l.person_key === 'P-801');
    expect(lead?.bases[0]).toMatchObject({
      basis: 'event_import',
      evidence: { text: 'Attendee of Webinar sign-ups, 12 Oct' },
    });
    const again = await json<ImportDto>(await importTo('MC-3', importBody({ dry_run: false })));
    expect(again.linked).toEqual([]);
    expect(again.already_linked).toEqual([{ row: 1, person_key: 'P-801', name: 'Dana Whitfield' }]);
    // Nobody was created for the suggested row.
    expect(leads.items.map((l) => l.person_key)).not.toContain('P-899');
  });

  it('reads the columns in any order, any case, with extra columns and quoted names', async () => {
    const csv = 'Notes,NAME,EMAIL\nhello,"Whitfield, Dana",dana.whitfield@attendees.example\n';
    const result = await json<ImportDto>(await importTo('MC-3', importBody({ csv })));
    expect(result.rows).toBe(1);
    expect(result.linked).toHaveLength(1);
  });

  it('answers 422 for a CSV without an email column, an empty one, or too many rows', async () => {
    for (const csv of ['name\nDana\n', '', 'email\n' + 'a@attendees.example\n'.repeat(2001)]) {
      const response = await importTo('MC-3', importBody({ csv }));
      expect(response.status).toBe(422);
    }
  });

  it('validates the body: label, url and dry_run', async () => {
    for (const over of [
      { source_label: '' },
      { source_label: 'x'.repeat(201) },
      { url: 'ftp://files.example/a' },
      { dry_run: 'yes' },
      { csv: 5 },
    ]) {
      const response = await importTo('MC-3', importBody(over));
      expect(response.status, JSON.stringify(over)).toBe(422);
    }
    const ok = await importTo('MC-3', importBody({ url: 'https://events.example/webinar' }));
    expect(ok.status).toBe(200);
  });

  it('takes a JSON body only', async () => {
    const response = await fetch('http://localhost:3000/api/v1/campaigns/MC-3/attendees:import', {
      method: 'POST',
      headers: {
        'Content-Type': 'text/csv',
        'X-CSRF-Token': (await import('./state')).currentMockSession()?.csrfToken ?? '',
      },
      body: CSV,
    });
    expect(response.status).toBe(415);
  });

  it('refuses without the CRM personal data class, a reader, a guest and a closed campaign', async () => {
    const noPii = await importTo('MC-3', importBody(), { 'x-mock-no-pii': '1' });
    expect(noPii.status).toBe(403);
    startMockSession(tom);
    expect((await importTo('MC-1', importBody())).status).toBe(403);
    startMockSession(gwen);
    expect((await importTo('MC-3', importBody())).status).toBe(404);
    startMockSession(maya);
    const closed = await importTo('MC-8', importBody());
    expect(closed.status).toBe(409);
    expect((await problemOf(closed)).module_code).toBe('campaigns.closed');
    expect((await importTo('MC-99', importBody())).status).toBe(404);
  });
});

const experiment = async (k: string) =>
  json<ExperimentDto>(await request(`campaigns/${k}/experiment`));
const setExperiment = (k: string, body: unknown, headers: Record<string, string> = {}) =>
  post(`campaigns/${k}:setExperiment`, body, headers);
const HOLDOUT = { audience: 'EU leads', size_pct: 10, duration_days: 28, note: null };

describe('GET /campaigns/{key}/experiment and POST /campaigns/{key}:setExperiment', () => {
  it('has MC-6 linked to AB-13 with a causal lift, and the others empty', async () => {
    const e = await experiment('MC-6');
    expect(e.ab).toMatchObject({ key: 'AB-13', status: 'decided', url: '/ab/AB-13' });
    expect(e.ab?.title).not.toBe('');
    expect(e.holdout).toBeNull();
    expect(e.lift).toMatchObject({ level: 0.95, label: 'causal', interim: false, variant: 'B' });
    expect(e.lift_unavailable).toBeNull();
    expect(e.lift?.ci_low).toBeLessThan(e.lift?.relative_lift ?? 0);
    expect(e.lift?.ci_high).toBeGreaterThan(e.lift?.relative_lift ?? 0);
    expect(await experiment('MC-1')).toEqual({
      ab: null,
      holdout: null,
      lift: null,
      lift_unavailable: null,
    });
    const response = await request('campaigns/MC-6/experiment');
    expect(response.headers.get('ETag')).toMatch(/^"\d+"$/);
  });

  it('defines a holdout, which has no lift, and bumps the version', async () => {
    const before = await json<CampaignDto>(await request('campaigns/MC-1'));
    const response = await setExperiment(
      'MC-1',
      { ab_key: null, holdout: HOLDOUT },
      match(before.version),
    );
    expect(response.status).toBe(200);
    expect(response.headers.get('ETag')).toBe(`"${String(before.version + 1)}"`);
    expect(await json<ExperimentDto>(response)).toEqual({
      ab: null,
      holdout: HOLDOUT,
      lift: null,
      lift_unavailable: null,
    });
    expect(await experiment('MC-1')).toMatchObject({ holdout: HOLDOUT });
  });

  it('links a test and clears it with both null', async () => {
    const linked = await json<ExperimentDto>(
      await setExperiment('MC-1', { ab_key: 'AB-14', holdout: null }),
    );
    expect(linked.ab).toMatchObject({ key: 'AB-14', status: 'running' });
    expect(linked.lift).toBeNull();
    expect(linked.lift_unavailable).toBe('no_results');
    const cleared = await json<ExperimentDto>(
      await setExperiment('MC-1', { ab_key: null, holdout: null }),
    );
    expect(cleared).toEqual({ ab: null, holdout: null, lift: null, lift_unavailable: null });
  });

  it('flags an interim lift and says why a lift is withheld', async () => {
    const reason = async (key: string) => {
      const e = await json<ExperimentDto>(
        await setExperiment('MC-1', { ab_key: key, holdout: null }),
      );
      return e;
    };
    const interim = await reason('AB-16');
    expect(interim.lift).toMatchObject({ interim: true, label: 'causal' });
    expect(interim.lift_unavailable).toBeNull();
    expect((await reason('AB-17')).lift_unavailable).toBe('srm');
    expect((await reason('AB-18')).lift_unavailable).toBe('multiple_treatments');
    expect((await reason('AB-15')).lift_unavailable).toBe('no_primary_metric');
    expect((await reason('AB-17')).lift).toBeNull();
  });

  it('refuses both set, an unknown test and a bad holdout', async () => {
    const both = await setExperiment('MC-1', { ab_key: 'AB-13', holdout: HOLDOUT });
    expect(both.status).toBe(422);
    const unknown = await setExperiment('MC-1', { ab_key: 'AB-999', holdout: null });
    expect(unknown.status).toBe(422);
    expect((await problemOf(unknown)).module_code).toBe('campaigns.unknown_experiment');
    for (const holdout of [
      { ...HOLDOUT, audience: '' },
      { ...HOLDOUT, size_pct: 0 },
      { ...HOLDOUT, size_pct: 51 },
      { ...HOLDOUT, duration_days: 366 },
      { ...HOLDOUT, size_pct: 2.5 },
    ]) {
      const response = await setExperiment('MC-1', { ab_key: null, holdout });
      expect(response.status, JSON.stringify(holdout)).toBe(422);
    }
  });

  it('answers 412 on a stale If-Match with the current version', async () => {
    const stale = await setExperiment('MC-1', { ab_key: null, holdout: HOLDOUT }, match(99));
    expect(stale.status).toBe(412);
    expect((await problemOf(stale)).current_version).toBeGreaterThan(0);
  });

  it('has no PUT any more (ADR-0004)', async () => {
    // Asserted on the handler list: an unhandled PUT would make MSW throw, not answer 404.
    const methods = campaignV1Handlers
      .filter((h) => String(h.info.path).endsWith('/experiment'))
      .map((h) => String(h.info.method));
    expect(methods).toEqual(['GET']);
    expect(await experiment('MC-1')).toEqual({
      ab: null,
      holdout: null,
      lift: null,
      lift_unavailable: null,
    });
  });

  it('refuses a reader, a guest and a closed campaign', async () => {
    startMockSession(tom);
    expect((await setExperiment('MC-1', { ab_key: null, holdout: null })).status).toBe(403);
    startMockSession(gwen);
    expect((await request('campaigns/MC-1/experiment')).status).toBe(404);
    startMockSession(maya);
    const closed = await setExperiment('MC-8', { ab_key: null, holdout: null });
    expect(closed.status).toBe(409);
    expect((await request('campaigns/MC-99/experiment')).status).toBe(404);
  });
});

const templates = async () => json<TemplateDto[]>(await request('campaigns/templates'));
const INPUT = {
  type: 'webinar',
  label: 'Webinar, short form',
  channels: ['Newsletter'],
  funnel_emphasis: 'leads',
  goal_suggestion: { metric_key: 'MET-12' },
  milestone_tasks: ['Book the speaker', 'Send the invite'],
  sections: ['Overview', 'Goal'],
};

describe('the template editor routes', () => {
  it('lists the eleven built-in templates with version and updated_at', async () => {
    const list = await templates();
    expect(list).toHaveLength(11);
    expect(list.every((t) => t.built_in && t.version === 1)).toBe(true);
    expect(list.every((t) => t.funnel_emphasis === null)).toBe(true);
    expect(list[0]?.updated_at).toMatch(/^\d{4}-\d{2}-\d{2}T/);
    expect(list.find((t) => t.id === 'tpl-paid_ads')).toMatchObject({
      label: 'Paid ads',
      goal_suggestion: { metric_key: 'MET-7' },
    });
  });

  it('creates a custom template (admin only), listed after the built-in ones', async () => {
    const response = await post('campaigns/templates', INPUT);
    expect(response.status).toBe(201);
    const made = await json<TemplateDto>(response);
    expect(made).toMatchObject({ ...INPUT, built_in: false, version: 1 });
    expect(made.id).not.toBe('');
    const list = await templates();
    expect(list).toHaveLength(12);
    expect(list.at(-1)?.id).toBe(made.id);
    startMockSession(tom);
    expect((await post('campaigns/templates', INPUT)).status).toBe(403);
  });

  it('validates a create: label, type, caps and the metric', async () => {
    for (const over of [
      { label: '' },
      { label: 'x'.repeat(101) },
      { type: 'nope' },
      { channels: Array.from({ length: 21 }, (_, i) => `c${String(i)}`) },
      { milestone_tasks: Array.from({ length: 31 }, (_, i) => `t${String(i)}`) },
      { milestone_tasks: [''] },
      { funnel_emphasis: 'nope' },
    ]) {
      const response = await post('campaigns/templates', { ...INPUT, ...over });
      expect(response.status, JSON.stringify(over)).toBe(422);
    }
    const metric = await post('campaigns/templates', {
      ...INPUT,
      goal_suggestion: { metric_key: 'MET-999' },
    });
    expect(metric.status).toBe(422);
    expect((await problemOf(metric)).module_code).toBe('campaigns.unknown_metric');
  });

  it('patches with If-Match on the version, built-in ones included, and bumps it', async () => {
    const response = await patch(
      'campaigns/templates/tpl-webinar',
      { label: 'Webinar, new', milestone_tasks: ['Only one'] },
      match(1),
    );
    expect(response.status).toBe(200);
    expect(response.headers.get('ETag')).toBe('"2"');
    expect(await json<TemplateDto>(response)).toMatchObject({
      id: 'tpl-webinar',
      label: 'Webinar, new',
      milestone_tasks: ['Only one'],
      channels: expect.any(Array) as string[],
      version: 2,
      built_in: true,
    });
  });

  it('sets and clears the funnel emphasis on a patch, and keeps it when absent', async () => {
    const set = await patch(
      'campaigns/templates/tpl-webinar',
      { funnel_emphasis: 'won' },
      match(1),
    );
    expect(await json<TemplateDto>(set)).toMatchObject({ funnel_emphasis: 'won', version: 2 });
    const other = await patch('campaigns/templates/tpl-webinar', { label: 'Kept' }, match(2));
    expect(await json<TemplateDto>(other)).toMatchObject({ funnel_emphasis: 'won' });
    const cleared = await patch(
      'campaigns/templates/tpl-webinar',
      { funnel_emphasis: null },
      match(3),
    );
    expect(await json<TemplateDto>(cleared)).toMatchObject({ funnel_emphasis: null });
  });

  it('answers 412 for a stale version, and 422 for a type change or an unknown metric', async () => {
    await patch('campaigns/templates/tpl-webinar', { label: 'A' }, match(1));
    const stale = await patch('campaigns/templates/tpl-webinar', { label: 'B' }, match(1));
    expect(stale.status).toBe(412);
    expect((await problemOf(stale)).current_version).toBe(2);
    const type = await patch('campaigns/templates/tpl-webinar', { type: 'event' }, match(2));
    expect(type.status).toBe(422);
    const metric = await patch(
      'campaigns/templates/tpl-webinar',
      { goal_suggestion: { metric_key: 'MET-999' } },
      match(2),
    );
    expect((await problemOf(metric)).module_code).toBe('campaigns.unknown_metric');
    expect((await patch('campaigns/templates/tpl-missing', { label: 'A' })).status).toBe(404);
    startMockSession(tom);
    expect((await patch('campaigns/templates/tpl-webinar', { label: 'C' })).status).toBe(403);
  });

  it('deletes a custom template, but not a built-in one (409 template_built_in)', async () => {
    const made = await json<TemplateDto>(await post('campaigns/templates', INPUT));
    expect((await del(`campaigns/templates/${made.id}`)).status).toBe(204);
    expect(await templates()).toHaveLength(11);
    expect((await del(`campaigns/templates/${made.id}`)).status).toBe(404);
    const builtIn = await del('campaigns/templates/tpl-webinar');
    expect(builtIn.status).toBe(409);
    expect((await problemOf(builtIn)).module_code).toBe('campaigns.template_built_in');
    startMockSession(tom);
    expect((await del(`campaigns/templates/${made.id}`)).status).toBe(403);
  });

  it('refuses to delete a template a campaign uses (409 template_in_use)', async () => {
    const made = await json<TemplateDto>(await post('campaigns/templates', INPUT));
    const campaign = await post('campaigns', {
      name: 'From my template',
      type: 'webinar',
      template_id: made.id,
      seed_tasks: true,
    });
    expect(campaign.status).toBe(201);
    const tasks = await json<{ title: string }[]>(
      await request(`campaigns/${(await json<CampaignDto>(campaign)).key}/tasks`),
    );
    expect(tasks.map((t) => t.title)).toEqual(INPUT.milestone_tasks);
    const used = await del(`campaigns/templates/${made.id}`);
    expect(used.status).toBe(409);
    expect((await problemOf(used)).module_code).toBe('campaigns.template_in_use');
  });

  it('does not change the campaigns that were made from a template that is edited', async () => {
    const before = await json<CampaignDto>(await request('campaigns/MC-3'));
    await patch('campaigns/templates/tpl-webinar', { label: 'Changed' }, match(1));
    expect(await json<CampaignDto>(await request('campaigns/MC-3'))).toEqual(before);
  });
});
