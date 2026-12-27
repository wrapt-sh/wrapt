import { useQuery, type QueryFunctionContext } from '@tanstack/react-query';
import {
  auxQueryOptions,
  entityQueryOptions,
  listQueryOptions,
  moduleRequest,
  useCurrentProject,
  useCurrentUser,
  type LaunchAvailability,
} from '@/shell/sdk';
import {
  type AgentUnavailable,
  type ApprovalView,
  type ContextRefView,
  type MemberView,
  type PoolBucket,
  type PoolSummary,
  type ConsolePreviewList,
  type ThreadCounts,
  type Thread,
  type ThreadGroup,
  type ThreadOptions,
  type ThreadPage,
} from './types';
import { fetchBranches, type ThreadBranches } from './requests';

/*
 * Every query of the module (AG6b D4). The manifest imports only `threadQuery` and
 * `useLaunchAvailability` (Home's Start a thread, plan E1) from here, so the file stays small:
 * mutations are in `requests.ts`, which only the route chunks load. Keys follow ADR-0021: `['threads', 'entity', ref]`, lists in collection `threads` (so
 * `collection:threads` realtime changes refetch them all), aux as `['threads', 'aux', name, ...]`.
 */

/**
 * `['threads', 'entity', ref]`: `GET /api/v1/threads/{key}`. A step report arrives as
 * `threads.thread.updated` with `changes.steps` (AG6a payloads.rs), which fires `entity:TH-n`, so
 * the live steps need no polling.
 */
export const threadQuery = (ref: string) => ({
  ...entityQueryOptions<'threads', Thread>({
    module: 'threads',
    ref,
    fetch: (signal) =>
      moduleRequest<Thread>('GET', '/api/v1/threads/{key}', { pathParams: { key: ref }, signal }),
  }),
});

export interface ThreadListParams {
  /** Open or finished threads; both when absent. */
  group?: ThreadGroup;
  owner?: string;
  task?: string;
  q?: string;
  limit?: number;
  cursor?: string;
  /** The project's slug (PRD-14): the threads of one project. */
  project?: string;
  /** The agent include-list of the list filter; absent or empty means every agent. */
  agent?: string[];
}

/** How many of a task's threads one page of its agent box reads. */
export const TASK_THREADS_PAGE = 50;

/**
 * The threads that work on `task`, open and finished, newest first, in pages (for
 * `useInfiniteQuery`). They are of every project the person can see: a thread belongs to its task
 * wherever somebody started it. A refresh reads the pages again one after the other, each from the
 * end of the one before, because a cursor is a row and a new thread moves the end of a page.
 */
export function taskThreadsQuery(task: string) {
  const params = { task, limit: TASK_THREADS_PAGE, project: 'all' };
  return {
    queryKey: threadListQuery(params).queryKey,
    initialPageParam: undefined as string | undefined,
    queryFn: (context: QueryFunctionContext<readonly unknown[], string | undefined>) =>
      threadListQuery({
        ...params,
        ...(context.pageParam === undefined ? {} : { cursor: context.pageParam }),
      }).queryFn(context),
    getNextPageParam: (last: ThreadPage) => last.next_cursor ?? undefined,
  };
}

/** The list filter's part of a query: the owner's id and the agent include-list. */
export interface ThreadFilterParams {
  owner?: string | undefined;
  agent?: readonly string[] | undefined;
}

/**
 * `GET /api/v1/threads`: one page. Rows are `ThreadSummary`, a subset of the detail, so the list
 * merges over a cached full `Thread` (`partialRows`) and a newer row refetches the detail (D4
 * "Summary rows"). Each "Show more" page is its own list query (its cursor is in the key).
 */
export const threadListQuery = (params: ThreadListParams) => {
  const keyParams = Object.fromEntries(
    Object.entries(params).filter(([, value]) => value !== undefined),
  ) as unknown as ThreadListParams;
  return listQueryOptions<ThreadPage>({
    module: 'threads',
    collection: 'threads',
    params: keyParams,
    partialRows: true,
    fetch: (signal) =>
      moduleRequest<ThreadPage>('GET', '/api/v1/threads', {
        query: { ...keyParams },
        signal,
      }),
  });
};

/**
 * `['threads', 'aux', 'counts'(, project | { project, owner, agent })]`: the open and finished
 * totals (Sessions tab, Done group, filter popover). Without a filter the key and the request are
 * the plain ones, so the shell's tab counts and Home read the unfiltered totals.
 */
export const countsQuery = (project?: string, filter: ThreadFilterParams = {}) => {
  const agent = filter.agent && filter.agent.length > 0 ? [...filter.agent] : undefined;
  const scoped = {
    ...(project === undefined ? {} : { project }),
    ...(filter.owner === undefined ? {} : { owner: filter.owner }),
    ...(agent === undefined ? {} : { agent }),
  };
  const filtered = filter.owner !== undefined || agent !== undefined;
  return auxQueryOptions<ThreadCounts>({
    module: 'threads',
    name: 'counts',
    ...(filtered ? { params: scoped } : project === undefined ? {} : { params: project }),
    fetch: (signal) =>
      moduleRequest<ThreadCounts>('GET', '/api/v1/threads/counts', {
        ...(Object.keys(scoped).length === 0 ? {} : { query: scoped }),
        signal,
      }),
  });
};

