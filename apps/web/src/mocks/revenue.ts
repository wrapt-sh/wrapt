import type {
  CashDay,
  CashflowReport,
  CashWindow,
  ChurnReport,
  CohortMatrix,
  RevenueCustomerDetail as CustomerDetail,
  RevenueCustomerListRow as CustomerRow,
  MeteredReport,
  MovementBucket,
  MovementList,
  MovementRow,
  MovementSeries,
  MrrPoint,
  MrrSeries,
  PrepaymentRow,
  RevenueSourceSummary,
  RevenueStatus,
  RevenueSummary,
  RevenueSegment as Segment,
  RevenueSegmentFilter as SegmentFilter,
  RevenueSubscriptionRow as SubscriptionRow,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, problem } from './http';
import { resetMockSettings } from './revenue-settings';

/*
 * `/api/v1/revenue/*` for `pnpm dev:mock` and the tests (DT7c-b S1, S2): the status read, the
 * Overview summary, the MRR and movement series, the largest movements, the activities and the
 * cash flow. A user without the revenue data class gets 403 (the server's refusal). Fictional
 * data (accounts `acct_DT7c...`, customers and companies of the mockup's invented set); amounts
 * are cents.
 */

export interface MockRevenue {
  status: RevenueStatus;
  summary: RevenueSummary;
  mrr: MrrSeries;
  movements: MovementSeries;
  /** The largest movements of the period, biggest first. */
  largest: MovementRow[];
  /** Every movement, newest first; the activities read filters it. */
  activities: MovementRow[];
  cashflow: CashflowReport;
  cohorts: CohortMatrix;
  churn: ChurnReport;
  metered: MeteredReport;
  /** Every customer, largest MRR first (the list and the drawer read them). */
  customers: CustomerRow[];
  /** The saved segments. */
  segments: Segment[];
  /** The query strings of the reads since the last reset, for the tests (`source=eu`). */
  reads: { path: string; search: URLSearchParams }[];
  /** Paths answered with a 500, to test a read that fails. */
  failing: string[];
  /** Rows per customers page (default: everything on one page), to test `next_cursor`. */
  customerPageSize: number | undefined;
  /** Serve users without the revenue data class too (a test of the SPA's own check). */
  anyone: boolean;
  /** An account that is connected now has not been read yet. */
  importsFirst: boolean;
}

const MINUTE = 60_000;
const ago = (minutes: number): string => new Date(Date.now() - minutes * MINUTE).toISOString();

export const mockSource = (key: string, label: string): RevenueSourceSummary => ({
  consecutive_failures: 0,
  currency: 'usd',
  id: `00000000-0000-7000-8000-0000000000${key === 'main' ? '01' : '02'}`,
  key,
  label,
  last_backfill_at: ago(60 * 24 * 30),
  last_event_at: ago(3),
  last_pull_at: ago(10),
  last_webhook_at: ago(3),
  status: 'active',
  stripe_account_id: `acct_DT7c${key}`,
});

/** A first import that has the customers and part of the payments. */
export const mockImportProgress = (
  source: string,
): NonNullable<RevenueStatus['imports']>[number] => ({
  source_id: source,
  first: true,
  planned: true,
  customers: { read: 1284, months_done: 96, months: 96 },
  payments: { read: 18400, months_done: 90, months: 144 },
});

/** One published build, data ten minutes old, checks passing, two sources. */
export function initialStatus(): RevenueStatus {
  return {
    current_build: {
      data_through: ago(10),
      finished_at: ago(8),
      id: '00000000-0000-7000-8000-0000000000b1',
      is_current: true,
      kind: 'incremental',
      number: 12,
      started_at: ago(12),
      status: 'published',
      tests_failed: 0,
      tests_passed: 41,
    },
    data_through: ago(10),
    runner_configured: true,
    sources: [mockSource('main', 'Main account'), mockSource('eu', 'EU account')],
  };
}

