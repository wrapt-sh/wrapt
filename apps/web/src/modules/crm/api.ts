import { newIdempotencyKey, parseQueryKey, toApiError, unwrap } from '@wrapt/api-client/query';
import type { ApiError, FetchResultLike } from '@wrapt/api-client/query';
import {
  auxQueryOptions,
  entityQueryOptions,
  currentProjectSlug,
  guardedMutationFn,
  invalidateQueries,
  listQueryOptions,
  moduleRequest,
  useOptimisticPatch,
  type HttpMethod,
  type PatchContext,
  type PlatformPath,
} from '@/shell/sdk';
import {
  type AccountLink,
  type AddContact,
  type CreatePerson,
  type AddSuggestion,
  type Board,
  type BoardColumn,
  type CloseDeal,
  type Company,
  type CompanyPage,
  type CompanyPatch,
  type CompanyRevenue,
  type CompanyView,
  type CompanyViewKey,
  type Contact,
  type ContactPatch,
  type CreateCompany,
  type CustomFieldDefinition,
  type Deal,
  type DealPatch,
  type FollowUpSignal,
  type MergeCompany,
  type MergePerson,
  type MergePreview,
  type MoveDeal,
  type Person,
  type PersonPage,
  type Pipeline,
  type ProposalView,
  type ReopenDeal,
  type Resolution,
  type SetNextAction,
  type Signal,
  type SignalCount,
  type SignalModule,
  type SignalPage,
  type Suggestion,
  type TimelineKind,
  type TimelinePage,
} from './types';

/*
 * The data layer of the CRM screens (CC4b S1). Reads are the three entity queries the manifest
 * names, the two lists (companies and people) and the auxiliary reads (`board`, `board-column`,
 * `timeline`, `fields`, `suggestions`, `resolve`, `pipeline`, `views`). Writes are plain
 * functions in the Tasks style (a guarded request, the result unwrapped, the affected queries
 * invalidated) and `useOptimisticPatch` hooks for the field edits.
 *
 * Realtime: lists and entities refresh by the platform's default topic mapping
 * (`collection:companies`, `collection:people`, `entity:<ref>`). The auxiliary reads have no
 * topic of their own, so `hooks/useCrmLive.ts` watches `collection:deals` and `collection:companies`
 * and invalidates them (`CRM_AUX`).
 */

// ---- entities ----------------------------------------------------------------------------

export const companyQuery = (ref: string) =>
  entityQueryOptions<'crm', Company>({
    module: 'crm',
    ref,
    fetch: (signal) =>
      moduleRequest<Company>('GET', '/api/v1/companies/{key}', {
        pathParams: { key: ref },
        signal,
      }),
  });

export const dealQuery = (ref: string) =>
  entityQueryOptions<'crm', Deal>({
    module: 'crm',
    ref,
    fetch: (signal) =>
      moduleRequest<Deal>('GET', '/api/v1/deals/{key}', { pathParams: { key: ref }, signal }),
  });

export const personQuery = (ref: string) =>
  entityQueryOptions<'crm', Person>({
    module: 'crm',
    ref,
    fetch: (signal) =>
      moduleRequest<Person>('GET', '/api/v1/people/{key}', { pathParams: { key: ref }, signal }),
  });

// ---- lists -------------------------------------------------------------------------------

export interface ListParams {
  /** The text DSL, for example `owner:@me stage:demo`. */
  q?: string | undefined;
  sort?: string | undefined;
  limit?: number | undefined;
  cursor?: string | undefined;
  include_total?: boolean | undefined;
}

export interface CompanyListParams extends ListParams {
  view?: CompanyViewKey | undefined;
}

const clean = (params: object): Record<string, string | number> =>
  Object.fromEntries(
    Object.entries(params).flatMap(([k, v]) =>
      v === undefined || v === ''
        ? []
        : [[k, typeof v === 'boolean' ? String(v) : (v as string | number)]],
    ),
  );

/**
 * The `project` of the current project (ADR-0112): sent on the reads and creates that are scoped
 * to a project and put in their query keys, so cached data of another project is never shown
 * (M8). Empty while there is no current project.
 */
