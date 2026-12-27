import type { Paths } from '@wrapt/api-client/client';
import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { auxQueryOptions, currentProjectSlug, listQueryOptions, moduleRequest } from '@/shell/sdk';
import type {
  CreateLoopBody,
  CreatedLoop,
  EffectiveAccess,
  FreezeResult,
  Loop,
  LoopDefinition,
  LoopPage,
  LoopVersion,
  PageSnapshot,
  PauseLoopBody,
  PluginToolListing,
  PreviewScheduleBody,
  ReviewItem,
  Run,
  RunLoopBody,
  RunLogEntry,
  RunPage,
  SchedulePreview,
  StartedRun,
  TemplateInfo,
  UpdateLoopBody,
  VersionSummary,
} from './types';

/*
 * Every request goes through the SDK's `moduleRequest` (the shell's transport: `Harness-Client`,
 * the CSRF header, an `Idempotency-Key` on writes, the shared 401 handling). Loop writes send
 * `If-Match: "<loop.version>"`; run starts and cancels send none (D4).
 */

export { loopEntityQuery, loopQuery, runEntityQuery, toLoopEntity, toRunEntity } from './api';

const ifMatch = (version: number): string => `"${String(version)}"`;

/** The most loops the list asks for; more shows "Showing 200 of N" (D4). */
export const LOOP_LIST_LIMIT = 200;
/** Runs per page of the history. */
export const RUN_PAGE_LIMIT = 20;
/** Log entries per read of a run's log; a full read means there may be more. */
export const RUN_LOG_PAGE = 100;

/** Holds a page under `page`: its rows are then never offered to the write ledger (D4). */
export const toPageSnapshot = <P>(page: P): PageSnapshot<P> => ({ page });
const pageOf = <P>(snapshot: PageSnapshot<P>): P => snapshot.page;

/** `{ project }` when the shell knows a project (PRD-14), else nothing: the key then stays as it was. */
const inProject = (project: string | undefined): { project?: string } =>
  project === undefined ? {} : { project };

/**
 * `['loops', 'list', 'loops', {}]`: `GET /api/v1/loops` (collection:loops). With a `project` (the
 * current project's slug) it is that project's loops, and the key carries it.
 */
export const loopListQuery = (project?: string) => {
  const options = listQueryOptions<PageSnapshot<LoopPage>>({
    module: 'loops',
    collection: 'loops',
    params: { ...inProject(project) },
    fetch: async (signal) => {
      const r = await moduleRequest<LoopPage>('GET', '/api/v1/loops', {
        query: { limit: LOOP_LIST_LIMIT, include_total: 'true', ...inProject(project) },
        signal,
      });
      return { ...r, data: r.data === undefined ? undefined : toPageSnapshot(r.data) };
    },
  });
  return { ...options, select: pageOf<LoopPage> };
};

/**
 * `['loops', 'list', 'loop_runs', {scope: 'activity'}]`: the list page again, but in collection
 * `loop_runs`, so a run change of ANY loop refetches it. The server tells runs only on that
 * collection; comparing this page's last runs is how the list, counts and grouping notice a run
 * of a loop that is not open.
 */
export const loopActivityQuery = (project?: string) => {
  const options = listQueryOptions<PageSnapshot<LoopPage>>({
    module: 'loops',
    collection: 'loop_runs',
    params: { scope: 'activity', ...inProject(project) },
    fetch: async (signal) => {
      const r = await moduleRequest<LoopPage>('GET', '/api/v1/loops', {
        query: { limit: LOOP_LIST_LIMIT, ...inProject(project) },
        signal,
      });
      return { ...r, data: r.data === undefined ? undefined : toPageSnapshot(r.data) };
    },
  });
  return { ...options, select: pageOf<LoopPage> };
};

/**
 * `['loops', 'list', 'loop_runs', {key}]`: one page of a loop's runs, newest first. Later pages
 * add the cursor to the key ("Show more"). In collection `loop_runs`, so a `loops.run.*` change
 * frame refetches it.
 */
export const loopRunsQuery = (key: string, cursor?: string) => {
  const options = listQueryOptions<PageSnapshot<RunPage>>({
    module: 'loops',
    collection: 'loop_runs',
    params: cursor === undefined ? { key } : { key, cursor },
    fetch: async (signal) => {
      const r = await moduleRequest<RunPage>('GET', '/api/v1/loops/{key}/runs', {
        pathParams: { key },
        query: { limit: RUN_PAGE_LIMIT, cursor },
        signal,
      });
      return { ...r, data: r.data === undefined ? undefined : toPageSnapshot(r.data) };
    },
  });
  return { ...options, select: pageOf<RunPage> };
};

/**
 * `['shell', 'list', 'proposals', {loop, view: 'loop'}]`: the loop's outputs waiting for review.
 * In the shell scope so the user-topic proposal notices refetch it (D8).
 */
