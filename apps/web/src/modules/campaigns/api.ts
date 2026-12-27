import { newIdempotencyKey, parseQueryKey, toApiError, unwrap } from '@wrapt/api-client/query';
import type { FetchResultLike } from '@wrapt/api-client/query';
import {
  auxQueryOptions,
  currentProjectSlug,
  entityQueryOptions,
  guardedMutationFn,
  invalidateQueries,
  listQueryOptions,
  moduleRequest,
  type HttpMethod,
  type PlatformPath,
} from '@/shell/sdk';
import type {
  AdAccount,
  AdAccountList,
  AdAccountPatch,
  AdConnectorList,
  AdImportRun,
  AdObject,
  AdObjectList,
  AdObjectPatch,
  AdObjectState,
  AdResync,
  AdUnattributedList,
  Alias,
  Campaign,
  CampaignImport,
  CampaignGroupedPage,
  CampaignPage,
  CampaignProblemExtras,
  CampaignPatch,
  ChangeCurrency,
  AccessInput,
  AttendeeImport,
  Calendar,
  CloseBody,
  CompanyCurrency,
  CorrectVerdictBody,
  CreateCampaign,
  CreatedTrackedLink,
  FeedbackToTask,
  Funnel,
  Experiment,
  Goal,
  Guard,
  Headline,
  ImportAttendees,
  Lead,
  LeadPage,
  LifecycleAction,
  LifecycleBodies,
  MapAnswer,
  Measurement,
  MoveStageBody,
  NewFeedback,
  NewPartner,
  NewPartnerLink,
  NewSpend,
  NewTask,
  Partner,
  PartnerDetail,
  PartnerFeedback,
  PartnerLinkResult,
  PartnerPage,
  PartnerPatch,
  Portfolio,
  QueryBody,
  NewLead,
  NewTrackedLink,
  Proposed,
  Readout,
  ReadoutWindow,
  RetractLead,
  SetExperiment,
  SetGoal,
  SpendEntry,
  SpendPatch,
  SpendSummary,
  TakeReadout,
  TaskIndexRow,
  TemplateEditable,
  TemplateInput,
  TemplatePatch,
  TrackedLink,
  UnmappedAnswer,
  UtmRequest,
  UtmResult,
  WaiveReadout,
  WindowKey,
} from './types';

/*
 * The data layer of the Campaigns screens (CM2 W1): the entity and list queries, the child reads
 * (templates, goals, links, spend, tasks, the UTM preview) and the writes. Writes are plain
 * functions in the CRM style (a guarded request, the result unwrapped, the affected reads
 * invalidated even when it fails, so a 409 shows fresh data). Every write goes through
 * `invalidateCampaign(key)` (plan R2): list, entity, child reads and the comment stream.
 *
 * The paths are in the generated client, but a path template is kept as a string (the writes share
 * one `send`), so a path is typed as a platform path with one cast.
 *
 * There is no per-campaign activity read in the API (CM1 has activity describers but no reader),
 * so the Activity tab shows the comment stream only.
 */

const path = (template: string): PlatformPath => template as PlatformPath;

/**
 * The `project` of the current project (ADR-0112): sent on the reads and creates that are scoped
 * to a project and put in their query keys, so cached data of another project is never shown
 * (M8). Empty while there is no current project.
 */
export const projectScope = (): { project?: string } => {
  const project = currentProjectSlug();
  return project === undefined ? {} : { project };
};

/**
 * The `params` of a query key with the current project in it (M8): unchanged without a project
 * (no params stay none), else the project's slug.
 */
const projectKey = (params: unknown, scope = projectScope()): unknown => {
  const { project } = scope;
  return project === undefined ? params : { params, project };
};

// ---- entity and list ---------------------------------------------------------------------

export const campaignQuery = (ref: string) =>
  entityQueryOptions<'campaigns', Campaign>({
    module: 'campaigns',
    ref,
    fetch: (signal) =>
      moduleRequest<Campaign>('GET', path('/api/v1/campaigns/{key}'), {
        pathParams: { key: ref },
        signal,
      }),
  });

export interface ListParams {
  /** The text DSL (`filtersToQuery`). */
  q?: string | undefined;
  /** A field of `SORT_FIELDS`, `-` for descending. */
  sort?: string | undefined;
  limit?: number | undefined;
  /** The `next_cursor` of the page before. */
  cursor?: string | undefined;
  include_total?: boolean | undefined;
}

const clean = (params: object): Record<string, string | number> =>
  Object.fromEntries(
    Object.entries(params).flatMap(([k, v]) =>
      v === undefined || v === ''
        ? []
        : [[k, typeof v === 'boolean' ? String(v) : (v as string | number)]],
    ),
  );

/** One page of the list; the screens page it over `next_cursor` (a new filter starts again). */
export const campaignListQuery = (params: ListParams = {}) => {
  const query = { ...params, ...projectScope() };
  return listQueryOptions<CampaignPage>({
    module: 'campaigns',
    collection: 'campaigns',
    params: query,
    fetch: (signal) =>
      moduleRequest<CampaignPage>('GET', path('/api/v1/campaigns'), {
        query: clean(query),
        signal,
      }),
  });
};

/**
 * One grouped page (`group_by` status or type) of the structured query. `GET /campaigns` refuses
 * `group`, so grouping always goes through `POST /campaigns:query` (CM1 A10). The body is the
 * query key's params, so a new filter is a new read.
 */
export const campaignGroupedQuery = (body: QueryBody) => {
  const scope = projectScope();
  return listQueryOptions<CampaignGroupedPage>({
    module: 'campaigns',
    collection: 'campaigns',
    params: { query: body, ...scope },
    fetch: (signal) =>
      moduleRequest<CampaignGroupedPage>('POST', path('/api/v1/campaigns:query'), {
        body,
        query: clean(scope),
        signal,
      }),
  });
};

