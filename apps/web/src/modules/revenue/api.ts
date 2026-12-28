import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { guardedMutationFn, invalidateQueries, type PlatformPath } from '@/shell/sdk';
import { auxQueryOptions, moduleRequest } from './project-scope';
import type {
  AcceptSuggestion,
  BackfillSource,
  CashflowReport,
  ChurnReport,
  CohortMatrix,
  CreateExclusion,
  CreateMrrOverride,
  CreatePriceOverride,
  CreateSegment,
  CustomerDetail,
  CustomerList,
  Exclusion,
  ExclusionList,
  LinkCustomer,
  LinkResult,
  MeteredReport,
  Methodology,
  MethodologyChange,
  MovementList,
  MovementSeries,
  MrrOverride,
  MrrOverrideList,
  MrrSeries,
  PriceOverride,
  PriceOverrideList,
  RecordMethodologyChange,
  ReplaySource,
  RevenueStatus,
  RevenueSummary,
  Segment,
  SegmentList,
  SegmentPatch,
  SeatSettings,
  SeatSettingsPatch,
  SourceList,
  StripeCatalog,
  RevenueSourceSummary,
  UnmappedList,
} from './types';

/*
 * The data layer of the Revenue screens (DT7c-b S1). Reads are auxiliary queries keyed by the
 * module (the platform's entity ledger is for prefixed entities; Revenue has none, D21). Every
 * report read takes the page's source (`all` or a source key); the period is the server's default
 * (the month to the day the published data runs through) until the frame gets a period control.
 */

/** Refetch the status every minute so the badge notices a build that went stale. */
export const STATUS_REFRESH_MS = 60_000;

export const statusQuery = () => ({
  ...auxQueryOptions<RevenueStatus>({
    module: 'revenue',
    name: 'status',
    params: {},
    fetch: (signal) => moduleRequest<RevenueStatus>('GET', '/api/v1/revenue/status', { signal }),
  }),
  refetchInterval: STATUS_REFRESH_MS,
  refetchIntervalInBackground: false,
});

/**
 * Whether the project has a Stripe account, for everybody who can open Revenue: the status is
 * only for people who may see the numbers.
 */
export const connectedQuery = () => ({
  ...auxQueryOptions<StripeCatalog>({
    module: 'revenue',
    name: 'connected',
    params: {},
    fetch: (signal) => moduleRequest<StripeCatalog>('GET', '/api/v1/revenue/catalog', { signal }),
  }),
  retry: false,
});

/**
 * Reloads every revenue read except the status when the published build changes, so the figures
 * follow the "refreshed" time and the checks badge (the status polls; the reports do not).
 */
export const refreshReports = () =>
  invalidateQueries({
    predicate: (q) =>
      q.queryKey[0] === 'revenue' && q.queryKey[1] === 'aux' && q.queryKey[2] !== 'status',
  });

/** The reads below send `source` and nothing else: the server defaults the period. */
const report = <T>(
  name: string,
  path: PlatformPath,
  source: string,
  extra: Record<string, string> = {},
) =>
  auxQueryOptions<T>({
    module: 'revenue',
    name,
    params: { source, ...extra },
    fetch: (signal) => moduleRequest<T>('GET', path, { signal, query: { source, ...extra } }),
  });

/** The Overview: tiles, MRR and movement series, top wins, cash and the non-Stripe share. */
export const summaryQuery = (source: string) =>
  report<RevenueSummary>('summary', '/api/v1/revenue/summary', source);

/** MRR per month. */
export const mrrQuery = (source: string) => report<MrrSeries>('mrr', '/api/v1/revenue/mrr', source);

/** Movements per month by type, with the net. */
export const movementsQuery = (source: string) =>
  report<MovementSeries>('movements', '/api/v1/revenue/movements', source);

/** The largest movements of the period, of the applied saved segment when there is one. */
export const largestQuery = (source: string, segment?: string) =>
  report<MovementList>('largest', '/api/v1/revenue/movements/largest', source, {
    ...(segment ? { segment } : {}),
  });

/** Every underlying movement of one customer (the activities drill-down). */
export const activitiesQuery = (source: string, customer: string, segment?: string) =>
  report<MovementList>('activities', '/api/v1/revenue/movements/activities', source, {
    customer,
    ...(segment ? { segment } : {}),
  });

/** Cash flow: five windows, the daily split and the prepayments. */
export const cashflowQuery = (source: string) =>
  report<CashflowReport>('cashflow', '/api/v1/revenue/cashflow', source);

