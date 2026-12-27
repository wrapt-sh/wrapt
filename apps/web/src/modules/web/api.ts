import { newIdempotencyKey, toApiError, unwrap } from '@wrapt/api-client/query';
import { guardedMutationFn, type HttpMethod, type PlatformPath } from '@/shell/sdk';
import {
  invalidateWeb,
  invalidateWebCrm,
  invalidateWebGoals,
  invalidateWebVirtualEvents,
} from './invalidation';
import { auxQueryOptions, moduleRequest } from './project-scope';
import type {
  Annotation,
  CompanyDetail,
  CompanyVisits,
  CreateGoal,
  EventsTab,
  Live,
  Overview,
  CreateVirtualEvent,
  Goal,
  UpdateGoal,
  UpdateVirtualEvent,
  VirtualEvent,
  VisitorView,
  WebProperty,
} from './types';
import { nameFromDomain } from './format';
import { overviewQuery as overviewParams, type ReportState } from './report';

/*
 * The data layer of the Web screens (DT5a A9/A10). Reads are auxiliary queries (the platform's
 * entity ledger is for prefixed entities; goals and virtual events are keyed by slug within a
 * property). Writes are plain functions: a guarded request, the result unwrapped, the web queries
 * invalidated even when it fails (a 412 or 409 then shows fresh data).
 */

export const propertiesQuery = () =>
  auxQueryOptions<{ items: WebProperty[] }>({
    module: 'web',
    name: 'properties',
    params: {},
    fetch: (signal) =>
      moduleRequest<{ items: WebProperty[] }>('GET', '/api/v1/web/properties', { signal }),
  });

export const goalsQuery = (property: string) =>
  auxQueryOptions<{ items: Goal[] }>({
    module: 'web',
    name: 'goals',
    params: { property },
    fetch: (signal) =>
      moduleRequest<{ items: Goal[] }>('GET', '/api/v1/web/properties/{property}/goals', {
        pathParams: { property },
        signal,
      }),
  });

export const virtualEventsQuery = (property: string) =>
  auxQueryOptions<{ items: VirtualEvent[] }>({
    module: 'web',
    name: 'virtual-events',
    params: { property },
    fetch: (signal) =>
      moduleRequest<{ items: VirtualEvent[] }>(
        'GET',
        '/api/v1/web/properties/{property}/virtual-events',
        { pathParams: { property }, signal },
      ),
  });

/**
 * The Overview of a property (DT5b B5). The range, the comparison and the filters are part of the
 * key, so a change refetches every panel; `filter` goes out once per item.
 */
export const overviewQuery = (property: string, state: ReportState) =>
  auxQueryOptions<Overview>({
    module: 'web',
    name: 'overview',
    params: { property, state },
    fetch: (signal) =>
      moduleRequest<Overview>('GET', '/api/v1/web/properties/{property}/overview', {
        pathParams: { property },
        // `filter` repeats: the generated client sends an array as one item per entry.
        query: overviewParams(state) as unknown as Record<string, string | undefined>,
        signal,
      }),
  });

/**
 * The product annotations of a namespace in the report's days (C3/WK, DT6b W): the markers of the
 * Overview chart. Read-only here; people add and archive annotations in Product analytics.
 */
export const annotationsQuery = (namespace: string, from: string, to: string) =>
  auxQueryOptions<{ items: Annotation[] }>({
    module: 'web',
    name: 'annotations',
    params: { namespace, from, to },
    fetch: (signal) =>
      moduleRequest<{ items: Annotation[] }>('GET', '/api/v1/analytics/annotations', {
        signal,
        query: { namespace, from, to, limit: 200 },
      }),
  });

/** "On the site now" (B2): polled every 10 s, and not while the tab is hidden. */
export const LIVE_REFRESH_MS = 10_000;
export const liveQuery = (property: string) => ({
  ...auxQueryOptions<Live>({
    module: 'web',
    name: 'live',
    params: { property },
    fetch: (signal) =>
      moduleRequest<Live>('GET', '/api/v1/web/properties/{property}/live', {
        pathParams: { property },
        signal,
      }),
  }),
  refetchInterval: LIVE_REFRESH_MS,
  refetchIntervalInBackground: false,
});

/** The Events tab (B3): seen and virtual events merged by the server, and the goals with their metrics. */
export const eventsTabQuery = (property: string) =>
  auxQueryOptions<EventsTab>({
    module: 'web',
    name: 'events-tab',
    params: { property },
    fetch: (signal) =>
      moduleRequest<EventsTab>('GET', '/api/v1/web/properties/{property}/events', {
        pathParams: { property },
        signal,
      }),
  });

export { invalidateWeb };

/** `"<version>"`: the precondition the backend reads from `If-Match` (ADR-0004). */
export const ifMatch = (version: number): string => `"${String(version)}"`;

interface Send {
  pathParams: Record<string, string>;
  body?: unknown;
  version?: number;
  /** The refresh of the key families this write reaches (`web/invalidation.ts`). */
  refresh: () => Promise<void>;
}