export const loopReviewsQuery = (key: string) =>
  listQueryOptions<{ items: ReviewItem[] }>({
    module: 'shell',
    collection: 'proposals',
    params: { loop: key, view: 'loop' },
    fetch: (signal) =>
      moduleRequest<{ items: ReviewItem[] }>('GET', '/api/v1/loops/{key}/reviews', {
        pathParams: { key },
        signal,
      }),
  });

/** `['loops', 'aux', 'templates']`. */
export const templatesQuery = () =>
  auxQueryOptions<{ items: TemplateInfo[] }>({
    module: 'loops',
    name: 'templates',
    fetch: (signal) =>
      moduleRequest<{ items: TemplateInfo[] }>('GET', '/api/v1/loop-templates', { signal }),
  });

/**
 * `['loops', 'aux', 'plugin-tools']`: the tools of the enabled service plugins a loop may declare
 * (PL8-4 D6).
 */
export const pluginToolsQuery = () =>
  auxQueryOptions<PluginToolListing>({
    module: 'loops',
    name: 'plugin-tools',
    fetch: (signal) =>
      moduleRequest<PluginToolListing>('GET', '/api/v1/loops/plugin-tools', {
        signal,
      }),
  });

/** `['loops', 'aux', 'schedule-preview', {cron, timezone}]`: the next five fires of a cron pattern. */
export const schedulePreviewQuery = (cron: string, timezone: string) =>
  auxQueryOptions<SchedulePreview>({
    module: 'loops',
    name: 'schedule-preview',
    params: { cron, timezone },
    fetch: (signal) =>
      moduleRequest<SchedulePreview>('POST', '/api/v1/loops:previewSchedule', {
        body: { cron, timezone },
        signal,
      }),
  });

/** `['loops', 'aux', 'versions', key]`. */
export const versionsQuery = (key: string) =>
  auxQueryOptions<{ items: VersionSummary[] }>({
    module: 'loops',
    name: 'versions',
    params: key,
    fetch: (signal) =>
      moduleRequest<{ items: VersionSummary[] }>('GET', '/api/v1/loops/{key}/versions', {
        pathParams: { key },
        signal,
      }),
  });

/** `['loops', 'aux', 'version', {key, version}]`. */
export const versionQuery = (key: string, version: number) =>
  auxQueryOptions<LoopVersion>({
    module: 'loops',
    name: 'version',
    params: { key, version },
    fetch: (signal) =>
      moduleRequest<LoopVersion>('GET', '/api/v1/loops/{key}/versions/{n}', {
        pathParams: { key, n: String(version) },
        signal,
      }),
  });

/**
 * `['loops', 'aux', 'access', key]`: the access the next publish would grant. It is read again
 * each time (`staleTime` 0, `gcTime` 0); the digest is what a publish confirms.
 */
export const accessQuery = (key: string) => ({
  ...auxQueryOptions<EffectiveAccess>({
    module: 'loops',
    name: 'access',
    params: key,
    fetch: (signal) =>
      moduleRequest<EffectiveAccess>('GET', '/api/v1/loops/{key}/access', {
        pathParams: { key },
        signal,
      }),
  }),
  staleTime: 0,
  gcTime: 0,
});

/** `GET /loops/{key}/access`: read again each time a publish is confirmed (no caching). */
export async function fetchAccess(key: string, signal?: AbortSignal): Promise<EffectiveAccess> {
  return unwrap(
    await moduleRequest<EffectiveAccess>('GET', '/api/v1/loops/{key}/access', {
      pathParams: { key },
      signal,
    }),
  );
}

/** `['loops', 'aux', 'run-events', {key, run}]`: the whole log of a run, oldest first. */
export const runEventsQuery = (key: string, run: number) =>
  auxQueryOptions<{ items: RunLogEntry[] }>({
    module: 'loops',
    name: 'run-events',
    params: { key, run },
    fetch: (signal) =>
      moduleRequest<{ items: RunLogEntry[] }>('GET', '/api/v1/loops/{key}/runs/{n}/events', {
        pathParams: { key, n: String(run) },
        query: { limit: RUN_LOG_PAGE },
        signal,
      }),
  });

/** `GET .../events?after_seq=`: one page of the entries after a sequence number. */
export async function fetchRunEventsAfter(
  key: string,
  run: number,
  afterSeq: number,
  signal?: AbortSignal,
): Promise<RunLogEntry[]> {
  const page = unwrap(
    await moduleRequest<{ items: RunLogEntry[] }>('GET', '/api/v1/loops/{key}/runs/{n}/events', {
      pathParams: { key, n: String(run) },
      query: { after_seq: afterSeq, limit: RUN_LOG_PAGE },
      signal,
    }),
  );
  return page.items;
}