/** Retention by first-payment cohort: monthly, both modes in every cell (the toggle is local). */
export const cohortsQuery = (source: string) =>
  report<CohortMatrix>('cohorts', '/api/v1/revenue/cohorts', source, { period: 'month' });

/** Churn per month, with the churned and reactivated customers. */
export const churnQuery = (source: string) =>
  report<ChurnReport>('churn', '/api/v1/revenue/churn', source);

/** Metered revenue per day and plan, paid and open. */
export const meteredQuery = (source: string) =>
  report<MeteredReport>('metered', '/api/v1/revenue/metered', source);

/** The filters of the customer list: the URL's `q`, `plan` and `segment`, all optional. */
export interface CustomerFilters {
  q?: string | undefined;
  plan?: string | undefined;
  segment?: string | undefined;
}

/** One page of customers by MRR (`cursor` is the previous page's `next_cursor`), with the seats summary of everything the filters match. */
export const customersQuery = (source: string, filters: CustomerFilters = {}, cursor?: string) =>
  report<CustomerList>('customers', '/api/v1/revenue/customers', source, {
    limit: '500',
    ...(filters.q ? { q: filters.q } : {}),
    ...(filters.plan ? { plan: filters.plan } : {}),
    ...(filters.segment ? { segment: filters.segment } : {}),
    ...(cursor ? { cursor } : {}),
  });

/** One customer: MRR, plan, link, history, subscriptions and money (the drawer). */
export const customerQuery = (source: string, customer: string) =>
  auxQueryOptions<CustomerDetail>({
    module: 'revenue',
    name: 'customer',
    params: { source, customer },
    fetch: (signal) =>
      moduleRequest<CustomerDetail>('GET', '/api/v1/revenue/customers/{source}/{customer_id}', {
        signal,
        pathParams: { source, customer_id: customer },
      }),
  });

/** The saved segments. */
export const segmentsQuery = () =>
  auxQueryOptions<SegmentList>({
    module: 'revenue',
    name: 'segments',
    params: {},
    fetch: (signal) => moduleRequest<SegmentList>('GET', '/api/v1/revenue/segments', { signal }),
  });

const refreshSegments = () =>
  invalidateQueries({ queryKey: segmentsQuery().queryKey, exact: true });

/** Saves a segment owned by the caller. */
export const createSegment = (body: CreateSegment, key = newIdempotencyKey()) =>
  guardedMutationFn(async () => {
    try {
      return unwrap(
        await moduleRequest<Segment>('POST', '/api/v1/revenue/segments', {
          body,
          idempotencyKey: key,
        }),
      );
    } finally {
      await refreshSegments();
    }
  })(undefined);

/** Renames a segment or replaces its filters (merge patch). */
export const patchSegment = (segment: Segment, body: SegmentPatch, key = newIdempotencyKey()) =>
  guardedMutationFn(async () => {
    try {
      return unwrap(
        await moduleRequest<Segment>('PATCH', '/api/v1/revenue/segments/{id}', {
          pathParams: { id: segment.id },
          body,
          ifMatch: `"${String(segment.version)}"`,
          idempotencyKey: key,
        }),
      );
    } finally {
      await refreshSegments();
    }
  })(undefined);

/** Deletes a segment (its creator or an admin). */
export const deleteSegment = (segment: Segment, key = newIdempotencyKey()) =>
  guardedMutationFn(async () => {
    try {
      unwrap(
        await moduleRequest<undefined>('DELETE', '/api/v1/revenue/segments/{id}', {
          pathParams: { id: segment.id },
          ifMatch: `"${String(segment.version)}"`,
          idempotencyKey: key,
        }),
      );
    } finally {
      await refreshSegments();
    }
  })(undefined);

/*
 * The settings pages (DT7c-b S4). The lists are auxiliary reads; every write refreshes the list
 * it changes (also when it fails, so a conflict shows what the server holds now).
 */

/** The connected sources with their status fields (revenue admins). */
export const sourcesQuery = () =>
  auxQueryOptions<SourceList>({
    module: 'revenue',
    name: 'sources',
    params: {},
    fetch: (signal) => moduleRequest<SourceList>('GET', '/api/v1/revenue/sources', { signal }),
  });

/** The dbt variables, the critical tests and the recorded changes. */
export const methodologyQuery = () =>
  auxQueryOptions<Methodology>({
    module: 'revenue',
    name: 'methodology',
    params: {},
    fetch: (signal) => moduleRequest<Methodology>('GET', '/api/v1/revenue/methodology', { signal }),
  });

