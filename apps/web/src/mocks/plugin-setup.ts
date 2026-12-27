import { http, HttpResponse, type HttpHandler } from 'msw';
import type { Paths } from '@wrapt/api-client/client';
import { mockCrm } from './crm';
import { mockPricing } from './crm-pricing';
import { authenticate } from './http';
import { addMockStripeConnection, addMockStripeProvider } from './integrations';
import { openMockModuleSetup } from './projects';
import { mockRevenue, mockSource } from './revenue';

/**
 * The setups on first launch (PRD-15 section 5.5) for `pnpm dev:mock`, the tests and the visual
 * specs: a project in which nobody has opened the CRM yet. `localStorage['wrapt.mock.setup']`
 * picks what the server has: `crm` no Stripe account, `crm-accounts` two that no project uses,
 * `crm-stripe` one with products, `crm-reading` one whose products are still being read, `crm-off`
 * no analytics.
 */

export type MockSetupScenario = 'crm' | 'crm-accounts' | 'crm-stripe' | 'crm-reading' | 'crm-off';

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
