import { newIdempotencyKey, parseQueryKey, unwrap } from '@wrapt/api-client/query';
import type { FetchResultLike } from '@wrapt/api-client/query';
import type {
  UploadRequest,
  UploadRequestOptions,
  UploadRequestPath,
} from '@wrapt/api-client/files';
import type { QueryFunctionContext } from '@tanstack/react-query';
import type { Paths } from '@wrapt/api-client/client';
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
  AcceptSuggestion,
  BatchUpdate,
  BatchUpdateResult,
  BuiltInView,
  CodeLink,
  CreateTask,
  DismissSuggestion,
  EditDescription,
  FlatPage,
  GroupedPage,
  GroupKey,
  Label,
  LinkCode,
  MoveTask,
  NewRelation,
  Relation,
  SavedTaskView,
  SetVisibility,
  Task,
  TaskPage,
  TaskPatch,
  TaskQueryRequest,
  TaskType,
} from './types';

const readTask = (ref: string, signal: AbortSignal) =>
  moduleRequest<Task>('GET', '/api/v1/tasks/{key}', { pathParams: { key: ref }, signal });
export const taskFilesRequest: UploadRequest = <T>(
  method: 'GET' | 'POST',
  path: UploadRequestPath,
  options?: UploadRequestOptions,
) =>
  method === 'GET'
    ? moduleRequest<T>(method, path, options)
    : guardedMutationFn(() => moduleRequest<T>(method, path, options))(undefined);

export async function removeTaskFile(
  ref: string,
  id: string,
  key = newIdempotencyKey(),
): Promise<void> {
  try {
    unwrap(
      await guardedMutationFn(() =>
        moduleRequest('DELETE', '/api/v1/files/{id}', {
          pathParams: { id },
          idempotencyKey: key,
        }),
      )(undefined),
    );
  } finally {
    await invalidateTasks([ref]);
  }
}
/*
 * ADR-0112: with isolation on the server wants `project` (the slug) on the project-scoped task
 * endpoints. Each request reads the current project once, so its key and its query agree; the
 * slug is in the keys of the lists and catalogues, so another project's cache is never shown.
 * Without a project (isolation off) nothing is sent and the keys are as they were.
 */
const scopeOf = (project: string | undefined): { project?: string } =>
  project === undefined ? {} : { project };
const keyOf = <P extends object>(
  params: P,
  project: string | undefined,
): P & { project?: string } => (project === undefined ? params : { ...params, project });

const queryTasks = <T = TaskPage>(
  body: TaskQueryRequest,
  signal: AbortSignal,
  project: string | undefined,
) =>
  moduleRequest<T>('POST', '/api/v1/tasks:query', {
    body,
    query: scopeOf(project),
    signal,
  });

type ResolvedRefs =
  Paths['/api/v1/refs:resolve']['get']['responses'][200]['content']['application/json'];
export const parentRefsQuery = (keys: readonly string[]) => {
  const refs = [...new Set(keys)].sort();
  return {
    ...auxQueryOptions<ResolvedRefs>({
      module: 'tasks',
      name: 'parent-refs',
      params: refs,
      fetch: (signal) =>
        moduleRequest<ResolvedRefs>('GET', '/api/v1/refs:resolve', {
          query: { refs: refs.join(',') },
          signal,
        }),
    }),
    staleTime: 60_000,
  };
};

export const taskQuery = (ref: string) =>
  entityQueryOptions<'tasks', Task>({
    module: 'tasks',
    ref,
    fetch: (signal) => readTask(ref, signal),
  });
export const taskListQuery = (params: TaskQueryRequest = {}) => {
  const project = currentProjectSlug();
  return listQueryOptions<TaskPage>({
    module: 'tasks',
    collection: 'tasks',
    params: keyOf(params, project),
    partialRows: true,
    fetch: (signal) => queryTasks(params, signal, project),
  });
};