export const priceOverridesQuery = () =>
  auxQueryOptions<PriceOverrideList>({
    module: 'revenue',
    name: 'price-overrides',
    params: {},
    fetch: (signal) =>
      moduleRequest<PriceOverrideList>('GET', '/api/v1/revenue/price-overrides', { signal }),
  });

export const mrrOverridesQuery = () =>
  auxQueryOptions<MrrOverrideList>({
    module: 'revenue',
    name: 'mrr-overrides',
    params: {},
    fetch: (signal) =>
      moduleRequest<MrrOverrideList>('GET', '/api/v1/revenue/mrr-overrides', { signal }),
  });

export const exclusionsQuery = () =>
  auxQueryOptions<ExclusionList>({
    module: 'revenue',
    name: 'exclusions',
    params: {},
    fetch: (signal) =>
      moduleRequest<ExclusionList>('GET', '/api/v1/revenue/exclusions', { signal }),
  });

/** The seat settings of one source; the `version` is the `If-Match` of a change. */
export const seatSettingsQuery = (source: string) =>
  auxQueryOptions<SeatSettings>({
    module: 'revenue',
    name: 'seat-settings',
    params: { source },
    fetch: (signal) =>
      moduleRequest<SeatSettings>('GET', '/api/v1/revenue/seat-settings/{source}', {
        signal,
        pathParams: { source },
      }),
  });

/** Customers without an account or a company, largest MRR first, with their open candidates. */
export const unmappedQuery = () =>
  auxQueryOptions<UnmappedList>({
    module: 'revenue',
    name: 'unmapped',
    params: {},
    fetch: (signal) =>
      moduleRequest<UnmappedList>('GET', '/api/v1/revenue/mapping/unmapped', { signal }),
  });

type Refresh = { queryKey: readonly unknown[] };

/** One write: unwrap the result, refresh the lists it touched (also when it fails). */
const write = <R>(
  send: () => ReturnType<typeof moduleRequest<R>>,
  refresh: readonly Refresh[],
): Promise<R> =>
  guardedMutationFn(async () => {
    try {
      return unwrap(await send());
    } finally {
      await Promise.all(
        refresh.map((query) => invalidateQueries({ queryKey: query.queryKey, exact: true })),
      );
    }
  })(undefined);

const sourceRefresh = () => [sourcesQuery(), statusQuery()];

export type SourceCommand = 'pause' | 'resume' | 'pull' | 'backfill' | 'replay';

const SOURCE_PATH = {
  pause: '/api/v1/revenue/sources/{key}:pause',
  resume: '/api/v1/revenue/sources/{key}:resume',
  pull: '/api/v1/revenue/sources/{key}:pull',
  backfill: '/api/v1/revenue/sources/{key}:backfill',
  replay: '/api/v1/revenue/sources/{key}:replay',
} as const satisfies Record<SourceCommand, PlatformPath>;

/** Pause, resume, pull now, backfill or replay a source; the body is the command's own. */
export const sourceCommand = (
  command: SourceCommand,
  source: string,
  body?: BackfillSource | ReplaySource | { reason?: string },
  key = newIdempotencyKey(),
): Promise<RevenueSourceSummary> =>
  write(
    () =>
      moduleRequest<RevenueSourceSummary>('POST', SOURCE_PATH[command], {
        pathParams: { key: source },
        ...(command === 'resume' || command === 'pull' ? {} : { body: body ?? {} }),
        idempotencyKey: key,
      }),
    sourceRefresh(),
  );

/** Records a methodology change (a note) and raises `revenue.methodology.changed`. */
export const recordMethodologyChange = (body: RecordMethodologyChange, key = newIdempotencyKey()) =>
  write(
    () =>
      moduleRequest<MethodologyChange>('POST', '/api/v1/revenue/methodology/changes', {
        body,
        idempotencyKey: key,
      }),
    [methodologyQuery()],
  );

export const createPriceOverride = (body: CreatePriceOverride, key = newIdempotencyKey()) =>
  write(
    () =>
      moduleRequest<PriceOverride>('POST', '/api/v1/revenue/price-overrides', {
        body,
        idempotencyKey: key,
      }),
    [priceOverridesQuery()],
  );