// ---- child reads -------------------------------------------------------------------------

/** The auxiliary reads that belong to one campaign; their params are the campaign key. */
export const CAMPAIGN_CHILD_AUX = [
  'goals',
  'links',
  'spend',
  'tasks',
  'readouts',
  'partners',
  'measurement',
  'funnel',
  'leads',
  'aliases',
  'headline',
  'experiment',
  // The import summary (CM6d): spend by platform, reach, overlaps. Read on demand.
  'import',
] as const;

export const templatesQuery = () => {
  const scope = projectScope();
  return {
    ...auxQueryOptions<TemplateEditable[]>({
      module: 'campaigns',
      name: 'templates',
      params: projectKey(undefined, scope),
      fetch: (signal) =>
        moduleRequest<TemplateEditable[]>('GET', path('/api/v1/campaigns/templates'), {
          query: clean(scope),
          signal,
        }),
    }),
    staleTime: 300_000,
  };
};

export const goalsQuery = (key: string) =>
  auxQueryOptions<Goal[]>({
    module: 'campaigns',
    name: 'goals',
    params: key,
    fetch: (signal) =>
      moduleRequest<Goal[]>('GET', path('/api/v1/campaigns/{key}/goals'), {
        pathParams: { key },
        signal,
      }),
  });

export const linksQuery = (key: string) =>
  auxQueryOptions<TrackedLink[]>({
    module: 'campaigns',
    name: 'links',
    params: key,
    fetch: (signal) =>
      moduleRequest<TrackedLink[]>('GET', path('/api/v1/campaigns/{key}/links'), {
        pathParams: { key },
        signal,
      }),
  });

export const spendQuery = (key: string) =>
  auxQueryOptions<SpendSummary>({
    module: 'campaigns',
    name: 'spend',
    params: key,
    fetch: (signal) =>
      moduleRequest<SpendSummary>('GET', path('/api/v1/campaigns/{key}/spend'), {
        pathParams: { key },
        signal,
      }),
  });

export const tasksQuery = (key: string) =>
  auxQueryOptions<TaskIndexRow[]>({
    module: 'campaigns',
    name: 'tasks',
    params: key,
    fetch: (signal) =>
      moduleRequest<TaskIndexRow[]>('GET', path('/api/v1/campaigns/{key}/tasks'), {
        pathParams: { key },
        signal,
      }),
  });

/**
 * The campaign's task index as a list on the `collection:tasks` topic. The index fills
 * asynchronously (a consumer of task events), so the page watches the topic and refreshes the
 * `tasks` read when this list is read again (plan R2; see `hooks/useCampaignLive.ts`).
 */
export const campaignTasksWatchQuery = (key: string) =>
  listQueryOptions<TaskIndexRow[]>({
    module: 'campaigns',
    collection: 'tasks',
    params: { watch: key },
    fetch: (signal) =>
      moduleRequest<TaskIndexRow[]>('GET', path('/api/v1/campaigns/{key}/tasks'), {
        pathParams: { key },
        signal,
      }),
  });

/**
 * The campaign as a one-row list on the `collection:campaigns` topic. Lead and readout writes
 * emit events with an unchanged campaign version, so the entity refetch may never fire; a
 * `change` frame on the collection refetches this watch list regardless, and the page then
 * invalidates the measurement reads (plan decision 11; see `hooks/useCampaignLive.ts`).
 */
export const campaignWatchQuery = (key: string) =>
  listQueryOptions<Campaign>({
    module: 'campaigns',
    collection: 'campaigns',
    params: { watch: key },
    fetch: (signal) =>
      moduleRequest<Campaign>('GET', path('/api/v1/campaigns/{key}'), {
        pathParams: { key },
        signal,
      }),
  });

/** The most partners one read asks for (the server's page maximum); a campaign has a handful. */
export const PARTNERS_LIMIT = 200;

/** The campaign's partners, one page (up to 200), every stage. */
export const partnersQuery = (key: string) =>
  auxQueryOptions<PartnerPage>({
    module: 'campaigns',
    name: 'partners',
    params: key,
    fetch: (signal) =>
      moduleRequest<PartnerPage>('GET', path('/api/v1/campaigns/{key}/partners'), {
        pathParams: { key },
        query: { limit: PARTNERS_LIMIT },
        signal,
      }),
  });

/**
 * One partner with its history, feedback and credited people. Its params carry the campaign key
 * (`campaign`), so a write to the campaign refreshes it with the other child reads.
 */
export const partnerQuery = (campaignKey: string, id: string) =>
  auxQueryOptions<PartnerDetail>({
    module: 'campaigns',
    name: 'partner',
    params: { campaign: campaignKey, id },
    fetch: (signal) =>
      moduleRequest<PartnerDetail>('GET', path('/api/v1/campaigns/{key}/partners/{id}'), {
        pathParams: { key: campaignKey, id },
        signal,
      }),
  });

/** The stateless UTM builder as a read: the live URL preview of the link form. */
export const utmQuery = (body: UtmRequest) =>
  auxQueryOptions<UtmResult>({
    module: 'campaigns',
    name: 'utm',
    params: body,
    fetch: (signal) =>
      moduleRequest<UtmResult>('POST', path('/api/v1/campaigns:utm'), { body, signal }),
  });

// ---- measurement reads (CM3b) ------------------------------------------------------------

/** Goal progress, pacing, views, coverage, impact, secondary metrics and guardrails. */
export const measurementQuery = (key: string) =>
  auxQueryOptions<Measurement>({
    module: 'campaigns',
    name: 'measurement',
    params: key,
    fetch: (signal) =>
      moduleRequest<Measurement>('GET', path('/api/v1/campaigns/{key}/measurement'), {
        pathParams: { key },
        signal,
      }),
  });