export const projectScope = (): { project?: string } => scopeOf(currentProjectSlug());

/** The `project` field of `project`, none without one. */
export const scopeOf = (project: string | undefined): { project?: string } =>
  project === undefined ? {} : { project };

/**
 * The `params` of a query key with the current project in it (M8): unchanged without a project,
 * the object plus `project` for an object, `{ params, project }` for a plain value.
 */
export const projectKey = (params: unknown): unknown => keyOf(params, currentProjectSlug());

/** `projectKey` of a project read once, so a key and its requests never disagree (M5). */
export const keyOf = (params: unknown, project: string | undefined): unknown => {
  if (project === undefined) return params;
  return typeof params === 'object' && params !== null && !Array.isArray(params)
    ? { ...params, project }
    : { params, project };
};

/** `params` plus `project`, for requests. */
const scoped = <P extends object>(
  params: P,
  project: string | undefined,
): P & { project?: string } => ({
  ...params,
  ...scopeOf(project),
});

/**
 * The slug of the first pipeline of the current project. The screens that act on the project's
 * pipeline pass no slug and this finds it (the pipeline is no longer a constant).
 */
export async function defaultPipelineSlug(
  signal?: AbortSignal,
  ...given: [project?: string | undefined]
): Promise<string> {
  const project = given.length === 0 ? currentProjectSlug() : given[0];
  const pipelines = unwrap(
    await moduleRequest<Pipeline[]>('GET', '/api/v1/crm/pipelines', {
      query: clean(scopeOf(project)),
      ...(signal === undefined ? {} : { signal }),
    }),
  );
  const first = pipelines[0];
  if (first === undefined) throw new Error('This project has no pipeline');
  return first.slug;
}

/** The pipelines of the current project with their stages. */
export const pipelinesQuery = () => {
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<Pipeline[]>({
      module: 'crm',
      name: 'pipelines',
      params: keyOf(undefined, project),
      fetch: (signal) =>
        moduleRequest<Pipeline[]>('GET', '/api/v1/crm/pipelines', {
          query: clean(scopeOf(project)),
          signal,
        }),
    }),
    staleTime: 60_000,
  };
};

export const companyListQuery = (params: CompanyListParams = {}) => {
  const query = scoped(params, currentProjectSlug());
  return listQueryOptions<CompanyPage>({
    module: 'crm',
    collection: 'companies',
    params: query,
    fetch: (signal) =>
      moduleRequest<CompanyPage>('GET', '/api/v1/companies', { query: clean(query), signal }),
  });
};

export const personListQuery = (params: ListParams = {}) => {
  const query = scoped(params, currentProjectSlug());
  return listQueryOptions<PersonPage>({
    module: 'crm',
    collection: 'people',
    params: query,
    fetch: (signal) =>
      moduleRequest<PersonPage>('GET', '/api/v1/people', { query: clean(query), signal }),
  });
};

/*
 * The rows of the two list screens as auxiliary reads. The summary rows (`CompanyRow`,
 * `PersonRow`) carry no `version`, so the platform's entity ledger would overwrite them in a
 * `list` query with the full entity whenever one is read (the drawer, a person's address), losing
 * the stage, the domain and the title the tables show. An auxiliary key is never rewritten that
 * way; `CRM_AUX` keeps it live.
 */
export const companyRowsQuery = (params: CompanyListParams = {}) => {
  const query = scoped(params, currentProjectSlug());
  return auxQueryOptions<CompanyPage>({
    module: 'crm',
    name: 'company-rows',
    params: query,
    fetch: (signal) =>
      moduleRequest<CompanyPage>('GET', '/api/v1/companies', { query: clean(query), signal }),
  });
};

export const personRowsQuery = (params: ListParams = {}) => {
  const query = scoped(params, currentProjectSlug());
  return auxQueryOptions<PersonPage>({
    module: 'crm',
    name: 'person-rows',
    params: query,
    fetch: (signal) =>
      moduleRequest<PersonPage>('GET', '/api/v1/people', { query: clean(query), signal }),
  });
};

// ---- auxiliary reads ---------------------------------------------------------------------