export const deletePriceOverride = (row: PriceOverride, key = newIdempotencyKey()) =>
  write(
    () =>
      moduleRequest<undefined>('DELETE', '/api/v1/revenue/price-overrides/{id}', {
        pathParams: { id: row.id },
        ifMatch: `"${String(row.version)}"`,
        idempotencyKey: key,
      }),
    [priceOverridesQuery()],
  );

export const createMrrOverride = (body: CreateMrrOverride, key = newIdempotencyKey()) =>
  write(
    () =>
      moduleRequest<MrrOverride>('POST', '/api/v1/revenue/mrr-overrides', {
        body,
        idempotencyKey: key,
      }),
    [mrrOverridesQuery()],
  );

export const deleteMrrOverride = (row: MrrOverride, key = newIdempotencyKey()) =>
  write(
    () =>
      moduleRequest<undefined>('DELETE', '/api/v1/revenue/mrr-overrides/{id}', {
        pathParams: { id: row.id },
        ifMatch: `"${String(row.version)}"`,
        idempotencyKey: key,
      }),
    [mrrOverridesQuery()],
  );

export const createExclusion = (body: CreateExclusion, key = newIdempotencyKey()) =>
  write(
    () =>
      moduleRequest<Exclusion>('POST', '/api/v1/revenue/exclusions', {
        body,
        idempotencyKey: key,
      }),
    [exclusionsQuery()],
  );

export const deleteExclusion = (row: Exclusion, key = newIdempotencyKey()) =>
  write(
    () =>
      moduleRequest<undefined>('DELETE', '/api/v1/revenue/exclusions/{id}', {
        pathParams: { id: row.id },
        ifMatch: `"${String(row.version)}"`,
        idempotencyKey: key,
      }),
    [exclusionsQuery()],
  );

/** Changes a source's seat settings (merge patch); `If-Match` is the version that was read. */
export const patchSeatSettings = (
  settings: SeatSettings,
  body: SeatSettingsPatch,
  key = newIdempotencyKey(),
) =>
  write(
    () =>
      moduleRequest<SeatSettings>('PATCH', '/api/v1/revenue/seat-settings/{source}', {
        pathParams: { source: settings.source },
        body,
        ifMatch: `"${String(settings.version)}"`,
        idempotencyKey: key,
      }),
    [seatSettingsQuery(settings.source)],
  );

/** The customer being mapped: its source and Stripe id (the path of every mapping command). */
export interface MappingTarget {
  source: string;
  customer_id: string;
}

const MAPPING_PATH = {
  acceptSuggestion: '/api/v1/revenue/customers/{source}/{customer_id}:acceptSuggestion',
  link: '/api/v1/revenue/customers/{source}/{customer_id}:link',
  unlink: '/api/v1/revenue/customers/{source}/{customer_id}:unlink',
} as const satisfies Record<string, PlatformPath>;

const mapping = (
  command: 'acceptSuggestion' | 'link' | 'unlink',
  target: MappingTarget,
  body: unknown,
  key: string,
) =>
  write(
    () =>
      moduleRequest<LinkResult>('POST', MAPPING_PATH[command], {
        pathParams: { source: target.source, customer_id: target.customer_id },
        ...(body === undefined ? {} : { body }),
        idempotencyKey: key,
      }),
    [unmappedQuery()],
  );

/** Applies an open suggestion of the queue as a manual link. */
export const acceptSuggestion = (
  target: MappingTarget,
  body: AcceptSuggestion,
  key = newIdempotencyKey(),
) => mapping('acceptSuggestion', target, body, key);

/** Sets the manual company (and/or account) of a customer. */
export const linkCustomer = (
  target: MappingTarget,
  body: LinkCustomer,
  key = newIdempotencyKey(),
) => mapping('link', target, body, key);

/** Removes the manual parts of a customer's link. */
export const unlinkCustomer = (target: MappingTarget, key = newIdempotencyKey()) =>
  mapping('unlink', target, undefined, key);

/** One company of the CRM search the manual link picks from. */
export interface CompanyHit {
  key: string;
  name: string;
}

/** The CRM's company search (the same `/companies?q=` the CRM screens use), names only. */
export const companySearchQuery = (text: string) =>
  auxQueryOptions<{ items: CompanyHit[] }>({
    module: 'revenue',
    name: 'company-search',
    params: { q: text },
    fetch: (signal) =>
      moduleRequest<{ items: CompanyHit[] }>('GET', '/api/v1/companies', {
        signal,
        query: { q: text, limit: 8 },
      }),
  });
