import { http, HttpResponse, type HttpHandler } from 'msw';
import type { Paths } from '@wrapt/api-client/client';
import { mockCrm } from './crm';
import { mockPricing } from './crm-pricing';
import { authenticate, problem, roleOf } from './http';
import { addMockStripeConnection, addMockStripeProvider } from './integrations';
import { openMockModuleSetup } from './projects';
import { mockProduct } from './product-analytics';
import { initialStatus, mockImportProgress, mockRevenue, mockSource } from './revenue';
import { mockWeb } from './web-analytics';

/**
 * The setups on first launch (PRD-15 section 5.5) for `pnpm dev:mock`, the tests and the visual
 * specs: a project in which nobody has opened the CRM yet. `localStorage['wrapt.mock.setup']`
 * picks what the server has: `crm` no Stripe account, `crm-accounts` two that no project uses,
 * `crm-stripe` one with products, `crm-reading` one whose products are still being read, `crm-off`
 * no analytics. `revenue` a server with the analytics parts, `revenue-off` one without them,
 * `revenue-down` one whose parts do not answer. `web` a project without a site, `web-seen` one
 * whose site sends its first visit as soon as it exists, `web-no-country` a server that cannot
 * tell a visitor's country, `web-private` one that only this computer reaches, `web-off` one
 * without the parts, `web-buckets` one whose file storage lacks the two buckets. `product` a
 * project with a site and no app, `product-seen`, `product-alone` one without a site, `product-off`.
 */

export type MockSetupScenario = 'crm' | 'crm-accounts' | 'crm-stripe' | 'crm-reading' | 'crm-off';

export type MockRevenueSetupScenario = 'revenue' | 'revenue-off' | 'revenue-down';

export type MockWebSetupScenario =
  'web' | 'web-seen' | 'web-no-country' | 'web-private' | 'web-off' | 'web-buckets';

export type MockProductSetupScenario = 'product' | 'product-seen' | 'product-alone' | 'product-off';

export type MockAnalyticsParts =
  Paths['/api/v1/analytics/parts']['get']['responses'][200]['content']['application/json'];

const allParts = (): MockAnalyticsParts => ({
  store: 'ready',
  collector: 'ready',
  country: 'table',
  revenue: 'ready',
  public_address: 'https://wrapt.example',
  public: true,
});

/** The analytics parts of the server (ADR-0133); tests and the scenarios change them. */
export const mockParts: { state: MockAnalyticsParts } = { state: allParts() };

export function resetMockParts(): void {
  mockParts.state = allParts();
}

/**
 * How far the import of a newly connected account is, step by step: `reading` has the customers
 * and part of the payments, `calculating` has all of it, `ready` has the first numbers.
 */
export function mockImport(step: 'reading' | 'calculating' | 'ready'): void {
  const [source] = mockRevenue.status.sources;
  if (source === undefined) throw new Error('no account is connected');
  const at = new Date().toISOString();
  const published = initialStatus();
  source.last_backfill_at = step === 'reading' ? null : at;
  mockRevenue.status = {
    runner_configured: true,
    sources: [source],
    imports: step === 'reading' ? [mockImportProgress(source.id)] : [],
    ...(step === 'ready' && published.current_build
      ? { current_build: { ...published.current_build, data_through: at }, data_through: at }
      : {}),
  };
}

export function startMockRevenueSetup(scenario: MockRevenueSetupScenario): void {
  openMockModuleSetup('revenue');
  addMockStripeProvider();
  mockPricing.catalog = scenario === 'revenue' ? 'ok' : 'unavailable';
  const parts = {
    revenue: 'ready',
    'revenue-off': 'missing',
    'revenue-down': 'unreachable',
  } as const;
  mockParts.state = { ...allParts(), store: parts[scenario], revenue: parts[scenario] };
  mockRevenue.status = { runner_configured: true, sources: [] };
  mockRevenue.importsFirst = true;
}

const NO_PARTS = {
  store: 'missing',
  collector: 'off',
  country: 'none',
  revenue: 'missing',
} as const;