/** An expanded group reads its own first page, then follows refreshed cursor boundaries. */
export function groupChainQuery(params: TaskQueryRequest, groupKey: GroupKey) {
  const project = currentProjectSlug();
  const options = (cursor: string | null) =>
    listQueryOptions<TaskPage>({
      module: 'tasks',
      collection: 'tasks',
      params: keyOf({ ...params, group_key: groupKey }, project),
      partialRows: true,
      fetch: (signal) =>
        queryTasks(
          {
            ...params,
            ...(params.group_by
              ? {
                  group_by: {
                    ...params.group_by,
                    group_key: groupKey,
                  },
                }
              : {}),
            cursor,
          },
          signal,
          project,
        ),
    });
  return {
    queryKey: options(null).queryKey,
    initialPageParam: null as string | null,
    queryFn: (context: QueryFunctionContext<readonly unknown[], string | null>) =>
      options(context.pageParam).queryFn(context),
    getNextPageParam: (last: TaskPage) =>
      ('groups' in last ? last.groups[0]?.next_cursor : last.next_cursor) ?? undefined,
  };
}

/** Collection changes refresh aggregates even when the task's own version is unchanged. */
export const taskWatchQuery = (ref: string) =>
  listQueryOptions<FlatPage<Task>>({
    module: 'tasks',
    collection: 'tasks',
    params: { task: ref },
    fetch: async (signal) => {
      const result = await readTask(ref, signal);
      return result.data === undefined
        ? { error: result.error, response: result.response }
        : { data: { items: [result.data], next_cursor: null }, response: result.response };
    },
  });
export const subtasksQuery = (ref: string, cursor?: string | null) => {
  const project = currentProjectSlug();
  return listQueryOptions<FlatPage>({
    module: 'tasks',
    collection: 'tasks',
    params: keyOf({ parent: ref, ...(cursor ? { cursor } : {}) }, project),
    partialRows: true,
    fetch: (signal) =>
      queryTasks<FlatPage>(
        {
          filter: { field: 'parent', op: 'eq', value: ref },
          completed_window: 'all',
          limit: 50,
          ...(cursor ? { cursor } : {}),
        },
        signal,
        project,
      ),
  });
};
/** Pull requests and branches linked to a task; a list query so every realtime frame refreshes it. */
export const codeLinksQuery = (ref: string) =>
  listQueryOptions<CodeLink[]>({
    module: 'tasks',
    collection: 'tasks',
    params: { codeLinks: ref },
    fetch: (signal) =>
      moduleRequest<CodeLink[]>('GET', '/api/v1/tasks/{key}/code-links', {
        pathParams: { key: ref },
        signal,
      }),
  });
export const relationsQuery = (ref: string) =>
  listQueryOptions<Relation[]>({
    module: 'tasks',
    collection: 'tasks',
    params: { relations: ref },
    fetch: (signal) =>
      moduleRequest<Relation[]>('GET', '/api/v1/tasks/{key}/relations', {
        pathParams: { key: ref },
        signal,
      }),
  });

export const typesQuery = () => {
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<TaskType[]>({
      module: 'tasks',
      name: 'types',
      ...(project === undefined ? {} : { params: { project } }),
      fetch: (signal) =>
        moduleRequest<TaskType[]>('GET', '/api/v1/tasks/types', {
          query: scopeOf(project),
          signal,
        }),
    }),
    staleTime: 600_000,
  };
};
export const labelsQuery = () => {
  const project = currentProjectSlug();
  return {
    ...auxQueryOptions<Label[]>({
      module: 'tasks',
      name: 'labels',
      ...(project === undefined ? {} : { params: { project } }),
      fetch: (signal) =>
        moduleRequest<Label[]>('GET', '/api/v1/tasks/labels', {
          query: scopeOf(project),
          signal,
        }),
    }),
    staleTime: 300_000,
  };
};
export const builtinViewsQuery = () => ({
  ...auxQueryOptions<BuiltInView[]>({
    module: 'tasks',
    name: 'builtin-views',
    fetch: (signal) => moduleRequest<BuiltInView[]>('GET', '/api/v1/tasks/views', { signal }),
  }),
  staleTime: 300_000,
});
/** Share the shell menu's cache so saves, renames and deletions refresh the selected view. */
export const savedTaskViewsQuery = () =>
  listQueryOptions<FlatPage<SavedTaskView>>({
    module: 'shell',
    collection: 'views',
    params: { collection: 'tasks' },
    fetch: (signal) =>
      moduleRequest<FlatPage<SavedTaskView>>('GET', '/api/v1/views', {
        signal,
        query: { collection: 'tasks' },
      }),
  });