/** `POST /api/v1/loops`; one `Idempotency-Key` per user action. */
export async function createLoop(
  body: CreateLoopBody,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<CreatedLoop> {
  // The loop is made in the current project (`project` is the slug; absent: the server's default).
  const project = currentProjectSlug();
  return unwrap(
    await moduleRequest<CreatedLoop>('POST', '/api/v1/loops', {
      body: project === undefined ? body : { ...body, project },
      idempotencyKey,
    }),
  );
}

/** `PATCH /api/v1/loops/{key}` (name, task link, owner for admins). */
export async function updateLoop(
  key: string,
  body: UpdateLoopBody,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Loop> {
  return unwrap(
    await moduleRequest<Loop>('PATCH', '/api/v1/loops/{key}', {
      pathParams: { key },
      body,
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:saveDraft`; `version` is the loop's, the body the full definition. */
export async function saveDraft(
  key: string,
  definition: LoopDefinition,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
  /** Keep plugin tool references the catalog does not have (PL8-4 D8). */
  keepUnavailable = false,
): Promise<LoopVersion> {
  return unwrap(
    await moduleRequest<LoopVersion>('POST', '/api/v1/loops/{key}:saveDraft', {
      pathParams: { key },
      body: keepUnavailable ? { definition, keep_unavailable_plugin_tools: true } : { definition },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:publish {access_digest}` (409 `access_changed` when the access moved). */
export async function publishLoop(
  key: string,
  accessDigest: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Loop> {
  return unwrap(
    await moduleRequest<Loop>('POST', '/api/v1/loops/{key}:publish', {
      pathParams: { key },
      body: { access_digest: accessDigest },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:pause {reason, cancel_running}`. */
export async function pauseLoop(
  key: string,
  body: PauseLoopBody,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Loop> {
  return unwrap(
    await moduleRequest<Loop>('POST', '/api/v1/loops/{key}:pause', {
      pathParams: { key },
      body,
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:resume`. */
export async function resumeLoop(
  key: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Loop> {
  return unwrap(
    await moduleRequest<Loop>('POST', '/api/v1/loops/{key}:resume', {
      pathParams: { key },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:archive`. */
export async function archiveLoop(
  key: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Loop> {
  return unwrap(
    await moduleRequest<Loop>('POST', '/api/v1/loops/{key}:archive', {
      pathParams: { key },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}:run {mode, version}`: 202 with the queued run. No `If-Match`. */
export async function runLoop(
  key: string,
  body: RunLoopBody,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<StartedRun> {
  return unwrap(
    await moduleRequest<StartedRun>('POST', '/api/v1/loops/{key}:run', {
      pathParams: { key },
      body,
      idempotencyKey,
    }),
  );
}

/** `POST .../{key}/runs/{n}:cancel`. */
export async function cancelRun(
  key: string,
  run: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Run> {
  return unwrap(
    await moduleRequest<Run>('POST', '/api/v1/loops/{key}/runs/{n}:cancel', {
      pathParams: { key, n: String(run) },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/loops:previewSchedule`: the next five fires of a cron pattern. */
export async function previewSchedule(
  body: PreviewScheduleBody,
  signal?: AbortSignal,
): Promise<SchedulePreview> {
  return unwrap(
    await moduleRequest<SchedulePreview>('POST', '/api/v1/loops:previewSchedule', {
      body,
      signal,
    }),
  );
}

/** `POST /api/v1/loops:freeze {reason?}` (admin, recent sign-in). */
export async function freezeLoops(
  reason?: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<FreezeResult> {
  return unwrap(
    await moduleRequest<FreezeResult>('POST', '/api/v1/loops:freeze', {
      body: reason === undefined || reason === '' ? {} : { reason },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/loops:unfreeze`. */
export async function unfreezeLoops(
  idempotencyKey: string = newIdempotencyKey(),
): Promise<FreezeResult> {
  return unwrap(
    await moduleRequest<FreezeResult>('POST', '/api/v1/loops:unfreeze', { idempotencyKey }),
  );
}

export type ResolvedRefs =
  Paths['/api/v1/refs:resolve']['get']['responses'][200]['content']['application/json'];

/**
 * `['loops', 'aux', 'ref-titles', refs]`: the titles of entities a screen names by chip (a
 * proposal's target), so the person reads a name and not a key (rule 6). `refs:resolve` answers
 * with the viewer's access; an unreadable ref comes back without a title.
 */
export const refTitlesQuery = (refs: readonly string[]) => {
  const sorted = [...new Set(refs)].sort();
  return {
    ...auxQueryOptions<ResolvedRefs>({
      module: 'loops',
      name: 'ref-titles',
      params: sorted,
      fetch: (signal) =>
        moduleRequest<ResolvedRefs>('GET', '/api/v1/refs:resolve', {
          query: { refs: sorted.join(',') },
          signal,
        }),
    }),
    staleTime: 60_000,
    enabled: sorted.length > 0,
  };
};