/** A visit of the site that was just connected, or of the one named; `ZZ` is an unknown country. */
export function mockVisit(visit: { path?: string; country?: string; event?: string } = {}): void {
  const n = mockWeb.feed.length + 1;
  mockWeb.feed.push({
    uuid: `00000000-0000-7000-9200-${String(n).padStart(12, '0')}`,
    timestamp: new Date().toISOString(),
    event: visit.event ?? '$pageview',
    path: visit.path ?? '/pricing',
    country: visit.country ?? 'DE',
    device_type: 'desktop',
    referrer_domain: '',
  });
}

export function startMockWebSetup(scenario: MockWebSetupScenario): void {
  openMockModuleSetup('web');
  Object.assign(mockWeb, { properties: [], admin: [], feed: [], seen: [], goals: [], events: [] });
  mockWeb.live = { now: 0, top: null };
  mockWeb.countrySource = scenario === 'web-no-country' ? 'none' : 'db_ip';
  mockParts.state = {
    ...allParts(),
    ...(scenario === 'web-off' ? NO_PARTS : {}),
    ...(scenario === 'web-buckets' ? { collector: 'archive_missing' as const } : {}),
    ...(scenario === 'web-no-country' ? { country: 'none' as const } : {}),
    ...(scenario === 'web-private'
      ? { public_address: 'http://127.0.0.1:18080', public: false }
      : {}),
  };
  if (scenario === 'web-seen') mockVisit();
}

/** The event that the app which was just connected sends first. */
export function mockEvent(property: string, event = 'report_created'): void {
  mockProduct.arrived.push({ property, event, path: '/reports', at: new Date().toISOString() });
}

export function startMockProductSetup(scenario: MockProductSetupScenario): void {
  openMockModuleSetup('product');
  mockWeb.admin = scenario === 'product-alone' ? [] : mockWeb.admin.filter((p) => p.kind === 'web');
  mockWeb.properties = mockWeb.properties.filter((p) =>
    mockWeb.admin.some((a) => a.slug === p.slug),
  );
  Object.assign(mockProduct, { quiet: true, dashboards: [], insights: [], arrived: [] });
  mockParts.state = { ...allParts(), ...(scenario === 'product-off' ? NO_PARTS : {}) };
  if (scenario === 'product-seen') mockEvent('app-acme-example');
}

type CatalogState =
  Paths['/api/v1/revenue/catalog']['get']['responses'][200]['content']['application/json'];

export function startMockCrmSetup(scenario: MockSetupScenario): void {
  openMockModuleSetup('crm');
  addMockStripeProvider();
  if (scenario === 'crm-accounts') {
    addMockStripeConnection('acct_1North', 'Acme North');
    addMockStripeConnection('acct_2South', 'Acme South');
  }
  Object.assign(mockCrm, {
    companies: [],
    deals: [],
    persons: [],
    suggestions: [],
    timeline: [],
    signals: [],
    accounts: [],
  });
  mockPricing.rule = { mode: 'manual', unit_label: 'unit', unit_label_plural: 'units' };
  mockPricing.catalog = scenario === 'crm-off' ? 'unavailable' : 'ok';
  mockPricing.reading = scenario === 'crm-reading';
  mockRevenue.status.sources =
    scenario === 'crm-stripe' || scenario === 'crm-reading' ? [mockSource('acme', 'Acme')] : [];
}

export const pluginSetupHandlers: HttpHandler[] = [
  http.get('/api/v1/analytics/parts', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) !== 'admin') return problem(403, 'forbidden', 'This request was refused');
    return HttpResponse.json(mockParts.state);
  }),
  // Whether Stripe prices can be read here, and the project's accounts.
  http.get('/api/v1/revenue/catalog', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const state: CatalogState = {
      available: mockPricing.catalog !== 'unavailable',
      sources:
        mockPricing.catalog === 'no_source'
          ? []
          : mockRevenue.status.sources.map(({ key, label }) => ({ key, label })),
    };
    return HttpResponse.json(state, { headers: { 'Cache-Control': 'no-store' } });
  }),
];