export interface BoardParams {
  /** The deal DSL; the owner select and the text filter map to it (S2). */
  q?: string | undefined;
  limit_per_stage?: number | undefined;
}

/** The board of `slug`, or of the first pipeline of the current project when none is given. */
export const boardQuery = (params: BoardParams = {}, slug?: string) => {
  const project = currentProjectSlug();
  return auxQueryOptions<Board>({
    module: 'crm',
    name: 'board',
    params: keyOf({ ...(slug === undefined ? {} : { slug }), ...params }, project),
    fetch: async (signal) =>
      moduleRequest<Board>('GET', '/api/v1/crm/pipelines/{slug}/board', {
        pathParams: { slug: slug ?? (await defaultPipelineSlug(signal, project)) },
        query: clean(scoped(params, project)),
        signal,
      }),
  });
};

export interface BoardColumnParams {
  q?: string | undefined;
  /** The column's `next_cursor`. */
  cursor?: string | undefined;
  limit?: number | undefined;
}

/** "Show more" of one column (`crm_board_column`). */
export const boardColumnQuery = (stage: string, params: BoardColumnParams = {}, slug?: string) => {
  const project = currentProjectSlug();
  return auxQueryOptions<BoardColumn>({
    module: 'crm',
    name: 'board-column',
    params: keyOf({ ...(slug === undefined ? {} : { slug }), stage, ...params }, project),
    fetch: async (signal) =>
      moduleRequest<BoardColumn>('GET', '/api/v1/crm/pipelines/{slug}/board/stages/{key}', {
        pathParams: { slug: slug ?? (await defaultPipelineSlug(signal, project)), key: stage },
        query: clean(scoped(params, project)),
        signal,
      }),
  });
};

export interface TimelineParams {
  kinds?: readonly TimelineKind[] | undefined;
  cursor?: string | undefined;
  limit?: number | undefined;
}

export const timelineQuery = (company: string, params: TimelineParams = {}) =>
  auxQueryOptions<TimelinePage>({
    module: 'crm',
    name: 'timeline',
    params: { company, ...params },
    fetch: (signal) =>
      moduleRequest<TimelinePage>('GET', '/api/v1/companies/{key}/timeline', {
        pathParams: { key: company },
        query: clean({
          ...(params.kinds && params.kinds.length > 0 ? { kinds: params.kinds.join(',') } : {}),
          ...(params.cursor === undefined ? {} : { cursor: params.cursor }),
          ...(params.limit === undefined ? {} : { limit: params.limit }),
        }),
        signal,
      }),
  });

export interface SignalParams {
  /** `new` (the default of the API) or `all`. */
  state?: 'new' | 'all' | undefined;
  /** One company, `C-n`. */
  company?: string | undefined;
  source?: SignalModule | undefined;
  /** Only companies of this owner: a user id or `@me`. */
  owner?: string | undefined;
  cursor?: string | undefined;
  limit?: number | undefined;
}

/** The Signals tab (CRM-FR-30): signals of the companies the viewer may read, newest first. */
export const signalsQuery = (params: SignalParams = {}) => {
  const query = scoped(params, currentProjectSlug());
  return auxQueryOptions<SignalPage>({
    module: 'crm',
    name: 'signals',
    params: query,
    fetch: (signal) =>
      moduleRequest<SignalPage>('GET', '/api/v1/crm/signals', { query: clean(query), signal }),
  });
};

/** The tab's "N new" (`:count`, per viewer). */
export const signalCountQuery = (state: 'new' | 'all' = 'new', owner?: string) => {
  const project = currentProjectSlug();
  return auxQueryOptions<SignalCount>({
    module: 'crm',
    name: 'signal-count',
    params: keyOf(owner === undefined ? state : { state, owner }, project),
    fetch: (signal) =>
      moduleRequest<SignalCount>('GET', '/api/v1/crm/signals:count', {
        query: clean(scoped({ state, owner }, project)),
        signal,
      }),
  });
};

/** The Revenue panel of a company: `none`, `hidden` from this viewer, or `shown`. */
export const companyRevenueQuery = (company: string) =>
  auxQueryOptions<CompanyRevenue>({
    module: 'crm',
    name: 'revenue',
    params: company,
    fetch: (signal) =>
      moduleRequest<CompanyRevenue>('GET', '/api/v1/companies/{key}/revenue', {
        pathParams: { key: company },
        signal,
      }),
  });