const MONTHS = [
  '2025-11-01',
  '2025-12-01',
  '2026-01-01',
  '2026-02-01',
  '2026-03-01',
  '2026-04-01',
  '2026-05-01',
  '2026-06-01',
  '2026-07-01',
  '2026-08-01',
  '2026-09-01',
  '2026-10-01',
];
/** MRR at the end of each month, in dollars (the mockup's `REV_MRR`). */
const MRR_DOLLARS = [
  9800, 12100, 14050, 16900, 19800, 23500, 27200, 31000, 35400, 40100, 46000, 52380,
];
const round10 = (v: number): number => Math.round(v / 10) * 10;

function movementBuckets(): MovementBucket[] {
  return MONTHS.map((period, i) => {
    const prev = i > 0 ? (MRR_DOLLARS[i - 1] ?? 0) : 8100;
    const net = (MRR_DOLLARS[i] ?? 0) - prev;
    if (i === MONTHS.length - 1) {
      return bucket(period, 6300, 1900, 360, -380, -1800);
    }
    const churn = -round10(prev * 0.021);
    const contraction = -round10(prev * 0.011);
    const reactivation = round10(prev * 0.005);
    const expansion = round10(prev * 0.05);
    return bucket(
      period,
      net - churn - contraction - reactivation - expansion,
      expansion,
      reactivation,
      contraction,
      churn,
    );
  });
}

function bucket(
  period: string,
  added: number,
  expansion: number,
  reactivation: number,
  contraction: number,
  churn: number,
): MovementBucket {
  return {
    period,
    new_cents: added * 100,
    expansion_cents: expansion * 100,
    reactivation_cents: reactivation * 100,
    contraction_cents: contraction * 100,
    churn_cents: churn * 100,
    net_cents: (added + expansion + reactivation + contraction + churn) * 100,
  };
}

const COMPANIES = {
  pinecrest: { key: 'C-11', name: 'Pinecrest Games' },
  quillstack: { key: 'C-12', name: 'Quillstack' },
  fernhill: { key: 'C-13', name: 'Fernhill Studio' },
};

function movement(
  at: string,
  name: string,
  kind: string,
  delta: number,
  before: number,
  detail: string | null,
  interval: string,
  plan: string,
  company?: { key: string; name: string },
): MovementRow {
  const slug = name.toLowerCase().replace(/[^a-z]/g, '');
  return {
    at: `${at}T09:00:00Z`,
    billing_interval: interval,
    currency: 'usd',
    customer: {
      customer_id: `cus_DT7c${slug}`,
      name,
      source: 'main',
      ...(company ? { company } : {}),
    },
    detail,
    inferred: false,
    kind,
    mrr_after_cents: (before + delta) * 100,
    mrr_before_cents: before * 100,
    mrr_delta_cents: delta * 100,
    mrr_override: false,
    plan,
    subscription_id: `sub_DT7c${slug}`,
  };
}

/** The mockup's "largest movements this month", biggest first by size. */
function largestMovements(): MovementRow[] {
  return [
    movement(
      '2026-10-19',
      'Pinecrest Games',
      'expansion',
      1000,
      6500,
      null,
      'quarter',
      'Team',
      COMPANIES.pinecrest,
    ),
    movement('2026-10-17', 'Lumen Labs', 'new', 600, 0, null, 'year', 'Team'),
    movement(
      '2026-10-15',
      'Fernhill Studio',
      'expansion',
      300,
      1500,
      null,
      'month',
      'Team',
      COMPANIES.fernhill,
    ),
    movement('2026-10-14', 'Brightwave Data', 'new', 480, 0, null, 'month', 'Team'),
    movement(
      '2026-10-12',
      'Orchard Mobile',
      'churn',
      -540,
      540,
      'Payment stopped',
      'month',
      'Team',
    ),
    movement(
      '2026-10-08',
      'Quillstack',
      'new',
      1800,
      0,
      null,
      'month',
      'Pilot',
      COMPANIES.quillstack,
    ),
    movement('2026-10-08', 'Sable Analytics', 'contraction', -240, 1080, null, 'month', 'Team'),
    movement('2026-10-06', 'Nimbus Freight', 'reactivation', 360, 0, null, 'month', 'Team'),
    movement('2026-10-02', 'Quarry Labs', 'new', 1800, 0, null, 'year', 'Team'),
    movement(
      '2026-10-01',
      'Fernhill Studio',
      'new',
      1500,
      0,
      null,
      'month',
      'Team',
      COMPANIES.fernhill,
    ),
  ].sort((a, b) => Math.abs(b.mrr_delta_cents) - Math.abs(a.mrr_delta_cents));
}

