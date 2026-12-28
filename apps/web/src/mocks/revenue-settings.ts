import type {
  RevenueCreateExclusion as CreateExclusion,
  RevenueCreateMrrOverride as CreateMrrOverride,
  RevenueCreatePriceOverride as CreatePriceOverride,
  RevenueExclusion as Exclusion,
  RevenueLinkCustomer as LinkCustomer,
  RevenueMethodology as Methodology,
  RevenueMrrOverride as MrrOverride,
  RevenuePriceOverride as PriceOverride,
  RevenueSeatSettings as SeatSettings,
  RevenueUnmappedCustomer as UnmappedCustomer,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, etag, expectedVersion, problem, roleOf, versionConflict } from './http';
import { currentMockConnections } from './integrations';
import { mockRevenue, mockImportProgress, mockSource, revenueUser } from './revenue';

/*
 * The Revenue settings endpoints for `pnpm dev:mock` and the tests (DT7c-b S4): sources and their
 * commands, the methodology, the overrides, the seat settings and the Unmapped queue. Reads need
 * the revenue data class; the sources read and every write need an admin (the server's
 * `revenue:admin`). Fictional data; amounts are cents.
 */

export interface MockSettings {
  priceOverrides: PriceOverride[];
  mrrOverrides: MrrOverride[];
  exclusions: Exclusion[];
  seatSettings: Record<string, SeatSettings>;
  methodology: Methodology;
  unmapped: UnmappedCustomer[];
  /** Every write since the last reset: method, path, body and `If-Match`, for the tests. */
  writes: { method: string; path: string; body: unknown; ifMatch: string | null }[];
  /** The next write to this path fails with this status and code (once). */
  failNext: Record<string, { status: number; code: string }>;
}

const DAY = 86_400_000;
const ago = (days: number): string => new Date(Date.now() - days * DAY).toISOString();
const id = (n: number): string => `00000000-0000-7000-8000-0000000008${String(n).padStart(2, '0')}`;

/** The subscriptions Stripe reported (anything else is a 422 for an MRR override). */
export const KNOWN_SUBSCRIPTIONS: Record<string, string> = {
  sub_DT7cPinecrest: 'cus_DT7cpinecrestgames',
  sub_DT7cQuarry: 'cus_DT7cquarrylabs',
};

const initialPriceOverrides = (): PriceOverride[] => [
  {
    id: id(1),
    source: 'main',
    price_id: 'price_DT7cLegacyTeam',
    override_category: 'Team',
    override_kind: 'paid_seat',
    override_unlimited: null,
    version: 1,
    created_at: ago(40),
    updated_at: ago(40),
  },
];

const initialMrrOverrides = (): MrrOverride[] => [
  {
    id: id(11),
    source: 'main',
    stripe_subscription_id: 'sub_DT7cPinecrest',
    stripe_customer_id: 'cus_DT7cpinecrestgames',
    currency: 'usd',
    effective_from: '2026-07-01T00:00:00Z',
    effective_to: '2026-09-30T00:00:00Z',
    mrr_cents: 500_000,
    reason: 'Invoiced outside Stripe during the pilot',
    evidence: null,
    created_via: 'user',
    version: 1,
    created_at: ago(30),
    updated_at: ago(30),
  },
];

const initialExclusions = (): Exclusion[] => [
  {
    id: id(21),
    source: 'main',
    pattern: '%@internal.example',
    note: 'Our own test accounts',
    version: 1,
    created_at: ago(60),
    updated_at: ago(60),
  },
];

const seat = (source: string, threshold: number): SeatSettings => ({
  source,
  seat_metadata_key: 'product_name',
  unlimited_free_threshold: threshold,
  version: 1,
  updated_at: ago(90),
});

const initialMethodology = (): Methodology => ({
  vars: [
    { name: 'mrr_exclude_trials', value: true },
    { name: 'churn_grace_days', value: 3 },
    { name: 'seat_categories', value: ['Team', 'Pilot'] },
  ],
  vars_hash: '9f2c41d7a0be',
  critical_tests: ['mrr_sums_to_invoices', 'no_negative_mrr', 'movements_balance'],
  changes: [
    {
      id: id(31),
      summary: 'Grace period for failed payments set to 3 days',
      details: {},
      dbt_vars_hash: '9f2c41d7a0be',
      created_at: ago(14),
    },
    {
      id: id(32),
      summary: 'Trials are left out of MRR',
      details: {},
      dbt_vars_hash: '41ab77c0de19',
      created_at: ago(70),
    },
  ],
});