/** The product accounts linked to a company, and those unlinked by hand. */
export const companyAccountsQuery = (company: string) =>
  auxQueryOptions<AccountLink[]>({
    module: 'crm',
    name: 'accounts',
    params: company,
    fetch: (signal) =>
      moduleRequest<AccountLink[]>('GET', '/api/v1/companies/{key}/accounts', {
        pathParams: { key: company },
        signal,
      }),
  });

/** The custom field definitions: the profile's questions and the list filters. */
export const fieldsQuery = (entity?: 'company' | 'deal' | 'person') => {
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<CustomFieldDefinition[]>({
      module: 'crm',
      name: 'fields',
      params: keyOf(entity ?? 'all', project),
      fetch: (signal) =>
        moduleRequest<CustomFieldDefinition[]>('GET', '/api/v1/crm/fields', {
          query: clean(scoped({ entity }, project)),
          signal,
        }),
    }),
    staleTime: 600_000,
  };
};

/** Companies met on calls that are not in the CRM yet (Add / Not relevant). */
export const suggestionsQuery = () =>
  auxQueryOptions<Suggestion[]>({
    module: 'crm',
    name: 'suggestions',
    fetch: (signal) => moduleRequest<Suggestion[]>('GET', '/api/v1/crm/suggestions', { signal }),
  });

/** One pipeline, or the first of the current project when no slug is given. */
export const pipelineQuery = (slug?: string) => {
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<Pipeline>({
      module: 'crm',
      name: 'pipeline',
      params: keyOf(slug ?? null, project),
      fetch: async (signal): Promise<FetchResultLike<Pipeline>> => {
        if (slug !== undefined)
          return moduleRequest<Pipeline>('GET', '/api/v1/crm/pipelines/{slug}', {
            pathParams: { slug },
            query: clean(scopeOf(project)),
            signal,
          });
        const list = await moduleRequest<Pipeline[]>('GET', '/api/v1/crm/pipelines', {
          query: clean(scopeOf(project)),
          signal,
        });
        const first = list.data?.[0];
        if (list.error !== undefined || !list.response.ok)
          return { error: list.error, response: list.response };
        if (first === undefined) throw new Error('This project has no pipeline');
        return { data: first, response: list.response };
      },
    }),
    staleTime: 60_000,
  };
};

export const companyViewsQuery = () => ({
  ...auxQueryOptions<CompanyView[]>({
    module: 'crm',
    name: 'views',
    fetch: (signal) => moduleRequest<CompanyView[]>('GET', '/api/v1/companies/views', { signal }),
  }),
  staleTime: 300_000,
});

/** The New company dialog's live duplicate check: a domain (or website) and what it resolves to. */
export const resolveQuery = (domain: string) => {
  const project = currentProjectSlug();
  return auxQueryOptions<Resolution>({
    module: 'crm',
    name: 'resolve',
    params: keyOf(domain, project),
    fetch: (signal) =>
      moduleRequest<Resolution>('GET', '/api/v1/crm/resolve', {
        query: clean(scoped({ domain }, project)),
        signal,
      }),
  });
};

/** The pending review proposals that target a company (the drawer's "N to review"). */
export const pendingProposalsQuery = (target: string) =>
  auxQueryOptions<{ items: { key: string }[] }>({
    module: 'crm',
    name: 'proposals',
    params: target,
    fetch: (signal) =>
      moduleRequest<{ items: { key: string }[] }>('GET', '/api/v1/review/proposals', {
        query: { target, state: 'pending', limit: 200 },
        signal,
      }),
  });

/** One review proposal in full, for the CRM's renderers of `crm.field`, `crm.deal_close` and `crm.create`. */
export const proposalQuery = (key: string) =>
  auxQueryOptions<ProposalView>({
    module: 'crm',
    name: 'proposal',
    params: key,
    fetch: (signal) =>
      moduleRequest<ProposalView>('GET', '/api/v1/review/proposals/{key}', {
        pathParams: { key },
        signal,
      }),
  });