export async function command<T>(method: HttpMethod, path: PlatformPath, o: Send): Promise<T> {
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<T>(method, path, {
        pathParams: o.pathParams,
        ...(o.body === undefined ? {} : { body: o.body }),
        ...(o.version === undefined ? {} : { ifMatch: ifMatch(o.version) }),
        idempotencyKey: newIdempotencyKey(),
      }),
    )(undefined);
    return unwrap(result);
  } finally {
    await o.refresh();
  }
}

const VE = '/api/v1/web/properties/{property}/virtual-events' as const;
const GOALS = '/api/v1/web/properties/{property}/goals' as const;

export const createVirtualEvent = (property: string, body: CreateVirtualEvent) =>
  command<VirtualEvent>('POST', VE, {
    pathParams: { property },
    body,
    refresh: invalidateWebVirtualEvents,
  });

export const updateVirtualEvent = (
  property: string,
  slug: string,
  version: number,
  body: UpdateVirtualEvent,
) =>
  command<VirtualEvent>('PATCH', `${VE}/{slug}`, {
    pathParams: { property, slug },
    body,
    version,
    refresh: invalidateWebVirtualEvents,
  });

export const archiveVirtualEvent = (property: string, slug: string, version: number) =>
  command<VirtualEvent>('POST', `${VE}/{slug}:archive`, {
    pathParams: { property, slug },
    version,
    refresh: invalidateWebVirtualEvents,
  });

export const createGoal = (property: string, body: CreateGoal) =>
  command<Goal>('POST', GOALS, {
    pathParams: { property },
    body,
    refresh: invalidateWebGoals,
  });

export const updateGoal = (property: string, slug: string, version: number, body: UpdateGoal) =>
  command<Goal>('PATCH', `${GOALS}/{slug}`, {
    pathParams: { property, slug },
    body,
    version,
    refresh: invalidateWebGoals,
  });

export const archiveGoal = (property: string, slug: string, version: number) =>
  command<Goal>('POST', `${GOALS}/{slug}:archive`, {
    pathParams: { property, slug },
    version,
    refresh: invalidateWebGoals,
  });

/**
 * The Companies tab and its drawer (DT5c D12, D13): always the last 7 days, like the mockup. The
 * server drops the CRM companies the viewer cannot read and only counts them.
 */
export interface CompanyFilters {
  identified?: 'identified' | 'account' | undefined;
  crm?: 'in' | 'out' | undefined;
}
const COMPANY_RANGE = '7d';

export const companiesQuery = (property: string, filters: CompanyFilters = {}) =>
  auxQueryOptions<CompanyVisits>({
    module: 'web',
    name: 'companies',
    params: { property, identified: filters.identified ?? null, crm: filters.crm ?? null },
    fetch: (signal) =>
      moduleRequest<CompanyVisits>('GET', '/api/v1/web/properties/{property}/companies', {
        pathParams: { property },
        query: {
          range: COMPANY_RANGE,
          ...(filters.identified ? { identified_by: filters.identified } : {}),
          ...(filters.crm ? { crm: filters.crm } : {}),
        },
        signal,
      }),
  });

/** One company by CRM key or domain; a CRM company the viewer cannot read is a 404. */
export const companyQuery = (property: string, company: string) =>
  auxQueryOptions<CompanyDetail>({
    module: 'web',
    name: 'company',
    params: { property, company },
    fetch: (signal) =>
      moduleRequest<CompanyDetail>('GET', '/api/v1/web/properties/{property}/companies/{company}', {
        pathParams: { property, company },
        query: { range: COMPANY_RANGE },
        signal,
      }),
  });

/** A person's journey; needs `dc:analytics.pii` (else 403 `pii_required`). */
export const visitorQuery = (property: string, personId: string) =>
  auxQueryOptions<VisitorView>({
    module: 'web',
    name: 'visitor',
    params: { property, personId },
    fetch: (signal) =>
      moduleRequest<VisitorView>('GET', '/api/v1/web/properties/{property}/visitors/{person_id}', {
        pathParams: { property, person_id: personId },
        signal,
      }),
  });

/** What the CRM answered to "Add to CRM": the new company, or the one that already holds the domain. */
export type AddedToCrm =
  { kind: 'created'; key: string; name: string; stage: string } | { kind: 'existing'; key: string };

/**
 * "Add to CRM" (D13, the mockup's `add-company`): `POST /api/v1/companies` with the name made from
 * the domain, the website, source "Web analytics" and a deal in Inbound. A `409` carries the key of
 * the company that already holds the domain (`existing`), answered as that company.
 */
export async function addToCrm(domain: string): Promise<AddedToCrm> {
  const name = nameFromDomain(domain);
  try {
    const result = await guardedMutationFn(() =>
      moduleRequest<{ key: string; name: string; deal?: { stage_name?: string } | null }>(
        'POST',
        '/api/v1/companies',
        {
          body: { name, website: domain, source: 'Web analytics', deal: { stage: 'inbound' } },
          idempotencyKey: newIdempotencyKey(),
        },
      ),
    )(undefined);
    const company = unwrap(result);
    return {
      kind: 'created',
      key: company.key,
      name: company.name,
      stage: company.deal?.stage_name ?? 'Inbound',
    };
  } catch (error) {
    const existing = (toApiError(error).problem as { existing?: unknown } | undefined)?.existing;
    if (typeof existing === 'string') return { kind: 'existing', key: existing };
    throw error;
  } finally {
    await invalidateWebCrm();
  }
}