const link = (customer: string, company: { key: string; name: string } | null) => ({
  source: 'main',
  customer_id: customer,
  account_ref: null,
  account_method: null,
  company,
  company_method: company ? 'crm_resolver_domain' : null,
  valid_from: ago(5),
});

/**
 * The links the automatic methods derive on their own, by customer: what an unlink returns to
 * once the manual parts are gone (the server recomputes; it does not clear the link).
 */
function automaticLink(customer: string) {
  switch (customer) {
    case 'cus_DT7csableanalytics':
      return link(customer, { key: 'C-9', name: 'Sable Analytics Inc' });
    case 'cus_DT7cternrobotics':
      return {
        ...link(customer, null),
        account_ref: 'product:acct-tern-auto',
        account_method: 'stripe_metadata',
      };
    default:
      return null;
  }
}

function initialUnmapped(): UnmappedCustomer[] {
  return [
    {
      source: 'main',
      customer_id: 'cus_DT7cquarrylabs',
      name: 'Quarry Labs',
      mrr_cents: 180_000,
      currency: 'usd',
      link: null,
      suggestions: [
        {
          id: id(41),
          account_ref: null,
          company: { key: 'C-3', name: 'Quarry Labs Ltd' },
          reason: 'name_match',
          score: 0.92,
        },
      ],
    },
    {
      source: 'main',
      customer_id: 'cus_DT7cnorthwindlogistics',
      name: 'Northwind Logistics',
      mrr_cents: 144_000,
      currency: 'usd',
      link: null,
      suggestions: [],
    },
    {
      source: 'main',
      customer_id: 'cus_DT7csableanalytics',
      name: 'Sable Analytics',
      mrr_cents: 84_000,
      currency: 'usd',
      link: link('cus_DT7csableanalytics', { key: 'C-9', name: 'Sable Analytics Inc' }),
      suggestions: [],
    },
    {
      // Linked to a product account by hand, still without a company; the Stripe metadata
      // derives another account once the manual one is removed.
      source: 'main',
      customer_id: 'cus_DT7cternrobotics',
      name: 'Tern Robotics',
      mrr_cents: 60_000,
      currency: 'usd',
      link: {
        ...link('cus_DT7cternrobotics', null),
        account_ref: 'product:acct-tern-manual',
        account_method: 'manual',
      },
      suggestions: [],
    },
  ];
}

export const mockSettings: MockSettings = {
  priceOverrides: initialPriceOverrides(),
  mrrOverrides: initialMrrOverrides(),
  exclusions: initialExclusions(),
  seatSettings: { main: seat('main', 100), eu: seat('eu', 50) },
  methodology: initialMethodology(),
  unmapped: initialUnmapped(),
  writes: [],
  failNext: {},
};

export function resetMockSettings(): void {
  mockSettings.priceOverrides = initialPriceOverrides();
  mockSettings.mrrOverrides = initialMrrOverrides();
  mockSettings.exclusions = initialExclusions();
  mockSettings.seatSettings = { main: seat('main', 100), eu: seat('eu', 50) };
  mockSettings.methodology = initialMethodology();
  mockSettings.unmapped = initialUnmapped();
  mockSettings.writes = [];
  mockSettings.failNext = {};
}

/** A read: the revenue data class. */
const reader = (request: Request): Response | undefined => {
  if (mockRevenue.failing.includes(new URL(request.url).pathname))
    return problem(500, 'internal', 'Something went wrong');
  return revenueUser();
};

/** An admin-only read or write. */
function admin(): Response | undefined {
  const denied = revenueUser();
  if (denied) return denied;
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin'
    ? undefined
    : problem(403, 'forbidden', 'This request was refused');
}