/** Earlier history of two customers, so a drill-down has more than the month's row. */
function earlierMovements(): MovementRow[] {
  return [
    movement(
      '2026-09-22',
      'Pinecrest Games',
      'new',
      6500,
      0,
      null,
      'quarter',
      'Team',
      COMPANIES.pinecrest,
    ),
    movement(
      '2026-08-12',
      'Fernhill Studio',
      'contraction',
      -120,
      1620,
      null,
      'month',
      'Team',
      COMPANIES.fernhill,
    ),
  ];
}

const win = (key: string, label: string, dollars: number, to = '2026-10-20'): CashWindow => ({
  key,
  label,
  to,
  from: key === 'all' ? null : to,
  gross_cents: dollars * 100,
  net_cents: dollars * 100,
  refunds_cents: 0,
  fees_cents: Math.round(dollars * 3),
});

function cashDays(): CashDay[] {
  const out: CashDay[] = [];
  const start = Date.parse('2026-09-21T00:00:00Z');
  const prepaid: Record<string, number> = {
    '2026-09-22': 19500,
    '2026-10-02': 21600,
    '2026-10-17': 7200,
    '2026-10-19': 2000,
  };
  for (let i = 0; i < 30; i += 1) {
    const date = new Date(start + i * 86_400_000).toISOString().slice(0, 10);
    const weekend = [0, 6].includes(new Date(`${date}T00:00:00Z`).getUTCDay());
    out.push({
      date,
      monthly_cents: Math.round((weekend ? 380 : 1350) * (1 + i * 0.006)) * 100,
      prepayments_cents: (prepaid[date] ?? 0) * 100,
      refunds_cents: date === '2026-10-05' ? 18000 : 0,
      fees_cents: 4000,
    });
  }
  return out;
}

function prepayments(): PrepaymentRow[] {
  const row = (date: string, name: string, what: string, dollars: number): PrepaymentRow => ({
    date,
    what,
    amount_cents: dollars * 100,
    customer: { customer_id: 'cus_DT7c', name, source: 'main' },
  });
  return [
    row('2026-09-22', 'Pinecrest Games', 'Team, billed quarterly', 19500),
    row('2026-10-02', 'Quarry Labs', 'Team, billed yearly', 21600),
    row('2026-10-17', 'Lumen Labs', 'Team, billed yearly', 7200),
    row('2026-10-19', 'Pinecrest Games', 'Team, billed quarterly', 2000),
  ];
}