/** The funnel by stage with cost per stage, pipeline per spend and sessions per link. */
export const funnelQuery = (key: string) =>
  auxQueryOptions<Funnel>({
    module: 'campaigns',
    name: 'funnel',
    params: key,
    fetch: (signal) =>
      moduleRequest<Funnel>('GET', path('/api/v1/campaigns/{key}/funnel'), {
        pathParams: { key },
        signal,
      }),
  });

/** The one-line headline (spend, leads, cost per lead, goal current). */
export const headlineQuery = (key: string) =>
  auxQueryOptions<Headline>({
    module: 'campaigns',
    name: 'headline',
    params: key,
    fetch: (signal) =>
      moduleRequest<Headline>('GET', path('/api/v1/campaigns/{key}:headline'), {
        pathParams: { key },
        signal,
      }),
  });

/** What `GET /leads` filters by; `cursor` is the `next_cursor` of the page before. */
export interface LeadsParams {
  /** Only people this model credits to the campaign. */
  model?: string | undefined;
  /** Only this basis: touch, self_reported, event_import, code or manual. */
  basis?: string | undefined;
  include_retracted?: boolean | undefined;
  cursor?: string | undefined;
  limit?: number | undefined;
}

/**
 * One page of the campaign's lead list. A page is its own read (its params carry the cursor), and
 * `campaign` in the params makes every page refresh with the campaign's other child reads. The
 * screen accumulates the pages it has loaded.
 */
export const leadsQuery = (key: string, params: LeadsParams = {}) =>
  auxQueryOptions<LeadPage>({
    module: 'campaigns',
    name: 'leads',
    params: { campaign: key, ...clean(params) },
    fetch: (signal) =>
      moduleRequest<LeadPage>('GET', path('/api/v1/campaigns/{key}/leads'), {
        pathParams: { key },
        query: clean(params),
        signal,
      }),
  });

/** The answers mapped to this campaign. */
export const aliasesQuery = (key: string) =>
  auxQueryOptions<Alias[]>({
    module: 'campaigns',
    name: 'aliases',
    params: key,
    fetch: (signal) =>
      moduleRequest<Alias[]>('GET', path('/api/v1/campaigns/{key}/aliases'), {
        pathParams: { key },
        signal,
      }),
  });

/** The open queue of CRM answers that no alias or link code matched (all campaigns). */
export const unmappedAnswersQuery = () => {
  const scope = projectScope();
  return auxQueryOptions<UnmappedAnswer[]>({
    module: 'campaigns',
    name: 'unmapped',
    params: projectKey(undefined, scope),
    fetch: (signal) =>
      moduleRequest<UnmappedAnswer[]>('GET', path('/api/v1/campaigns/unmapped-answers'), {
        query: clean(scope),
        signal,
      }),
  });
};

/** The four readout windows with their state; draft text is not part of this read (decision 7). */
export const readoutsQuery = (key: string) =>
  auxQueryOptions<ReadoutWindow[]>({
    module: 'campaigns',
    name: 'readouts',
    params: key,
    fetch: (signal) =>
      moduleRequest<ReadoutWindow[]>('GET', path('/api/v1/campaigns/{key}/readouts'), {
        pathParams: { key },
        signal,
      }),
  });

// ---- V1 reads (CM7a): currency, calendar, portfolio, experiment --------------------------

/**
 * The company currency (`campaigns.currency`) and, for an admin only, the rows saved in another
 * currency. Kept for a few minutes: it changes only when an admin edits the setting.
 */
export const currencyQuery = () => {
  const scope = projectScope();
  return {
    ...auxQueryOptions<CompanyCurrency>({
      module: 'campaigns',
      name: 'currency',
      params: projectKey(undefined, scope),
      fetch: (signal) =>
        moduleRequest<CompanyCurrency>('GET', path('/api/v1/campaigns/currency'), {
          query: clean(scope),
          signal,
        }),
    }),
    staleTime: 300_000,
  };
};

/**
 * The preview of a target currency (`?currency=EUR`): an admin gets `other_currency_rows` relative
 * to the target, so the screen can warn before `:change`. Its own key, so the plain read stays.
 */
export const currencyPreviewQuery = (currency: string) => {
  const scope = projectScope();
  return auxQueryOptions<CompanyCurrency>({
    module: 'campaigns',
    name: 'currency',
    params: { currency, ...scope },
    fetch: (signal) =>
      moduleRequest<CompanyCurrency>('GET', path('/api/v1/campaigns/currency'), {
        query: { currency, ...scope },
        signal,
      }),
  });
};

/** The server-side filters of the calendar and the portfolio (repeatable in the URL of the API). */
export interface RangeFilters {
  type?: readonly string[] | undefined;
  status?: readonly string[] | undefined;
  owner?: readonly string[] | undefined;
}
export interface CalendarParams extends RangeFilters {
  from: string;
  to: string;
}
export interface PortfolioParams extends RangeFilters {
  from?: string | undefined;
  to?: string | undefined;
}

/**
 * The query of a range read: `from` and `to` as given, and each filter as a repeated parameter
 * (`type=a&type=b`; the transport serialises an array that way). Empty filters are left out, so
 * the request and the query key carry only what is set.
 */
function rangeQuery(params: RangeFilters & { from?: string | undefined; to?: string | undefined }) {
  const entries = Object.entries(params).flatMap(([k, v]) =>
    v === undefined || (Array.isArray(v) && v.length === 0) || v === '' ? [] : [[k, v]],
  );
  return Object.fromEntries(entries) as Record<string, string | number | undefined>;
}