/** Records a write and answers with a planned failure when the test set one. */
async function write(
  request: Request,
  withBody = true,
): Promise<{ body: unknown; denied?: Response }> {
  const path = new URL(request.url).pathname;
  const body: unknown = withBody ? await request.json().catch(() => null) : null;
  mockSettings.writes.push({
    method: request.method,
    path,
    body,
    ifMatch: request.headers.get('If-Match'),
  });
  const planned = mockSettings.failNext[path];
  if (planned) {
    mockSettings.failNext = Object.fromEntries(
      Object.entries(mockSettings.failNext).filter(([key]) => key !== path),
    );
    return { body, denied: problem(planned.status, planned.code, planned.code) };
  }
  const denied = admin();
  return denied ? { body, denied } : { body };
}

const sourceRow = (key: string) => mockRevenue.status.sources.find((s) => s.key === key);

function sourceCommand(name: 'pause' | 'resume' | 'pull' | 'backfill' | 'replay'): HttpHandler {
  return http.post<{ key: string }>(
    `/api/v1/revenue/sources/:key\\:${name}`,
    async ({ request, params }) => {
      const { body, denied } = await write(request, name !== 'pull' && name !== 'resume');
      if (denied) return denied;
      const row = sourceRow(params.key);
      if (!row) return problem(404, 'not_found', 'Source not found');
      const now = new Date().toISOString();
      if (name === 'pause') {
        row.status = 'paused';
        row.pause_reason = (body as { reason?: string | null } | null)?.reason ?? null;
      }
      if (name === 'resume') {
        row.status = 'active';
        row.pause_reason = null;
      }
      if (name === 'pull') row.last_pull_at = now;
      if (name === 'backfill') row.last_backfill_at = now;
      return HttpResponse.json(row);
    },
  );
}

const overlaps = (a: MrrOverride, from: string, to: string | null | undefined): boolean =>
  Date.parse(a.effective_from) < (to ? Date.parse(to) : Infinity) &&
  (a.effective_to ? Date.parse(a.effective_to) : Infinity) > Date.parse(from);

const created = (row: { id: string; version: number }, path: string) =>
  HttpResponse.json(row, {
    status: 201,
    headers: { ETag: `"${String(row.version)}"`, Location: `${path}/${row.id}` },
  });