/** The query keys `hooks/useCrmLive.ts` invalidates on a deal or company change. */
export const CRM_AUX = [
  'pipelines',
  'board',
  'board-column',
  'timeline',
  'suggestions',
  'pipeline',
  'company-rows',
  'person-rows',
  'signals',
  'signal-count',
  'revenue',
  'accounts',
  'merge-preview',
] as const;

/**
 * What a write to `refs` may have changed: the entities themselves, whoever reads them (the Merges
 * section reads a contact through the shell), and the lists and auxiliary reads of the CRM.
 */
export function invalidateCrm(refs: readonly string[] = []): Promise<void> {
  const affected = new Set(refs);
  return invalidateQueries({
    predicate: (query) => {
      const key = parseQueryKey(query.queryKey);
      if (key?.kind === 'entity') return affected.has(key.ref);
      if (key?.module !== 'crm') return false;
      // The watch lists of `useCrmLive` are what triggers this; refreshing them again would loop.
      if (key.kind === 'list')
        return (key.params as { watch?: boolean } | undefined)?.watch !== true;
      return (CRM_AUX as readonly string[]).includes(key.name);
    },
  });
}

/**
 * What `hooks/useCrmLive.ts` refreshes when a watch list moved: the auxiliary reads and the lists
 * of the other collections. A frame on `collection:deals` or `collection:companies` already
 * invalidated the lists of that collection (`realtime/attach.ts`), so `changed` names them and
 * they are not refreshed twice. Watch lists and entities are left alone.
 */
export function invalidateCrmLive(changed: readonly string[]): Promise<void> {
  return invalidateQueries({
    predicate: (query) => {
      const key = parseQueryKey(query.queryKey);
      if (key?.module !== 'crm' || key.kind === 'entity') return false;
      if (key.kind === 'list') {
        if ((key.params as { watch?: boolean } | undefined)?.watch === true) return false;
        return !changed.includes(key.collection);
      }
      return (CRM_AUX as readonly string[]).includes(key.name);
    },
  });
}

// ---- merge (CC6) -------------------------------------------------------------------------

/** What merging `key` into `into` would do (admin only; a person's also needs `crm.pii`). */
export const companyMergePreviewQuery = (key: string, into: string) =>
  auxQueryOptions<MergePreview>({
    module: 'crm',
    name: 'merge-preview',
    params: { kind: 'company', key, into },
    fetch: (signal) =>
      moduleRequest<MergePreview>('GET', '/api/v1/companies/{key}/merge-preview', {
        pathParams: { key },
        query: { into },
        signal,
      }),
  });

export const personMergePreviewQuery = (key: string, into: string) =>
  auxQueryOptions<MergePreview>({
    module: 'crm',
    name: 'merge-preview',
    params: { kind: 'person', key, into },
    fetch: (signal) =>
      moduleRequest<MergePreview>('GET', '/api/v1/people/{key}/merge-preview', {
        pathParams: { key },
        query: { into },
        signal,
      }),
  });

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

function send<T>(
  method: HttpMethod,
  path: PlatformPath,
  o: Send = {},
): Promise<FetchResultLike<T>> {
  return guardedMutationFn(() =>
    moduleRequest<T>(method, path, {
      ...(o.pathParams === undefined ? {} : { pathParams: o.pathParams }),
      ...(o.query === undefined ? {} : { query: o.query }),
      ...(o.body === undefined ? {} : { body: o.body }),
      ...(o.version === undefined ? {} : { ifMatch: ifMatch(o.version) }),
      idempotencyKey: o.key ?? newIdempotencyKey(),
    }),
  )(undefined);
}

/** A write: unwrapped, with the affected reads invalidated even when it fails (a 409 shows fresh data). */
async function command<T>(
  method: HttpMethod,
  path: PlatformPath,
  refs: readonly string[],
  o: Send = {},
): Promise<T> {
  try {
    return unwrap(await send<T>(method, path, o));
  } finally {
    await invalidateCrm(refs);
  }
}