export const calendarQuery = (params: CalendarParams) => {
  const query = { ...rangeQuery(params), ...projectScope() };
  return auxQueryOptions<Calendar>({
    module: 'campaigns',
    name: 'calendar',
    params: query,
    fetch: (signal) =>
      moduleRequest<Calendar>('GET', path('/api/v1/campaigns/calendar'), { query, signal }),
  });
};

export const portfolioQuery = (params: PortfolioParams = {}) => {
  const query = { ...rangeQuery(params), ...projectScope() };
  return auxQueryOptions<Portfolio>({
    module: 'campaigns',
    name: 'portfolio',
    params: query,
    fetch: (signal) =>
      moduleRequest<Portfolio>('GET', path('/api/v1/campaigns/portfolio'), { query, signal }),
  });
};

/** The holdout and the linked A/B test of a campaign (`ab` is `null` when it cannot be read). */
export const experimentQuery = (key: string) =>
  auxQueryOptions<Experiment>({
    module: 'campaigns',
    name: 'experiment',
    params: key,
    fetch: (signal) =>
      moduleRequest<Experiment>('GET', path('/api/v1/campaigns/{key}/experiment'), {
        pathParams: { key },
        signal,
      }),
  });

// ---- ad-spend import reads (CM6d, ADR-0108) ---------------------------------------------

/**
 * The aux names of the import reads that are not a campaign's child: the ad accounts, the ad
 * objects, the unattributed spend and the connector list. They follow the `collection:campaigns`
 * topic (`COLLECTION_AUX` in the api-client's realtime bridge), so a mapping, which is an event
 * about a campaign, refreshes them. The summary of one campaign is the child read `import`.
 */
export const IMPORT_AUX = [
  'import-accounts',
  'import-objects',
  'import-unattributed',
  'import-connectors',
] as const;

/** The ad accounts of the current project (`project` sent and keyed like the other collections). */
export const importAccountsQuery = () => {
  const scope = projectScope();
  return auxQueryOptions<AdAccountList>({
    module: 'campaigns',
    name: 'import-accounts',
    params: projectKey(undefined, scope),
    fetch: (signal) =>
      moduleRequest<AdAccountList>('GET', path('/api/v1/campaigns/import/accounts'), {
        query: clean(scope),
        signal,
      }),
  });
};

/** The ad campaigns and ad sets; `state` is `queue` (unmapped and ambiguous) unless another is asked. */
export const importObjectsQuery = ({ state = 'queue' }: { state?: AdObjectState } = {}) => {
  const query = { state, ...projectScope() };
  return auxQueryOptions<AdObjectList>({
    module: 'campaigns',
    name: 'import-objects',
    params: query,
    fetch: (signal) =>
      moduleRequest<AdObjectList>('GET', path('/api/v1/campaigns/import/objects'), {
        query: clean(query),
        signal,
      }),
  });
};

/** Imported spend that belongs to no campaign, per platform and month. */
export const importUnattributedQuery = () => {
  const scope = projectScope();
  return auxQueryOptions<AdUnattributedList>({
    module: 'campaigns',
    name: 'import-unattributed',
    params: projectKey(undefined, scope),
    fetch: (signal) =>
      moduleRequest<AdUnattributedList>('GET', path('/api/v1/campaigns/import/unattributed'), {
        query: clean(scope),
        signal,
      }),
  });
};

/** The ad connectors of the server (installed, connected). Not project-scoped. */
export const importConnectorsQuery = () =>
  auxQueryOptions<AdConnectorList>({
    module: 'campaigns',
    name: 'import-connectors',
    fetch: (signal) =>
      moduleRequest<AdConnectorList>('GET', path('/api/v1/campaigns/import/connectors'), {
        signal,
      }),
  });

/**
 * The import summary of one campaign: spend by platform, reach per object and hand entries that
 * overlap imported days. A child read: a write to the campaign refreshes it.
 */
export const campaignImportQuery = (key: string) =>
  auxQueryOptions<CampaignImport>({
    module: 'campaigns',
    name: 'import',
    params: key,
    fetch: (signal) =>
      moduleRequest<CampaignImport>('GET', path('/api/v1/campaigns/{key}/import'), {
        pathParams: { key },
        signal,
      }),
  });

// ---- invalidation ------------------------------------------------------------------------

/**
 * What a write to campaign `key` may have changed (plan R2): its entity, every campaign list,
 * its child reads and its comment stream (the shell's comments of that subject).
 */
export function invalidateCampaign(key: string): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const parsed = parseQueryKey(query.queryKey);
      if (parsed?.module === 'campaigns' && parsed.kind === 'entity') return parsed.ref === key;
      if (parsed?.module === 'campaigns' && parsed.kind === 'list') return true;
      if (isRangeRead(query.queryKey)) return true;
      return isChildRead(query.queryKey, key);
    },
  });
}

/** The calendar and the portfolio read every campaign, so any campaign write may change them. */
function isRangeRead(queryKey: readonly unknown[]): boolean {
  const parsed = parseQueryKey(queryKey);
  return (
    parsed?.module === 'campaigns' &&
    parsed.kind === 'aux' &&
    (parsed.name === 'calendar' || parsed.name === 'portfolio')
  );
}

/** The campaign a child read belongs to: its params are the key, or `{ campaign }` (a partner). */
function childOwner(params: unknown): unknown {
  return typeof params === 'object' && params !== null && 'campaign' in params
    ? params.campaign
    : params;
}

/**
 * Whether a query is a child read of campaign `key`: goals, links, spend, tasks, readouts,
 * partners, a partner's detail, and the measurement reads (measurement, funnel, headline, leads,
 * aliases, plus the shared unmapped-answers queue).
 */
