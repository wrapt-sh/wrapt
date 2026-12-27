import { http, HttpResponse, type HttpHandler } from 'msw';
import type { Paths } from '@wrapt/api-client/client';
import { mockCrm } from './crm';
import { mockPricing } from './crm-pricing';
import { authenticate, problem, roleOf } from './http';
import { addMockStripeConnection, addMockStripeProvider } from './integrations';
import { openMockModuleSetup } from './projects';
import { initialStatus, mockRevenue, mockSource } from './revenue';

/**
 * The setups on first launch (PRD-15 section 5.5) for `pnpm dev:mock`, the tests and the visual
 * specs: a project in which nobody has opened the CRM yet. `localStorage['wrapt.mock.setup']`
 * picks what the server has: `crm` no Stripe account, `crm-accounts` two that no project uses,
 * `crm-stripe` one with products, `crm-reading` one whose products are still being read, `crm-off`
 * no analytics. `revenue` a server with the analytics parts, `revenue-off` one without them,
 * `revenue-down` one whose parts do not answer.
 */

export type MockSetupScenario = 'crm' | 'crm-accounts' | 'crm-stripe' | 'crm-reading' | 'crm-off';

export type MockRevenueSetupScenario = 'revenue' | 'revenue-off' | 'revenue-down';

export type MockAnalyticsParts =
  Paths['/api/v1/analytics/parts']['get']['responses'][200]['content']['application/json'];

/** The analytics parts of the server (ADR-0133); tests and the scenarios change them. */
export const mockParts: { state: MockAnalyticsParts } = {
  state: { store: 'ready', revenue: 'ready' },
};

export function resetMockParts(): void {
  mockParts.state = { store: 'ready', revenue: 'ready' };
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
    imports:
      step === 'reading'
        ? [
            {
              source_id: source.id,
              first: true,
              planned: true,
              customers: { read: 1284, months_done: 96, months: 96 },
              payments: { read: 18400, months_done: 90, months: 144 },
            },
          ]
        : [],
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
  mockParts.state = { store: parts[scenario], revenue: parts[scenario] };
  mockRevenue.status = { runner_configured: true, sources: [] };
  mockRevenue.importsFirst = true;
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