/** The mockup's Overview, in cents: MRR $52,380, +13.9% on September, 131 customers, 921 seats. */
export function initialSummary(): RevenueSummary {
  const series: MrrPoint[] = MONTHS.map((period, i) => ({
    period,
    mrr_cents: (MRR_DOLLARS[i] ?? 0) * 100,
    arr_cents: (MRR_DOLLARS[i] ?? 0) * 1200,
  }));
  const largest = largestMovements();
  return {
    source: 'all',
    currency: 'usd',
    from: '2026-10-01',
    to: '2026-10-20',
    data_through: ago(10),
    cash: [
      win('today', 'Today', 1840),
      win('d7', 'Last 7 days', 14920),
      win('d30', 'Last 30 days', 61300),
      win('prev30', 'Previous 30 days', 51950),
      win('all', 'All time', 412600),
    ],
    definitions: [
      { key: 'mrr', text: 'MRR at the end of the period, after discounts. ARR is MRR x 12.' },
      {
        key: 'net_new_mrr',
        text: 'New, expansion and reactivation MRR minus contraction and churn.',
      },
      { key: 'active_customers', text: 'Customers with MRR above zero at the end of the period.' },
      { key: 'gross_mrr_churn', text: '(Churn + contraction) / MRR at the start of the period.' },
      {
        key: 'net_mrr_retention',
        text: '1 - (churn + contraction - expansion - reactivation) / MRR at the start.',
      },
      { key: 'arpa', text: 'MRR / customers with MRR above zero; per seat it is MRR / seats.' },
    ],
    movement_series: movementBuckets(),
    mrr_series: series,
    non_stripe_mrr_bp: 120,
    tiles: {
      mrr_cents: 5238000,
      previous_mrr_cents: 4600000,
      mrr_change_bp: 1387,
      arr_cents: 62856000,
      net_new_mrr_cents: 638000,
      mrr_in_cents: 856000,
      mrr_out_cents: 218000,
      active_customers: 131,
      active_subscriptions: 148,
      seats: 921,
      churned_customers: 4,
      gross_mrr_churn_bp: 474,
      net_mrr_retention_bp: 10017,
      arpa_cents: 39985,
      arpa_per_seat_cents: 5687,
    },
    top_wins: largest.filter((r) => r.kind === 'new' || r.kind === 'expansion').slice(0, 5),
  };
}

function initialMrr(): MrrSeries {
  return {
    source: 'all',
    currency: 'usd',
    granularity: 'month',
    items: initialSummary().mrr_series,
  };
}

function initialMovements(): MovementSeries {
  return { source: 'all', currency: 'usd', granularity: 'month', items: movementBuckets() };
}

function initialCashflow(): CashflowReport {
  return {
    source: 'all',
    currency: 'usd',
    as_of: '2026-10-20',
    windows: initialSummary().cash,
    series: cashDays(),
    prepayments: prepayments(),
  };
}

/** Six monthly cohorts, May to October: revenue and logo retention in basis points per month. */
function initialCohorts(): CohortMatrix {
  const rows: [string, number, number, number[], number[]][] = [
    [
      '2026-05-01',
      14,
      230000,
      [10000, 9700, 10400, 10900, 11200, 11500],
      [10000, 9300, 9300, 9300, 9000, 9000],
    ],
    ['2026-06-01', 16, 280000, [10000, 9500, 10200, 10800, 11000], [10000, 9400, 9400, 9100, 9100]],
    ['2026-07-01', 19, 340000, [10000, 9600, 10100, 10500], [10000, 9500, 9200, 9200]],
    ['2026-08-01', 21, 390000, [10000, 9800, 10300], [10000, 9700, 9500]],
    ['2026-09-01', 24, 650000, [10000, 9700], [10000, 9600]],
    ['2026-10-01', 22, 630000, [10000], [10000]],
  ];
  return {
    source: 'all',
    currency: 'usd',
    period: 'month',
    mode: 'revenue',
    cohorts: rows.map(([cohort, size, initial, revenue, logo]) => ({
      cohort,
      size,
      initial_mrr_cents: initial,
      cells: revenue.map((bp, offset) => ({
        offset,
        customers: Math.round((size * (logo[offset] ?? 0)) / 10000),
        mrr_cents: Math.round((initial * bp) / 10000),
        revenue_retention_bp: bp,
        logo_retention_bp: logo[offset] ?? 0,
      })),
    })),
  };
}

function initialChurn(): ChurnReport {
  const bucket = (
    period: string,
    start: number,
    customers: number,
    churn: number,
    contraction: number,
    expansion: number,
    reactivation: number,
  ) => ({
    period,
    start_mrr_cents: start * 100,
    churned_customers: customers,
    churn_cents: churn * 100,
    contraction_cents: contraction * 100,
    expansion_cents: expansion * 100,
    reactivation_cents: reactivation * 100,
    gross_mrr_churn_bp: Math.round(((churn + contraction) / start) * 10000),
    net_mrr_churn_bp: Math.round(
      ((churn + contraction - expansion - reactivation) / start) * 10000,
    ),
  });
  const row = (rows: MovementRow[]) => rows;
  const all = everything();
  return {
    source: 'all',
    currency: 'usd',
    granularity: 'month',
    series: [
      bucket('2026-08-01', 35400, 3, 740, 390, 1770, 180),
      bucket('2026-09-01', 40100, 4, 840, 440, 2000, 200),
      bucket('2026-10-01', 46000, 5, 1800, 380, 1900, 360),
    ],
    churned: row(all.filter((m) => m.kind === 'churn')),
    reactivated: row(all.filter((m) => m.kind === 'reactivation')),
  };
}