/** The key (`D-n`, `C-n`) a `409` names in its `existing` extension, if any. */
export function existingOf(error: ApiError | undefined | null): string | undefined {
  const value = (error?.problem as { existing?: unknown } | undefined)?.existing;
  return typeof value === 'string' ? value : undefined;
}

/** Deals: the version is the card's `version`, sent as `If-Match`. */
export const moveDeal = (deal: string, body: MoveDeal, version?: number, key?: string) =>
  command<Deal>('POST', '/api/v1/deals/{key}:move', [deal], {
    pathParams: { key: deal },
    body,
    version,
    key,
  });
export const closeDeal = (deal: string, body: CloseDeal, version?: number, key?: string) =>
  command<Deal>('POST', '/api/v1/deals/{key}:close', [deal], {
    pathParams: { key: deal },
    body,
    version,
    key,
  });
/** A closed card dropped on an open column; a `409` carries `existing`. */
export const reopenDeal = (deal: string, body: ReopenDeal, version?: number, key?: string) =>
  command<Deal>('POST', '/api/v1/deals/{key}:reopen', [deal], {
    pathParams: { key: deal },
    body,
    version,
    key,
  });
export const patchDeal = (deal: string, body: DealPatch, version?: number, key?: string) =>
  command<Deal>('PATCH', '/api/v1/deals/{key}', [deal], {
    pathParams: { key: deal },
    body,
    version,
    key,
  });
export const setNextAction = (deal: string, body: SetNextAction, key?: string) =>
  command<Deal>('POST', '/api/v1/deals/{key}:setNextAction', [deal], {
    pathParams: { key: deal },
    body,
    key,
  });

/** "Done" on the next action completes its task through Tasks; the CRM mirror clears the action. */
export const completeNextAction = (task: string, deal: string, key?: string) =>
  command<unknown>('PATCH', '/api/v1/tasks/{key}', [deal], {
    pathParams: { key: task },
    body: { status: 'done' },
    key,
  });

export const patchCompany = (company: string, body: CompanyPatch, version?: number, key?: string) =>
  command<Company>('PATCH', '/api/v1/companies/{key}', [company], {
    pathParams: { key: company },
    body,
    version,
    key,
  });
/** New company: a `409` carries `existing` (the company holding the domain). */
export const createCompany = (body: CreateCompany, key?: string) =>
  command<Company>('POST', '/api/v1/companies', [], { body: { ...body, ...projectScope() }, key });
/** New person (standalone): the project is the current one (ADR-0112); a `409` is a held email. */
export const createPerson = (body: CreatePerson, key?: string) =>
  command<Person>('POST', '/api/v1/people', [], { body: { ...body, ...projectScope() }, key });
export const addContact = (company: string, body: AddContact, key?: string) =>
  command<Contact>('POST', '/api/v1/companies/{key}/contacts', [company], {
    pathParams: { key: company },
    body,
    key,
  });
export const patchContact = (company: string, person: string, body: ContactPatch, key?: string) =>
  command<Contact>('PATCH', '/api/v1/companies/{key}/contacts/{person}', [company, person], {
    pathParams: { key: company, person },
    body,
    key,
  });

export const renameStage = async (stage: string, name: string, slug?: string, key?: string) => {
  const project = currentProjectSlug();
  return command<Pipeline>('PATCH', '/api/v1/crm/pipelines/{slug}/stages/{key}', [], {
    pathParams: { slug: slug ?? (await defaultPipelineSlug(undefined, project)), key: stage },
    body: { name },
    key,
    query: clean(scopeOf(project)),
  });
};

export const addSuggestion = (domain: string, body: AddSuggestion = {}, key?: string) =>
  command<Company>('POST', '/api/v1/crm/suggestions/{domain}:add', [], {
    pathParams: { domain },
    body,
    key,
    query: clean(projectScope()),
  });
export const ignoreSuggestion = (domain: string, key?: string) =>
  command<undefined>('POST', '/api/v1/crm/suggestions/{domain}:ignore', [], {
    pathParams: { domain },
    key,
  });

// ---- signals and accounts (CC5b) ---------------------------------------------------------