export const typeCountsQuery = (params: TaskQueryRequest = {}) => {
  const project = currentProjectSlug();
  return listQueryOptions<GroupedPage>({
    module: 'tasks',
    collection: 'tasks',
    params: keyOf({ ...params, counts: 'type' }, project),
    partialRows: true,
    fetch: (signal) =>
      queryTasks<GroupedPage>(
        { ...params, include_total: false, group_by: { field: 'type', per_group_limit: 1 } },
        signal,
        project,
      ),
  });
};
export const suggestedCountQuery = () => {
  const project = currentProjectSlug();
  return listQueryOptions<FlatPage>({
    module: 'tasks',
    collection: 'tasks',
    params: keyOf({ counts: 'suggested' }, project),
    partialRows: true,
    fetch: (signal) =>
      queryTasks<FlatPage>(
        {
          filter: { field: 'status', op: 'eq', value: 'suggested' },
          include_suggested: true,
          include_total: true,
          limit: 1,
        },
        signal,
        project,
      ),
  });
};

/** Include both relation endpoints, old/new parents and a suggestion's merge target. */
export function invalidateTasks(refs: readonly string[]): Promise<void> {
  const affected = new Set(refs);
  return invalidateQueries({
    predicate: (query) => {
      const key = parseQueryKey(query.queryKey);
      return (
        key?.module === 'tasks' &&
        ((key.kind === 'entity' && affected.has(key.ref)) ||
          (key.kind === 'list' && key.collection === 'tasks'))
      );
    },
  });
}

function send<T>(
  method: HttpMethod,
  path: PlatformPath,
  ref: string | undefined,
  body: unknown,
  key: string,
  id?: string,
  project?: string,
): Promise<FetchResultLike<T>> {
  return guardedMutationFn(() =>
    moduleRequest<T>(method, path, {
      ...(project === undefined ? {} : { query: { project } }),
      ...(ref === undefined
        ? {}
        : { pathParams: { key: ref, ...(id === undefined ? {} : { id }) } }),
      ...(body === undefined ? {} : { body }),
      idempotencyKey: key,
    }),
  )(undefined);
}

// Raw results for useOptimisticPatch; the hook applies the snapshot and invalidates on settle.
export const patchTask = (ref: string, body: TaskPatch, key = newIdempotencyKey()) =>
  send<Task>('PATCH', '/api/v1/tasks/{key}', ref, body, key);
export const moveTask = (ref: string, body: MoveTask, key = newIdempotencyKey()) =>
  send<Task>('POST', '/api/v1/tasks/{key}:move', ref, body, key);
export const acceptTask = (ref: string, body: AcceptSuggestion, key = newIdempotencyKey()) =>
  send<Task>('POST', '/api/v1/tasks/{key}:accept', ref, body, key);

async function command<T>(
  path: PlatformPath,
  ref: string | undefined,
  body: unknown,
  key: string,
  refs: readonly string[],
  method: HttpMethod = 'POST',
  id?: string,
  project?: string,
): Promise<T> {
  try {
    return unwrap(await send<T>(method, path, ref, body, key, id, project));
  } finally {
    await invalidateTasks(refs);
  }
}
export const createTask = (body: CreateTask, key = newIdempotencyKey()) =>
  command<Task>('/api/v1/tasks', undefined, body, key, [], 'POST', undefined, currentProjectSlug());
export const editDescription = (ref: string, body: EditDescription, key = newIdempotencyKey()) =>
  command<Task>('/api/v1/tasks/{key}:editDescription', ref, body, key, [ref]);
export const dismissTask = (ref: string, body: DismissSuggestion, key = newIdempotencyKey()) =>
  command<Task>('/api/v1/tasks/{key}:dismiss', ref, body, key, [
    ref,
    ...(body.merged_into ? [body.merged_into] : []),
  ]);