/** `['threads', 'aux', 'options']`: what the start dialog needs. */
export const optionsQuery = () =>
  auxQueryOptions<ThreadOptions>({
    module: 'threads',
    name: 'options',
    fetch: (signal) => moduleRequest<ThreadOptions>('GET', '/api/v1/threads/options', { signal }),
  });

/**
 * Whether the person may start a thread from a box outside Threads (Home's, in the current project;
 * a task's, in `of`, the slug of the task's project) (plan E1, E13; THR-FR-142): the options have
 * loaded and offer an enabled agent (`BY_POLICY`) and the project, and a guest only in a project
 * that binds no repositories. It ships in the manifest (`launch[].useAvailability`), so it reads
 * only the bootstrap and the options query.
 */
export function useLaunchAvailability(of?: string): LaunchAvailability {
  const viewer = useCurrentUser();
  const current = useCurrentProject()?.slug;
  const slug = of ?? current;
  const options = useQuery(optionsQuery());
  // Options read before stay in use when a refresh fails, so the box and its draft stay. Without
  // any, a failed read offers Retry; a read in flight waits.
  const data = options.data;
  if (data === undefined)
    return options.isError && !options.isFetching
      ? {
          available: false,
          reason: 'The thread options could not be read.',
          retry: () => {
            void options.refetch();
          },
        }
      : { available: false, pending: true };
  const projects = data.projects as (ThreadOptions['projects'][number] & {
    slug?: string;
  })[];
  const project = slug === undefined ? undefined : projects.find((p) => p.slug === slug);
  if (slug !== undefined && !project)
    return { available: false, reason: 'This project takes no threads.' };
  if (viewer.role === 'guest' && (project === undefined || project.repos.length > 0))
    return {
      available: false,
      reason: 'A guest starts threads only in a project that binds no repositories.',
    };
  if (
    data.agents.every((agent) => agent.unavailable != null && BY_POLICY.has(agent.unavailable.code))
  )
    return { available: false, reason: 'No agent is enabled.' };
  return { available: true };
}

/**
 * What hides Home's *Start a thread*: an administrator's policy. An agent that is only not
 * connected, signed out or missing on this computer (OS5b-1) keeps the box: its model chip reads
 * *Select model* and a send shows what to connect, as the Threads composer does.
 */
const BY_POLICY: ReadonlySet<AgentUnavailable['code']> = new Set([
  'not_enabled',
  'restricted_data',
]);

/** One reason the managed local runner cannot be switched on (`GET /api/v1/admin/local-runner`). */
export interface LocalRunnerReason {
  code: string;
  message: string;
}

/**
 * `['threads', 'aux', 'local-runner']`: whether "This computer" can run threads, and why not.
 * Administrators only; the composer reads it only for them.
 */
export const localRunnerQuery = () =>
  auxQueryOptions<{ available: boolean; reasons: LocalRunnerReason[] }>({
    module: 'threads',
    name: 'local-runner',
    fetch: (signal) =>
      moduleRequest<{ available: boolean; reasons: LocalRunnerReason[] }>(
        'GET',
        '/api/v1/admin/local-runner',
        { signal },
      ),
  });

/**
 * `['threads', 'aux', 'branches', { project, q }]`: the branch names of the composer's *Branch
 * from* picker (threads-composer TC3): each repo's base branch and the project's thread branches.
 */
export const branchesQuery = (project: string | undefined, q: string) =>
  auxQueryOptions<ThreadBranches>({
    module: 'threads',
    name: 'branches',
    params: { project: project ?? null, q },
    fetch: (signal) => fetchBranches(project, q, signal),
  });

/** `['threads', 'aux', 'pool.buckets']`: the shared accounts. */
export const poolBucketsQuery = () =>
  auxQueryOptions<PoolBucket[]>({
    module: 'threads',
    name: 'pool.buckets',
    fetch: (signal) =>
      moduleRequest<PoolBucket[]>('GET', '/api/v1/threads/pool/buckets', { signal }),
  });

/** `['threads', 'aux', 'pool.summary']`: the module-rail status item and the tab counts. */
export const poolSummaryQuery = () =>
  auxQueryOptions<PoolSummary>({
    module: 'threads',
    name: 'pool.summary',
    fetch: (signal) =>
      moduleRequest<PoolSummary>('GET', '/api/v1/threads/pool/summary', { signal }),
  });

const perThread = <T>(name: string, path: '/approvals' | '/members' | '/context' | '/previews') => {
  const route = `/api/v1/threads/{key}${path}` as const;
  return (ref: string) =>
    auxQueryOptions<T>({
      module: 'threads',
      name,
      params: ref,
      fetch: (signal) => moduleRequest<T>('GET', route, { pathParams: { key: ref }, signal }),
    });
};

/** `['threads', 'aux', 'approvals', ref]` */
export const approvalsQuery = perThread<ApprovalView[]>('approvals', '/approvals');
/** `['threads', 'aux', 'members', ref]` */
export const membersQuery = perThread<MemberView[]>('members', '/members');
/** `['threads', 'aux', 'context', ref]` */
export const contextQuery = perThread<ContextRefView[]>('context', '/context');
/** `['threads', 'aux', 'previews', ref]`: the ports the machine serves (AG4); a card per port. */
export const previewsQuery = perThread<ConsolePreviewList>('previews', '/previews');