function isChildRead(queryKey: readonly unknown[], key: string): boolean {
  const parsed = parseQueryKey(queryKey);
  if (!parsed) return false;
  // The unmapped-answers queue is shared by every campaign: any campaign write may change it.
  if (parsed.module === 'campaigns' && parsed.kind === 'aux' && parsed.name === 'unmapped')
    return true;
  if (parsed.module === 'shell') {
    return (
      parsed.kind === 'list' &&
      parsed.collection === 'comments' &&
      (parsed.params as { subject?: unknown } | undefined)?.subject === key
    );
  }
  return (
    parsed.module === 'campaigns' &&
    parsed.kind === 'aux' &&
    ([...CAMPAIGN_CHILD_AUX, 'partner'] as readonly string[]).includes(parsed.name) &&
    childOwner(parsed.params) === key
  );
}

/**
 * Every child read of campaign `key` (goals, links, spend, tasks, readouts, its comments), not
 * the entity or the lists: what a remote change of the campaign may have changed under the
 * panels (plan R2). The entity itself has already refetched when this runs.
 */
export function invalidateCampaignChildren(key: string): Promise<void> {
  return invalidateQueries({ predicate: (query) => isChildRead(query.queryKey, key) });
}

/** Only the task index read of campaign `key` (the task topic fired; the other panels are fine). */
export function invalidateCampaignTasks(key: string): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const parsed = parseQueryKey(query.queryKey);
      return (
        parsed?.module === 'campaigns' &&
        parsed.kind === 'aux' &&
        parsed.name === 'tasks' &&
        parsed.params === key
      );
    },
  });
}

/**
 * Every import read (accounts, objects, unattributed, connectors, and each campaign's summary).
 * A mapping also moves spend between campaigns, so `spendToo` adds the spend and funnel reads of
 * every campaign, the lists and the range reads (the portfolio shows the spend).
 */
export function invalidateImport(spendToo = false): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const parsed = parseQueryKey(query.queryKey);
      if (parsed?.module !== 'campaigns') return false;
      if (parsed.kind === 'list') return spendToo;
      if (parsed.kind !== 'aux') return false;
      if ((IMPORT_AUX as readonly string[]).includes(parsed.name) || parsed.name === 'import')
        return true;
      if (!spendToo) return false;
      return (
        ['spend', 'funnel', 'headline', 'measurement'].includes(parsed.name) ||
        isRangeRead(query.queryKey)
      );
    },
  });
}

/** Lists only: a write that has no campaign key yet (create). The calendar and portfolio follow. */
export function invalidateCampaignLists(): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const parsed = parseQueryKey(query.queryKey);
      return (
        (parsed?.module === 'campaigns' && parsed.kind === 'list') || isRangeRead(query.queryKey)
      );
    },
  });
}

/** Only the company currency read. */
export function invalidateCurrency(): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const parsed = parseQueryKey(query.queryKey);
      return parsed?.module === 'campaigns' && parsed.kind === 'aux' && parsed.name === 'currency';
    },
  });
}

/**
 * Everything a currency change may have changed: the currency itself and every Campaigns read
 * (figures are computed in the company currency, so the totals move with it).
 */
export function invalidateAllCampaigns(): Promise<void> {
  return invalidateQueries({
    predicate: (query) => parseQueryKey(query.queryKey)?.module === 'campaigns',
  });
}

/** Only the template list (the new-campaign dialog and the editor read it). */
export function invalidateTemplates(): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const parsed = parseQueryKey(query.queryKey);
      return parsed?.module === 'campaigns' && parsed.kind === 'aux' && parsed.name === 'templates';
    },
  });
}

// ---- writes ------------------------------------------------------------------------------

/** `"<version>"`: the precondition the backend reads from `If-Match` (ADR-0004). */
export const ifMatch = (version: number | undefined): string | undefined =>
  version === undefined ? undefined : `"${String(version)}"`;

interface Send {
  pathParams?: Record<string, string>;
  query?: Record<string, string | number>;
  body?: unknown;
  version?: number | undefined;
  key?: string | undefined;
}

function send<T>(method: HttpMethod, template: string, o: Send = {}): Promise<FetchResultLike<T>> {
  return guardedMutationFn(() =>
    moduleRequest<T>(method, path(template), {
      ...(o.pathParams === undefined ? {} : { pathParams: o.pathParams }),
      ...(o.query === undefined ? {} : { query: o.query }),
      ...(o.body === undefined ? {} : { body: o.body }),
      ...(o.version === undefined ? {} : { ifMatch: ifMatch(o.version) }),
      idempotencyKey: o.key ?? newIdempotencyKey(),
    }),
  )(undefined);
}

/** A write: unwrapped, with the campaign's reads invalidated even when it fails. */
async function command<T>(
  method: HttpMethod,
  template: string,
  campaign: string | undefined,
  o: Send = {},
): Promise<T> {
  try {
    return unwrap(await send<T>(method, template, o));
  } finally {
    await (campaign === undefined ? invalidateCampaignLists() : invalidateCampaign(campaign));
  }
}

/** An agent write answers `202` with the proposal that holds it, not the campaign. */
export const isProposed = (value: Campaign | Proposed): value is Proposed =>
  'proposal' in value && !('key' in value);

const byKey = (key: string): Record<string, string> => ({ key });

/** Creates a draft; a new campaign is in no entity cache yet, so only the lists are refreshed. */
export const createCampaign = (body: CreateCampaign, key?: string) =>
  command<Campaign | Proposed>('POST', '/api/v1/campaigns', undefined, {
    body: { ...body, ...projectScope() },
    key,
  });

export const patchCampaign = (
  campaign: string,
  body: CampaignPatch,
  version?: number,
  key?: string,
) =>
  command<Campaign | Proposed>('PATCH', '/api/v1/campaigns/{key}', campaign, {
    pathParams: byKey(campaign),
    body,
    version,
    key,
  });