export const settingsHandlers: HttpHandler[] = [
  http.get(
    '/api/v1/revenue/sources',
    () => admin() ?? HttpResponse.json({ items: mockRevenue.status.sources }),
  ),
  // An account that is bound to the project becomes its source; the same one again is that source.
  http.post('/api/v1/revenue/sources', async ({ request }) => {
    const { body, denied } = await write(request);
    if (denied) return denied;
    const input = body as { connection_id?: string } | null;
    const connection = currentMockConnections().find((c) => c.id === input?.connection_id);
    if (connection?.provider !== 'stripe') return problem(404, 'not_found', 'Connection not found');
    const known = mockRevenue.status.sources.find(
      (s) => s.stripe_account_id === connection.external_account_id,
    );
    if (known) return HttpResponse.json(known);
    const key = `source_${String(mockRevenue.status.sources.length + 1)}`;
    const row = mockSource(key, connection.display_name.replace('Stripe · ', ''));
    row.stripe_account_id = connection.external_account_id;
    if (mockRevenue.importsFirst) {
      row.last_backfill_at = null;
      mockRevenue.status.imports = [mockImportProgress(row.id)];
    }
    mockRevenue.status.sources.push(row);
    return HttpResponse.json(row, { status: 201 });
  }),
  sourceCommand('pause'),
  sourceCommand('resume'),
  sourceCommand('pull'),
  sourceCommand('backfill'),
  sourceCommand('replay'),

  http.get(
    '/api/v1/revenue/methodology',
    ({ request }) => reader(request) ?? HttpResponse.json(mockSettings.methodology),
  ),
  http.post('/api/v1/revenue/methodology/changes', async ({ request }) => {
    const { body, denied } = await write(request);
    if (denied) return denied;
    const input = body as { summary?: string };
    if (!input.summary?.trim()) return problem(422, 'invalid_body', 'The summary is required');
    const row = {
      id: id(50 + mockSettings.methodology.changes.length),
      summary: input.summary,
      details: {},
      dbt_vars_hash: mockSettings.methodology.vars_hash,
      created_at: new Date().toISOString(),
    };
    mockSettings.methodology.changes.unshift(row);
    return HttpResponse.json(row, { status: 201 });
  }),

  http.get(
    '/api/v1/revenue/price-overrides',
    ({ request }) => reader(request) ?? HttpResponse.json({ items: mockSettings.priceOverrides }),
  ),
  http.post('/api/v1/revenue/price-overrides', async ({ request }) => {
    const { body, denied } = await write(request);
    if (denied) return denied;
    const input = body as CreatePriceOverride;
    if (
      mockSettings.priceOverrides.some(
        (p) => p.source === input.source && p.price_id === input.price_id,
      )
    )
      return problem(409, 'conflict', 'This price already has an override', {
        reason: 'overlapping_override',
      });
    const row: PriceOverride = {
      id: id(100 + mockSettings.priceOverrides.length),
      source: input.source,
      price_id: input.price_id,
      override_category: input.override_category ?? '',
      override_kind: input.override_kind ?? '',
      override_unlimited: input.override_unlimited ?? null,
      version: 1,
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
    };
    mockSettings.priceOverrides.push(row);
    return created(row, '/api/v1/revenue/price-overrides');
  }),
  http.delete<{ id: string }>(
    '/api/v1/revenue/price-overrides/:id',
    async ({ request, params }) => {
      const { denied } = await write(request, false);
      if (denied) return denied;
      mockSettings.priceOverrides = mockSettings.priceOverrides.filter((p) => p.id !== params.id);
      return new HttpResponse(null, { status: 204 });
    },
  ),

  http.get(
    '/api/v1/revenue/mrr-overrides',
    ({ request }) => reader(request) ?? HttpResponse.json({ items: mockSettings.mrrOverrides }),
  ),
  http.post('/api/v1/revenue/mrr-overrides', async ({ request }) => {
    const { body, denied } = await write(request);
    if (denied) return denied;
    const input = body as CreateMrrOverride;
    const customer = KNOWN_SUBSCRIPTIONS[input.stripe_subscription_id];
    if (!customer)
      return problem(422, 'validation_failed', 'Stripe never reported this subscription', {
        errors: [{ pointer: '/stripe_subscription_id', code: 'unknown_subscription' }],
      });
    const clash = mockSettings.mrrOverrides.some(
      (o) =>
        o.source === input.source &&
        o.stripe_subscription_id === input.stripe_subscription_id &&
        overlaps(o, input.effective_from, input.effective_to),
    );
    if (clash)
      return problem(409, 'conflict', 'A live override covers part of the range', {
        reason: 'overlapping_override',
      });
    const row: MrrOverride = {
      id: id(150 + mockSettings.mrrOverrides.length),
      source: input.source,
      stripe_subscription_id: input.stripe_subscription_id,
      stripe_customer_id: customer,
      currency: input.currency ?? 'usd',
      effective_from: input.effective_from,
      effective_to: input.effective_to ?? null,
      mrr_cents: input.mrr_cents,
      reason: input.reason,
      evidence: input.evidence ?? null,
      created_via: 'user',
      version: 1,
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
    };
    mockSettings.mrrOverrides.push(row);
    return created(row, '/api/v1/revenue/mrr-overrides');
  }),
  http.delete<{ id: string }>('/api/v1/revenue/mrr-overrides/:id', async ({ request, params }) => {
    const { denied } = await write(request, false);
    if (denied) return denied;
    mockSettings.mrrOverrides = mockSettings.mrrOverrides.filter((o) => o.id !== params.id);
    return new HttpResponse(null, { status: 204 });
  }),

  http.get(
    '/api/v1/revenue/exclusions',
    ({ request }) => reader(request) ?? HttpResponse.json({ items: mockSettings.exclusions }),
  ),
  http.post('/api/v1/revenue/exclusions', async ({ request }) => {
    const { body, denied } = await write(request);
    if (denied) return denied;
    const input = body as CreateExclusion;
    if (
      mockSettings.exclusions.some((e) => e.source === input.source && e.pattern === input.pattern)
    )
      return problem(409, 'conflict', 'This exclusion exists', { reason: 'already_exists' });
    const row: Exclusion = {
      id: id(200 + mockSettings.exclusions.length),
      source: input.source,
      pattern: input.pattern,
      note: input.note ?? null,
      version: 1,
      created_at: new Date().toISOString(),
      updated_at: new Date().toISOString(),
    };
    mockSettings.exclusions.push(row);
    return created(row, '/api/v1/revenue/exclusions');
  }),
  http.delete<{ id: string }>('/api/v1/revenue/exclusions/:id', async ({ request, params }) => {
    const { denied } = await write(request, false);
    if (denied) return denied;
    mockSettings.exclusions = mockSettings.exclusions.filter((e) => e.id !== params.id);
    return new HttpResponse(null, { status: 204 });
  }),

  http.get<{ source: string }>('/api/v1/revenue/seat-settings/:source', ({ request, params }) => {
    const denied = reader(request);
    if (denied) return denied;
    const row = mockSettings.seatSettings[params.source];
    return row
      ? HttpResponse.json(row, { headers: etag(row.version) })
      : problem(404, 'not_found', 'Source not found');
  }),
  http.patch<{ source: string }>(
    '/api/v1/revenue/seat-settings/:source',
    async ({ request, params }) => {
      const { body, denied } = await write(request);
      if (denied) return denied;
      const row = mockSettings.seatSettings[params.source];
      if (!row) return problem(404, 'not_found', 'Source not found');
      const expected = expectedVersion(request);
      if (expected === undefined)
        return problem(428, 'precondition_required', 'If-Match is required');
      if (expected instanceof Response) return expected;
      if (expected !== row.version) return versionConflict(row);
      const patch = body as Partial<SeatSettings>;
      if (patch.seat_metadata_key != null) row.seat_metadata_key = patch.seat_metadata_key;
      if (patch.unlimited_free_threshold != null)
        row.unlimited_free_threshold = patch.unlimited_free_threshold;
      row.version += 1;
      row.updated_at = new Date().toISOString();
      return HttpResponse.json(row, { headers: etag(row.version) });
    },
  ),

  http.get(
    '/api/v1/revenue/mapping/unmapped',
    ({ request }) => reader(request) ?? HttpResponse.json({ items: mockSettings.unmapped }),
  ),
  http.post<{ source: string; customer_id: string }>(
    '/api/v1/revenue/customers/:source/:customer_id\\:acceptSuggestion',
    async ({ request, params }) => {
      const { body, denied } = await write(request);
      if (denied) return denied;
      const row = mockSettings.unmapped.find((c) => c.customer_id === params.customer_id);
      const wanted = (body as { suggestion_id?: string } | null)?.suggestion_id;
      const suggestion = row?.suggestions.find((s) => s.id === wanted);
      if (!row || !suggestion) return problem(404, 'not_found', 'Suggestion not found');
      mockSettings.unmapped = mockSettings.unmapped.filter((c) => c !== row);
      return HttpResponse.json({ link: link(row.customer_id, suggestion.company ?? null) });
    },
  ),
  http.post<{ source: string; customer_id: string }>(
    '/api/v1/revenue/customers/:source/:customer_id\\:link',
    async ({ request, params }) => {
      const { body, denied } = await write(request);
      if (denied) return denied;
      const row = mockSettings.unmapped.find((c) => c.customer_id === params.customer_id);
      if (!row) return problem(404, 'not_found', 'Customer not found');
      const input = body as LinkCustomer;
      mockSettings.unmapped = mockSettings.unmapped.filter((c) => c !== row);
      return HttpResponse.json({
        link: link(
          row.customer_id,
          input.company_key ? { key: input.company_key, name: input.company_key } : null,
        ),
      });
    },
  ),
  http.post<{ source: string; customer_id: string }>(
    '/api/v1/revenue/customers/:source/:customer_id\\:unlink',
    async ({ request, params }) => {
      const { denied } = await write(request, false);
      if (denied) return denied;
      const row = mockSettings.unmapped.find((c) => c.customer_id === params.customer_id);
      if (!row) return problem(404, 'not_found', 'Customer not found');
      row.link = automaticLink(row.customer_id);
      return HttpResponse.json({ link: row.link });
    },
  ),
];