function initialMetered(): MeteredReport {
  const items = [];
  const start = Date.parse('2026-10-14T00:00:00Z');
  for (let i = 0; i < 7; i += 1) {
    const date = new Date(start + i * 86_400_000).toISOString().slice(0, 10);
    items.push(
      {
        date,
        plan_key: 'api-calls',
        product_name: 'API calls',
        paid_cents: (120 + i * 10) * 100,
        open_cents: i >= 5 ? 4000 : 0,
        lines: 3 + i,
      },
      {
        date,
        plan_key: 'storage',
        product_name: 'Storage',
        paid_cents: 3500,
        open_cents: 0,
        lines: 2,
      },
    );
  }
  return {
    source: 'all',
    currency: 'usd',
    from: '2026-10-01',
    to: '2026-10-20',
    paid_cents: items.reduce((n, r) => n + r.paid_cents, 0),
    open_cents: items.reduce((n, r) => n + r.open_cents, 0),
    items,
  };
}

function everything(): MovementRow[] {
  return [...largestMovements(), ...earlierMovements()].sort((a, b) => b.at.localeCompare(a.at));
}

const customer = (
  name: string,
  plan: string,
  interval: string,
  seats: number,
  mrr: number,
  since: string,
  company?: { key: string; name: string },
): CustomerRow => ({
  billing_interval: interval,
  cohort: `${since.slice(0, 7)}-01`,
  currency: 'usd',
  customer: {
    customer_id: `cus_DT7c${name.toLowerCase().replace(/[^a-z]/g, '')}`,
    name,
    source: 'main',
    ...(company ? { company } : {}),
  },
  mrr_cents: mrr * 100,
  paying_since: since,
  plan,
  seats,
  status: 'paying',
});

/** The mockup's top customers (`REV.top`) with invented Stripe ids; three are linked to the CRM. */
function initialCustomers(): CustomerRow[] {
  return [
    customer('Pinecrest Games', 'Team', 'quarter', 150, 7500, '2026-09-22', COMPANIES.pinecrest),
    customer('Quillstack', 'Pilot', 'month', 30, 1800, '2026-10-08', COMPANIES.quillstack),
    customer('Fernhill Studio', 'Team', 'month', 30, 1800, '2026-10-01', COMPANIES.fernhill),
    customer('Quarry Labs', 'Team', 'year', 36, 1800, '2026-10-02'),
    customer('Northwind Logistics', 'Pilot', 'month', 24, 1440, '2026-09-28'),
    customer('Sable Analytics', 'Team', 'month', 14, 840, '2026-06-03'),
    customer('Lumen Labs', 'Team', 'year', 12, 600, '2026-10-17'),
    customer('Brightwave Data', 'Team', 'month', 8, 480, '2026-10-14'),
  ];
}

const segmentRow = (name: string, filter: SegmentFilter, mine = true, n = 1): Segment => ({
  created_at: '2026-10-10T09:00:00Z',
  filter,
  id: `00000000-0000-7000-8000-0000000009${String(n).padStart(2, '0')}`,
  mine,
  name,
  updated_at: '2026-10-10T09:00:00Z',
  version: 1,
});

function initialSegments(): Segment[] {
  return [
    segmentRow('Team annual', { plan: 'Team', interval: 'year' }, true, 1),
    segmentRow('Unmapped customers', { mapped: false }, false, 2),
  ];
}