const LIFECYCLE_PATH: Readonly<Record<LifecycleAction, string>> = {
  plan: '/api/v1/campaigns/{key}:plan',
  launch: '/api/v1/campaigns/{key}:launch',
  pause: '/api/v1/campaigns/{key}:pause',
  resume: '/api/v1/campaigns/{key}:resume',
  stop: '/api/v1/campaigns/{key}:stop',
  complete: '/api/v1/campaigns/{key}:complete',
  measure: '/api/v1/campaigns/{key}:measure',
  reopen: '/api/v1/campaigns/{key}:reopen',
};

/** A lifecycle action (`:plan`, `:stop`, ...); the body is the action's (`StopBody` for stop). */
export const lifecycleAction = <A extends LifecycleAction>(
  campaign: string,
  action: A,
  body: LifecycleBodies[A],
  version?: number,
  key?: string,
) =>
  command<Campaign | Proposed>('POST', LIFECYCLE_PATH[action], campaign, {
    pathParams: byKey(campaign),
    body,
    version,
    key,
  });

/** Corrects the verdict of a closed campaign (owner or admin). No screen calls it yet. */
export const correctVerdict = (
  campaign: string,
  body: CorrectVerdictBody,
  version?: number,
  key?: string,
) =>
  command<Campaign | Proposed>('POST', '/api/v1/campaigns/{key}:correctVerdict', campaign, {
    pathParams: byKey(campaign),
    body,
    version,
    key,
  });