/** Acknowledging removes "New" from the signal; the board line, the rows and the count follow. */
export const acknowledgeSignal = (id: string, company: string, key?: string) =>
  command<Signal>('POST', '/api/v1/crm/signals/{id}:acknowledge', [company], {
    pathParams: { id },
    key,
  });

/** What a follow-up came to: the signal, or the refusal the screen explains (`409 no_open_deal`). */
export type FollowUpOutcome = { ok: true; signal: Signal } | { ok: false; reason: 'no_open_deal' };

/** Sets the next action of the company's open deal and acknowledges the signal (CRM-FR-30). */
export async function followUpSignal(
  id: string,
  company: string,
  body: FollowUpSignal,
  key?: string,
): Promise<FollowUpOutcome> {
  try {
    return {
      ok: true,
      signal: await command<Signal>('POST', '/api/v1/crm/signals/{id}:followUp', [company], {
        pathParams: { id },
        body,
        key,
      }),
    };
  } catch (error) {
    const failure = toApiError(error);
    if (failure.status === 409 && failure.problem?.reason === 'no_open_deal')
      return { ok: false, reason: 'no_open_deal' };
    throw error;
  }
}

/** By hand: a product account `namespace:id` joins the company (it moves from another one). */
export const linkAccount = (company: string, accountRef: string, key?: string) =>
  command<AccountLink>('POST', '/api/v1/companies/{key}/accounts', [company], {
    pathParams: { key: company },
    body: { account_ref: accountRef },
    key,
  });
export const unlinkAccount = (company: string, accountRef: string, key?: string) =>
  command<undefined>('DELETE', '/api/v1/companies/{key}/accounts/{account_ref}', [company], {
    pathParams: { key: company, account_ref: accountRef },
    key,
  });

// ---- optimistic field edits --------------------------------------------------------------

/** Every field of the three patches: they are sent with `If-Match` (the entity's version). */
const COMPANY_FIELDS = [
  'name',
  'owner_id',
  'relationship',
  'source',
  'status',
  'website',
  'custom',
];
const DEAL_FIELDS = ['owner_id', 'source', 'stage', 'value_cents', 'custom'];
const PERSON_FIELDS = ['full_name', 'emails', 'phone', 'linkedin_url', 'custom'];

const patchOf =
  <E>(path: PlatformPath, ref: string) =>
  (body: Record<string, unknown>, context: PatchContext) =>
    moduleRequest<E>('PATCH', path, {
      pathParams: { key: ref },
      body,
      idempotencyKey: context.idempotencyKey,
      ...(context.ifMatch === undefined ? {} : { ifMatch: context.ifMatch }),
    });

/** Owner, name, source and the profile fields of a company: optimistic, `If-Match` on every write. */
export const useCompanyPatch = (ref: string) =>
  useOptimisticPatch<Company>(ref, {
    module: 'crm',
    collection: 'companies',
    longText: COMPANY_FIELDS,
    patch: patchOf<Company>('/api/v1/companies/{key}', ref),
  });

/** The stage select and owner of a deal (a `stage` puts the deal on top of that open column). */
export const useDealPatch = (ref: string) =>
  useOptimisticPatch<Deal>(ref, {
    module: 'crm',
    collection: 'deals',
    longText: DEAL_FIELDS,
    patch: patchOf<Deal>('/api/v1/deals/{key}', ref),
  });

export const usePersonPatch = (ref: string) =>
  useOptimisticPatch<Person>(ref, {
    module: 'crm',
    collection: 'people',
    longText: PERSON_FIELDS,
    patch: patchOf<Person>('/api/v1/people/{key}', ref),
  });

/** Merges a company (the loser) into `body.into`; answers the survivor. */
export const mergeCompany = (key: string, body: MergeCompany, idempotencyKey?: string) =>
  command<Company>('POST', '/api/v1/companies/{key}:merge', [key, body.into], {
    pathParams: { key },
    body,
    key: idempotencyKey,
  });

/** Merges a person (the loser) into `body.into`; answers the survivor. */
export const mergePerson = (key: string, body: MergePerson, idempotencyKey?: string) =>
  command<Person>('POST', '/api/v1/people/{key}:merge', [key, body.into], {
    pathParams: { key },
    body,
    key: idempotencyKey,
  });