/** The server's filter: the saved segment's filters apply where the query sets none. */
function customerMatches(row: CustomerRow, filter: SegmentFilter): boolean {
  const mrr = row.mrr_cents;
  return (
    (filter.plan == null || row.plan === filter.plan) &&
    (filter.interval == null || row.billing_interval === filter.interval) &&
    (filter.seats_min == null || row.seats >= filter.seats_min) &&
    (filter.seats_max == null || row.seats <= filter.seats_max) &&
    (filter.mrr_min == null || mrr >= filter.mrr_min) &&
    (filter.mrr_max == null || mrr <= filter.mrr_max) &&
    (filter.cohort == null || row.cohort === filter.cohort) &&
    (filter.mapped == null || (row.customer.company != null) === filter.mapped)
  );
}

function segmentOf(request: Request): SegmentFilter | undefined | 'unknown' {
  const id = new URL(request.url).searchParams.get('segment');
  if (id === null) return undefined;
  return mockRevenue.segments.find((x) => x.id === id)?.filter ?? 'unknown';
}

function customerList(request: Request): Response {
  const q = new URL(request.url).searchParams;
  const segment = segmentOf(request);
  if (segment === 'unknown') return problem(404, 'not_found', 'Segment not found');
  const plan = q.get('plan');
  const search = (q.get('q') ?? '').toLowerCase();
  const rows = mockRevenue.customers
    .filter((r) => customerMatches(r, segment ?? {}))
    .filter((r) => (plan ? r.plan === plan : true))
    .filter((r) => (search ? r.customer.name.toLowerCase().includes(search) : true));
  const paid = rows.reduce((sum, r) => sum + r.seats, 0);
  const free = rows.length > 0 ? 6 : 0;
  // The cursor is the offset of the next page, as an opaque string.
  const size = mockRevenue.customerPageSize ?? rows.length;
  const from = Number(q.get('cursor') ?? '0');
  const items = rows.slice(from, from + size);
  const next = from + size < rows.length ? String(from + size) : null;
  return HttpResponse.json({
    source: echoSource(request),
    currency: 'usd',
    total: rows.length,
    items,
    seats: {
      total: paid + free,
      paid,
      free,
      unlimited_customers: 0,
      average_paid_per_customer: rows.length > 0 ? paid / rows.length : 0,
    },
    next_cursor: next,
  });
}

function subscriptionOf(row: CustomerRow): SubscriptionRow {
  const slug = row.customer.customer_id.slice('cus_DT7c'.length);
  return {
    subscription_id: `sub_DT7c${slug}`,
    status: 'active',
    mrr_cents: row.mrr_cents,
    seats: row.seats,
    paid_seats: row.seats,
    free_seats: 0,
    items: [
      {
        product: row.plan ?? 'Team',
        interval: row.billing_interval ?? 'month',
        quantity: row.seats,
        unit_amount_cents: Math.round(row.mrr_cents / Math.max(row.seats, 1)),
        kind: 'seat',
      },
    ],
  };
}

function customerDetail(row: CustomerRow): CustomerDetail {
  const company = row.customer.company;
  const movements = mockRevenue.activities.filter(
    (m) => m.customer.customer_id === row.customer.customer_id,
  );
  return {
    customer: row,
    link: {
      customer_id: row.customer.customer_id,
      source: row.customer.source,
      account_ref: company ? `app:acct_DT7c${company.key.toLowerCase()}` : null,
      account_method: company ? 'product_trait' : null,
      company: company ?? null,
      company_method: company ? 'account_company' : null,
      valid_from: '2026-10-01T09:00:00Z',
    },
    mrr_history: [
      {
        period: '2026-09-01',
        mrr_cents: Math.round(row.mrr_cents * 0.8),
        arr_cents: Math.round(row.mrr_cents * 9.6),
      },
      { period: '2026-10-01', mrr_cents: row.mrr_cents, arr_cents: row.mrr_cents * 12 },
    ],
    subscriptions: [subscriptionOf(row)],
    movements,
    invoices: [
      {
        invoice_id: `in_DT7c${row.customer.customer_id.slice(8)}`,
        date: '2026-10-01',
        status: 'paid',
        amount_paid_cents: row.mrr_cents,
        currency: 'usd',
      },
    ],
    payments: [
      {
        at: '2026-10-01T09:02:00Z',
        description: 'Payment',
        amount_cents: row.mrr_cents,
        currency: 'usd',
      },
    ],
    refunds: [],
  };
}