export const setGoal = (campaign: string, body: SetGoal, key?: string) =>
  command<Goal>('POST', '/api/v1/campaigns/{key}/goals', campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

export const createLink = (campaign: string, body: NewTrackedLink, key?: string) =>
  command<CreatedTrackedLink>('POST', '/api/v1/campaigns/{key}/links', campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

export const archiveLink = (campaign: string, code: string, key?: string) =>
  command<TrackedLink>('POST', '/api/v1/campaigns/{key}/links/{code}:archive', campaign, {
    pathParams: { key: campaign, code },
    key,
  });

export const addSpend = (campaign: string, body: NewSpend, key?: string) =>
  command<SpendEntry>('POST', '/api/v1/campaigns/{key}/spend', campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

export const patchSpend = (
  campaign: string,
  id: string,
  body: SpendPatch,
  version?: number,
  key?: string,
) =>
  command<SpendEntry>('PATCH', '/api/v1/campaigns/{key}/spend/{id}', campaign, {
    pathParams: { key: campaign, id },
    body,
    version,
    key,
  });

export const deleteSpend = (campaign: string, id: string, key?: string) =>
  command<undefined>('DELETE', '/api/v1/campaigns/{key}/spend/{id}', campaign, {
    pathParams: { key: campaign, id },
    key,
  });

/** Creates a task through the campaign (`source_ref = MC-n`); the task index fills later. */
export const addTask = (campaign: string, body: NewTask, key?: string) =>
  command<{ task_key: string }>('POST', '/api/v1/campaigns/{key}/tasks', campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

/**
 * Accepts a suggested task of the campaign into Todo: the Tasks module's own accept call (the
 * same one the Tasks peek makes), then the campaign's reads are refreshed (plan R7).
 */
export const acceptCampaignTask = (campaign: string, taskKey: string, key?: string) =>
  command<unknown>('POST', '/api/v1/tasks/{key}:accept', campaign, {
    pathParams: { key: taskKey },
    body: { status: 'todo' },
    key,
  });

// ---- partners ----------------------------------------------------------------------------

const partnerPath = (tail = ''): string => `/api/v1/campaigns/{key}/partners${tail}`;
const byPartner = (campaign: string, id: string): Record<string, string> => ({
  key: campaign,
  id,
});
const byFeedback = (campaign: string, id: string, fid: string): Record<string, string> => ({
  key: campaign,
  id,
  fid,
});

/** Adds a partner: an existing CRM person or a new one (exactly one of the two forms). */
export const createPartner = (campaign: string, body: NewPartner, key?: string) =>
  command<Partner>('POST', partnerPath(), campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

/** A merge patch; `deliverables` replaces the whole list. */
export const patchPartner = (
  campaign: string,
  id: string,
  body: PartnerPatch,
  version?: number,
  key?: string,
) =>
  command<Partner>('PATCH', partnerPath('/{id}'), campaign, {
    pathParams: byPartner(campaign, id),
    body,
    version,
    key,
  });

/** Humans only: an agent gets `campaigns.agent_unsupported`. */
export const deletePartner = (campaign: string, id: string, key?: string) =>
  command<undefined>('DELETE', partnerPath('/{id}'), campaign, {
    pathParams: byPartner(campaign, id),
    key,
  });

/** Moves a partner to a stage; `access_granted` needs recorded access (422 otherwise). */
export const movePartner = (
  campaign: string,
  id: string,
  body: MoveStageBody,
  version?: number,
  key?: string,
) =>
  command<Partner>('POST', partnerPath('/{id}:move'), campaign, {
    pathParams: byPartner(campaign, id),
    body,
    version,
    key,
  });

/** Records the access given (humans only); an earlier stage moves to `access_granted`. */
export const recordAccess = (
  campaign: string,
  id: string,
  body: AccessInput,
  version?: number,
  key?: string,
) =>
  command<Partner>('POST', partnerPath('/{id}:recordAccess'), campaign, {
    pathParams: byPartner(campaign, id),
    body,
    version,
    key,
  });

/** Creates the partner's tracked link (`campaigns.partner_link_exists` when it has one). */
export const createPartnerLink = (
  campaign: string,
  id: string,
  body: NewPartnerLink,
  key?: string,
) =>
  command<PartnerLinkResult>('POST', partnerPath('/{id}:createLink'), campaign, {
    pathParams: byPartner(campaign, id),
    body,
    key,
  });

export const addFeedback = (campaign: string, id: string, body: NewFeedback, key?: string) =>
  command<PartnerFeedback>('POST', partnerPath('/{id}/feedback'), campaign, {
    pathParams: byPartner(campaign, id),
    body,
    key,
  });

/** Humans only. */
export const deleteFeedback = (campaign: string, id: string, fid: string, key?: string) =>
  command<undefined>('DELETE', partnerPath('/{id}/feedback/{fid}'), campaign, {
    pathParams: byFeedback(campaign, id, fid),
    key,
  });

/** Makes a task of the feedback (the title is derived when empty). */
export const feedbackToTask = (
  campaign: string,
  id: string,
  fid: string,
  body: FeedbackToTask = {},
  key?: string,
) =>
  command<PartnerFeedback>('POST', partnerPath('/{id}/feedback/{fid}:toTask'), campaign, {
    pathParams: byFeedback(campaign, id, fid),
    body,
    key,
  });

/** Sends the feedback to the product feedback space (`campaigns.feedback_space_missing`). */
export const feedbackToProduct = (campaign: string, id: string, fid: string, key?: string) =>
  command<PartnerFeedback>('POST', partnerPath('/{id}/feedback/{fid}:sendToProduct'), campaign, {
    pathParams: byFeedback(campaign, id, fid),
    body: {},
    key,
  });

// ---- leads, aliases and readouts (CM3b) --------------------------------------------------

/** Links a person by hand; `evidence` is required (422 `campaigns.evidence_required`). */
export const addLead = (campaign: string, body: NewLead, key?: string) =>
  command<Lead>('POST', '/api/v1/campaigns/{key}/leads', campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

/** Retracts one basis of a lead with a required reason; repeating it is a no-op. */
export const retractLead = (campaign: string, body: RetractLead, key?: string) =>
  command<Lead>('POST', '/api/v1/campaigns/{key}/leads:retract', campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

export const addAlias = (campaign: string, answer: string, key?: string) =>
  command<Alias>('POST', '/api/v1/campaigns/{key}/aliases', campaign, {
    pathParams: byKey(campaign),
    body: { answer },
    key,
  });

/** `answer` is the normalised answer as the alias list shows it. */
export const removeAlias = (campaign: string, answer: string, key?: string) =>
  command<undefined>('DELETE', '/api/v1/campaigns/{key}/aliases/{answer}', campaign, {
    pathParams: { key: campaign, answer },
    key,
  });

/** Maps a queued answer to a campaign: creates the alias and removes the queue row. */
export const mapUnmappedAnswer = (body: MapAnswer, key?: string) =>
  command<Alias>('POST', '/api/v1/campaigns/unmapped-answers:map', body.campaign, {
    body,
    key,
  });

/** Dismisses a queued answer (no campaign owns it). */
export async function dismissUnmappedAnswer(answer: string, key?: string): Promise<undefined> {
  try {
    unwrap(
      await send<undefined>('POST', '/api/v1/campaigns/unmapped-answers:dismiss', {
        body: { answer },
        key,
      }),
    );
    return undefined;
  } finally {
    await invalidateUnmappedAnswers();
  }
}

/** Only the shared unmapped-answers queue. */
export function invalidateUnmappedAnswers(): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const parsed = parseQueryKey(query.queryKey);
      return parsed?.module === 'campaigns' && parsed.kind === 'aux' && parsed.name === 'unmapped';
    },
  });
}

/**
 * Takes a readout window (people only: an agent gets 403 `campaigns.agent_unsupported`). The
 * body is `{ text? }`; agent drafts are not adopted yet (plan decision 7).
 */
export const takeReadout = (
  campaign: string,
  window: WindowKey,
  body: TakeReadout = {},
  key?: string,
) =>
  command<Readout>('POST', '/api/v1/campaigns/{key}/readouts/{window}:take', campaign, {
    pathParams: { key: campaign, window },
    body,
    key,
  });

/** Waives a readout window with a required reason (people only). */
export const waiveReadout = (campaign: string, window: WindowKey, reason: string, key?: string) =>
  command<Readout>('POST', '/api/v1/campaigns/{key}/readouts/{window}:waive', campaign, {
    pathParams: { key: campaign, window },
    body: { reason } satisfies WaiveReadout,
    key,
  });

/** Records the verdict and closes the campaign (`NewVerdict`; `met` omitted uses the computed one). */
export const closeCampaign = (campaign: string, body: CloseBody, version?: number, key?: string) =>
  command<Campaign | Proposed>('POST', '/api/v1/campaigns/{key}:close', campaign, {
    pathParams: byKey(campaign),
    body,
    version,
    key,
  });

// ---- V1 writes (CM7a) --------------------------------------------------------------------

/**
 * Attendee import: a JSON body, never a multipart upload. `dry_run: true` is the preview (it
 * changes nothing); the confirmed call links the matched people.
 */
export const importAttendees = (campaign: string, body: ImportAttendees, key?: string) =>
  command<AttendeeImport>('POST', '/api/v1/campaigns/{key}/attendees:import', campaign, {
    pathParams: byKey(campaign),
    body,
    key,
  });

/**
 * Sets, replaces or clears the holdout and the A/B link: the custom method `POST
 * /campaigns/{key}:setExperiment` (ADR-0004 has no `PUT`; both null unlinks). `version` is the
 * campaign's version (`If-Match`).
 */
export const setExperiment = (
  campaign: string,
  body: SetExperiment,
  version?: number,
  key?: string,
) =>
  command<Experiment>('POST', '/api/v1/campaigns/{key}:setExperiment', campaign, {
    pathParams: byKey(campaign),
    body,
    version,
    key,
  });

/** A template write refreshes the template list, even when it fails (a 409 shows fresh data). */
async function templateCommand<T>(method: HttpMethod, template: string, o: Send): Promise<T> {
  try {
    return unwrap(await send<T>(method, template, o));
  } finally {
    await invalidateTemplates();
  }
}

/** Creates a custom template (`type` is one of the campaign types; one custom per label). */
export const createTemplate = (body: TemplateInput, key?: string) =>
  templateCommand<TemplateEditable>('POST', '/api/v1/campaigns/templates', { body, key });

/** Edits a template; `version` is its own (`If-Match`), and `type` cannot change. */
export const patchTemplate = (id: string, body: TemplatePatch, version?: number, key?: string) =>
  templateCommand<TemplateEditable>('PATCH', '/api/v1/campaigns/templates/{id}', {
    pathParams: { id },
    body,
    version,
    key,
  });

/** Deletes a custom template (`campaigns.template_built_in`, `campaigns.template_in_use`). */
export const deleteTemplate = (id: string, key?: string) =>
  templateCommand<undefined>('DELETE', '/api/v1/campaigns/templates/{id}', {
    pathParams: { id },
    key,
  });

// ---- ad-spend import writes (CM6d) -------------------------------------------------------

/** An import write: unwrapped, with the import reads (and, for a mapping, the spend) refreshed. */
async function importCommand<T>(
  method: HttpMethod,
  template: string,
  o: Send,
  spendToo: boolean,
): Promise<T> {
  try {
    return unwrap(await send<T>(method, template, o));
  } finally {
    await invalidateImport(spendToo);
  }
}

/**
 * Switches an ad account `on` or `off` (admins only: another caller gets `403`), optionally with
 * a `backfill_from` day. Answers the account.
 */
export const patchImportAccount = (id: string, body: AdAccountPatch, key?: string) =>
  importCommand<AdAccount>(
    'PATCH',
    '/api/v1/campaigns/import/accounts/{id}',
    { pathParams: { id }, body, key },
    false,
  );

/** Reads a window of an active account again (admins and campaign owners); answers the run, `202`. */
export const resyncImportAccount = (id: string, body: AdResync = {}, key?: string) =>
  importCommand<AdImportRun>(
    'POST',
    '/api/v1/campaigns/import/accounts/{id}:resync',
    { pathParams: { id }, body, key },
    false,
  );

/**
 * Maps an object to a campaign (`campaign: 'MC-n'`; `null` clears), ignores it (`ignored: true`
 * with `ignore_reason`) or takes it back (`ignored: false`). The server decides per campaign:
 * `403 campaigns.forbidden`, `409` for a closed campaign.
 */
export const patchImportObject = (id: string, body: AdObjectPatch, key?: string) =>
  importCommand<AdObject>(
    'PATCH',
    '/api/v1/campaigns/import/objects/{id}',
    { pathParams: { id }, body, key },
    true,
  );

// ---- the company currency change ---------------------------------------------------------

/**
 * Changes the company currency: `POST /campaigns/currency:change` (admin). The server refuses with
 * `409 campaigns.currency_rows_differ` while any budget or spend row is in another currency than
 * the new one; the figures and the other-currency list are read again afterwards, even on a
 * refusal, so the screen shows the rows as they are now.
 */
export async function changeCompanyCurrency(
  currency: string,
  key?: string,
): Promise<CompanyCurrency> {
  try {
    return unwrap(
      await send<CompanyCurrency>('POST', '/api/v1/campaigns/currency:change', {
        body: { currency } satisfies ChangeCurrency,
        query: clean(projectScope()),
        key,
      }),
    );
  } finally {
    await invalidateAllCampaigns();
  }
}

// ---- errors ------------------------------------------------------------------------------

/**
 * The module code of a failed call, for example `campaigns.slug_taken` (CM1 A10). The problem's
 * `code` is generic (`conflict`, `validation_failed`, ...), so every screen reads the module's
 * code through this one helper.
 */
export function moduleCodeOf(error: unknown): string | undefined {
  if (error === undefined || error === null) return undefined;
  const value = (toApiError(error).problem as CampaignProblemExtras | undefined)?.module_code;
  return typeof value === 'string' ? value : undefined;
}

/** The `guard` a `campaigns.guard_failed` problem names, if any. */
export function guardOf(error: unknown): Guard | undefined {
  if (error === undefined || error === null) return undefined;
  const value = (toApiError(error).problem as CampaignProblemExtras | undefined)?.guard;
  return typeof value === 'string' ? value : undefined;
}

/** A CRM person found by name: the key the partner API takes, the name and the company shown. */
export interface PersonHit {
  key: string;
  name: string;
  company: string | null;
}

/** One row of the CRM's people list, as far as the picker reads it. */
interface PersonSearchPage {
  items: { key: string; full_name?: string | null; company?: { name: string } | null }[];
}

/** The picker's view of a people page. */
export const toPersonHits = (page: PersonSearchPage): PersonHit[] =>
  page.items.map((p) => ({
    key: p.key,
    name: p.full_name ?? p.key,
    company: p.company?.name ?? null,
  }));

/** The CRM's people search (`GET /people?q=`, the call the CRM screens make), names only. */
export const personSearchQuery = (text: string) => {
  const scope = projectScope();
  return auxQueryOptions<PersonSearchPage>({
    module: 'campaigns',
    name: 'person-search',
    params: { q: text, ...scope },
    fetch: (signal) =>
      moduleRequest<PersonSearchPage>('GET', '/api/v1/people', {
        signal,
        query: { q: text, limit: 8, ...scope },
      }),
  });
};