export const restoreTask = (ref: string, key = newIdempotencyKey()) =>
  command<Task>('/api/v1/tasks/{key}:restore', ref, undefined, key, [ref]);
export const archiveTask = (ref: string, key = newIdempotencyKey()) =>
  command<Task>('/api/v1/tasks/{key}:archive', ref, undefined, key, [ref]);
export const unarchiveTask = (ref: string, key = newIdempotencyKey()) =>
  command<Task>('/api/v1/tasks/{key}:unarchive', ref, undefined, key, [ref]);
export const deleteTask = (ref: string, key = newIdempotencyKey()) =>
  command<undefined>('/api/v1/tasks/{key}', ref, undefined, key, [ref], 'DELETE');
export const setVisibility = (ref: string, body: SetVisibility, key = newIdempotencyKey()) =>
  command<Task>('/api/v1/tasks/{key}:setVisibility', ref, body, key, [ref]);
export const subscribe = (ref: string, key = newIdempotencyKey()) =>
  command<undefined>('/api/v1/tasks/{key}:subscribe', ref, undefined, key, [ref]);
export const unsubscribe = (ref: string, key = newIdempotencyKey()) =>
  command<undefined>('/api/v1/tasks/{key}:unsubscribe', ref, undefined, key, [ref]);
export const addRelation = (ref: string, body: NewRelation, key = newIdempotencyKey()) =>
  command<Relation>('/api/v1/tasks/{key}/relations', ref, body, key, [ref, body.target]);
export const linkCode = (ref: string, body: LinkCode, key = newIdempotencyKey()) =>
  command<CodeLink>('/api/v1/tasks/{key}/code-links', ref, body, key, [ref]);
export const unlinkCode = (ref: string, id: string, key = newIdempotencyKey()) =>
  command<undefined>(
    '/api/v1/tasks/{key}/code-links/{id}',
    ref,
    undefined,
    key,
    [ref],
    'DELETE',
    id,
  );
export const removeRelation = (
  ref: string,
  id: string,
  key = newIdempotencyKey(),
  otherRef?: string,
) =>
  command<undefined>(
    '/api/v1/tasks/{key}/relations/{id}',
    ref,
    undefined,
    key,
    [ref, ...(otherRef ? [otherRef] : [])],
    'DELETE',
    id,
  );
export const batchUpdate = (body: BatchUpdate, key = newIdempotencyKey()) =>
  command<BatchUpdateResult[]>(
    '/api/v1/tasks:batchUpdate',
    undefined,
    body,
    key,
    body.items.map((item) => item.key),
  );
export async function createLabel(
  body: { name: string; color?: string },
  key = newIdempotencyKey(),
): Promise<Label> {
  const label = unwrap(
    await send<Label>(
      'POST',
      '/api/v1/tasks/labels',
      undefined,
      body,
      key,
      undefined,
      currentProjectSlug(),
    ),
  );
  await invalidateQueries({ queryKey: labelsQuery().queryKey, exact: true });
  return label;
}

type FavouritesBody =
  Paths['/api/v1/tasks:favourites']['get']['responses'][200]['content']['application/json'];
/** The caller's favourite task keys, most recently favourited first. */
export const favouritesQuery = () => ({
  ...auxQueryOptions<FavouritesBody>({
    module: 'tasks',
    name: 'favourites',
    fetch: (signal) => moduleRequest<FavouritesBody>('GET', '/api/v1/tasks:favourites', { signal }),
  }),
  staleTime: 60_000,
});
async function setFavourite(path: PlatformPath, ref: string, key: string): Promise<void> {
  try {
    unwrap(await send<undefined>('POST', path, ref, undefined, key));
  } finally {
    await invalidateQueries({ queryKey: favouritesQuery().queryKey, exact: true });
  }
}
export const favouriteTask = (ref: string, key = newIdempotencyKey()) =>
  setFavourite('/api/v1/tasks/{key}:favourite', ref, key);
export const unfavouriteTask = (ref: string, key = newIdempotencyKey()) =>
  setFavourite('/api/v1/tasks/{key}:unfavourite', ref, key);