export const mockRevenue: MockRevenue = {
  status: initialStatus(),
  summary: initialSummary(),
  mrr: initialMrr(),
  movements: initialMovements(),
  largest: largestMovements(),
  activities: everything(),
  cashflow: initialCashflow(),
  cohorts: initialCohorts(),
  churn: initialChurn(),
  metered: initialMetered(),
  customers: initialCustomers(),
  segments: initialSegments(),
  reads: [],
  failing: [],
  customerPageSize: undefined,
  anyone: false,
  importsFirst: false,
};

export function resetMockRevenue(): void {
  mockRevenue.status = initialStatus();
  mockRevenue.summary = initialSummary();
  mockRevenue.mrr = initialMrr();
  mockRevenue.movements = initialMovements();
  mockRevenue.largest = largestMovements();
  mockRevenue.activities = everything();
  mockRevenue.cashflow = initialCashflow();
  mockRevenue.cohorts = initialCohorts();
  mockRevenue.churn = initialChurn();
  mockRevenue.metered = initialMetered();
  mockRevenue.customers = initialCustomers();
  mockRevenue.segments = initialSegments();
  mockRevenue.reads = [];
  mockRevenue.failing = [];
  mockRevenue.customerPageSize = undefined;
  mockRevenue.anyone = false;
  mockRevenue.importsFirst = false;
  resetMockSettings();
}

const echoSource = (request: Request): string =>
  new URL(request.url).searchParams.get('source') ?? 'all';

function recorded(request: Request): Response | undefined {
  const url = new URL(request.url);
  mockRevenue.reads.push({ path: url.pathname, search: url.searchParams });
  if (mockRevenue.failing.includes(url.pathname))
    return problem(500, 'internal', 'Something went wrong');
  return revenueUser();
}

/** The movements the query asks for (`kind`, `customer`, `limit`), as the server filters them. */
function filtered(rows: readonly MovementRow[], request: Request): MovementRow[] {
  const q = new URL(request.url).searchParams;
  const kind = q.get('kind');
  const customer = q.get('customer');
  const limit = Number(q.get('limit') ?? rows.length);
  const segment = q.get('segment');
  const allowed = segment ? mockRevenue.segments.find((x) => x.id === segment)?.filter : undefined;
  const names = allowed
    ? new Set(
        mockRevenue.customers
          .filter((c) => customerMatches(c, allowed))
          .map((c) => c.customer.customer_id),
      )
    : undefined;
  return rows
    .filter((r) => (names ? names.has(r.customer.customer_id) : true))
    .filter((r) => (kind ? r.kind === kind : true))
    .filter((r) => (customer ? r.customer.customer_id === customer : true))
    .slice(0, limit);
}

function movementList(rows: MovementRow[], request: Request): MovementList {
  return {
    source: echoSource(request),
    currency: 'usd',
    from: '2026-10-01',
    to: '2026-10-20',
    total: rows.length,
    items: rows,
  };
}

export function revenueUser(): Response | undefined {
  const auth = authenticate();
  if (auth instanceof Response) return auth;
  return mockRevenue.anyone || auth.user.dataClasses.includes('revenue')
    ? undefined
    : problem(403, 'forbidden', 'This request was refused', { reason: 'data_class_required' });
}

export const revenueHandlers: HttpHandler[] = [
  http.get('/api/v1/revenue/status', () => revenueUser() ?? HttpResponse.json(mockRevenue.status)),
  http.get(
    '/api/v1/revenue/summary',
    ({ request }) =>
      recorded(request) ??
      HttpResponse.json({ ...mockRevenue.summary, source: echoSource(request) }),
  ),
  http.get(
    '/api/v1/revenue/mrr',
    ({ request }) =>
      recorded(request) ?? HttpResponse.json({ ...mockRevenue.mrr, source: echoSource(request) }),
  ),
  http.get(
    '/api/v1/revenue/movements',
    ({ request }) =>
      recorded(request) ??
      HttpResponse.json({ ...mockRevenue.movements, source: echoSource(request) }),
  ),
  http.get(
    '/api/v1/revenue/movements/largest',
    ({ request }) =>
      recorded(request) ??
      HttpResponse.json(movementList(filtered(mockRevenue.largest, request), request)),
  ),
  http.get(
    '/api/v1/revenue/movements/activities',
    ({ request }) =>
      recorded(request) ??
      HttpResponse.json(movementList(filtered(mockRevenue.activities, request), request)),
  ),
  http.get(
    '/api/v1/revenue/cashflow',
    ({ request }) =>
      recorded(request) ??
      HttpResponse.json({ ...mockRevenue.cashflow, source: echoSource(request) }),
  ),
  http.get(
    '/api/v1/revenue/cohorts',
    ({ request }) =>
      recorded(request) ??
      HttpResponse.json({
        ...mockRevenue.cohorts,
        source: echoSource(request),
        mode: new URL(request.url).searchParams.get('mode') ?? mockRevenue.cohorts.mode,
      }),
  ),
  http.get(
    '/api/v1/revenue/churn',
    ({ request }) =>
      recorded(request) ?? HttpResponse.json({ ...mockRevenue.churn, source: echoSource(request) }),
  ),
  http.get(
    '/api/v1/revenue/metered',
    ({ request }) =>
      recorded(request) ??
      HttpResponse.json({ ...mockRevenue.metered, source: echoSource(request) }),
  ),
  http.get(
    '/api/v1/revenue/customers',
    ({ request }) => recorded(request) ?? customerList(request),
  ),
  http.get<{ source: string; customer_id: string }>(
    '/api/v1/revenue/customers/:source/:customer_id',
    ({ request, params }) => {
      const denied = recorded(request);
      if (denied) return denied;
      const row = mockRevenue.customers.find(
        (c) => c.customer.source === params.source && c.customer.customer_id === params.customer_id,
      );
      return row
        ? HttpResponse.json(customerDetail(row))
        : problem(404, 'not_found', 'Customer not found');
    },
  ),
  http.get('/api/v1/revenue/segments', ({ request }) => {
    const denied = recorded(request);
    if (denied) return denied;
    return HttpResponse.json({
      items: [...mockRevenue.segments].sort((a, b) => a.name.localeCompare(b.name)),
    });
  }),
  http.post('/api/v1/revenue/segments', async ({ request }) => {
    const denied = recorded(request);
    if (denied) return denied;
    const body = (await request.json()) as { name: string; filter?: SegmentFilter };
    if (body.name.trim() === '' || body.name.length > 100)
      return problem(422, 'invalid_body', 'The name takes 1 to 100 characters');
    const row = segmentRow(body.name, body.filter ?? {}, true, mockRevenue.segments.length + 10);
    mockRevenue.segments.push(row);
    return HttpResponse.json(row, { status: 201, headers: { ETag: '"1"' } });
  }),
  http.patch<{ id: string }>('/api/v1/revenue/segments/:id', async ({ request, params }) => {
    const denied = recorded(request);
    if (denied) return denied;
    const row = mockRevenue.segments.find((x) => x.id === params.id);
    if (!row) return problem(404, 'not_found', 'Segment not found');
    const body = (await request.json()) as { name?: string; filter?: SegmentFilter };
    if (body.name !== undefined) row.name = body.name;
    if (body.filter !== undefined) row.filter = body.filter;
    row.version += 1;
    return HttpResponse.json(row, { headers: { ETag: `"${String(row.version)}"` } });
  }),
  http.delete<{ id: string }>('/api/v1/revenue/segments/:id', ({ request, params }) => {
    const denied = recorded(request);
    if (denied) return denied;
    const at = mockRevenue.segments.findIndex((x) => x.id === params.id);
    if (at < 0) return problem(404, 'not_found', 'Segment not found');
    mockRevenue.segments.splice(at, 1);
    return new HttpResponse(null, { status: 204 });
  }),
];
