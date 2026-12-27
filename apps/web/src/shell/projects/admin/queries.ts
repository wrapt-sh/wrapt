import type { AdminUser, Page } from '@wrapt/api-client/platform';
import type { FetchResultLike } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions, invalidateQueries } from '@/data/bound-queries';
import { fetchRepoPage, type RepoPage } from '@/shell/setup/panel-api';
import type {
  LibrarySkill,
  ProjectMemberList,
  ProjectModuleList,
  ProjectResourceList,
  RunnerChoices,
  Skillset,
} from '../api';
import { refreshProjects } from '../queries';
import { SKILLSET_PATH } from './requests';

/** Pages of `GET /admin/users` read at most while looking for another active person. */
const MAX_USER_PAGES = 20;

/**
 * `['shell','aux','someone-else',{me}]`: whether anyone but `me` is active in Wrapt. `GET
 * /admin/users` lists every status, so a further page alone proves nothing: the pages are read
 * until another active person is found or the list ends. A list longer than `MAX_USER_PAGES`
 * counts as yes. A failed page is the query's error.
 */
export const someoneElseQuery = (api: PlatformApi, me: string) =>
  auxQueryOptions<boolean>({
    module: 'shell',
    name: 'someone-else',
    params: { me },
    fetch: async (signal): Promise<FetchResultLike<boolean>> => {
      let cursor: string | undefined;
      let response: Response | undefined;
      for (let read = 0; read < MAX_USER_PAGES; read += 1) {
        const sent = await api.request<Page<AdminUser>>('GET', '/api/v1/admin/users', {
          signal,
          query: { cursor, limit: 100 },
        });
        if (sent.error !== undefined || !sent.response.ok || sent.data === undefined) {
          return { error: sent.error, response: sent.response };
        }
        response = sent.response;
        if (sent.data.items.some((u) => u.id !== me && u.status === 'active')) {
          return { data: true, response };
        }
        if (sent.data.next_cursor === null) return { data: false, response };
        cursor = sent.data.next_cursor;
      }
      return { data: true, response: response ?? new Response(null) };
    },
  });

/** `['shell','aux','project-members',{slug}]`: `GET /projects/{slug}/members`. */
export const membersQuery = (api: PlatformApi, slug: string) =>
  auxQueryOptions<ProjectMemberList>({
    module: 'shell',
    name: 'project-members',
    params: { slug },
    fetch: (signal) =>
      api.request<ProjectMemberList>('GET', '/api/v1/projects/{slug}/members', {
        signal,
        pathParams: { slug },
      }),
  });

/** `['shell','aux','project-modules',{slug}]`: every switchable module with its switch. */
export const modulesQuery = (api: PlatformApi, slug: string) =>
  auxQueryOptions<ProjectModuleList>({
    module: 'shell',
    name: 'project-modules',
    params: { slug },
    fetch: (signal) =>
      api.request<ProjectModuleList>('GET', '/api/v1/projects/{slug}/modules', {
        signal,
        pathParams: { slug },
      }),
  });

/** `['shell','aux','project-resources',{slug,kind}]`: the bindings, of one kind or all. */
export const resourcesQuery = (api: PlatformApi, slug: string, kind?: string) =>
  auxQueryOptions<ProjectResourceList>({
    module: 'shell',
    name: 'project-resources',
    params: { slug, kind: kind ?? null },
    fetch: (signal) =>
      api.request<ProjectResourceList>('GET', '/api/v1/projects/{slug}/resources', {
        signal,
        pathParams: { slug },
        ...(kind === undefined ? {} : { query: { kind } }),
      }),
  });

/**
 * `['shell','list','project-repo-picker',{slug,q}]`: `GET /threads/repos/available?project=`, pages of
 * 50 repositories (the GitHub connection's, or the allow-list) narrowed by `q`, with `bound` and
 * `base_branch` marks. Only administrators may read it; the Repos tab then keeps the typed entry.
 */
export const repoPickerQuery = (api: PlatformApi, slug: string, q = '') => ({
  ...infiniteListQueryOptions({
    module: 'shell',
    collection: 'project-repo-picker',
    params: { slug, q },
    initialPageParam: null as string | null,
    fetch: (cursor, signal) => fetchRepoPage(api, slug, q, cursor, signal),
    getNextPageParam: (page: RepoPage) => page.next_cursor ?? undefined,
  }),
  staleTime: 0,
});

/**
 * The repositories the New project dialog offers, before the project exists: the same
 * `GET /threads/repos/available`, with no `project`, so nothing is marked bound.
 */
export const newProjectRepoQuery = (api: PlatformApi, q = '') => ({
  ...infiniteListQueryOptions({
    module: 'shell',
    collection: 'new-project-repo-picker',
    params: { q },
    initialPageParam: null as string | null,
    fetch: (cursor, signal) => fetchRepoPage(api, undefined, q, cursor, signal),
    getNextPageParam: (page: RepoPage) => page.next_cursor ?? undefined,
  }),
  staleTime: 0,
});

/** `['shell','aux','project-skillset',{slug}]`: `GET /threads/skillsets/{project}`. */
export const skillsetQuery = (api: PlatformApi, slug: string) =>
  auxQueryOptions<Skillset>({
    module: 'shell',
    name: 'project-skillset',
    params: { slug },
    fetch: (signal) =>
      api.request<Skillset>('GET', SKILLSET_PATH, { signal, pathParams: { project: slug } }),
  });

/** `['shell','aux','project-skill-library']`: `GET /threads/skills`, the names of the skillset's ids. */
export const skillLibraryQuery = (api: PlatformApi) =>
  auxQueryOptions<LibrarySkill[]>({
    module: 'shell',
    name: 'project-skill-library',
    fetch: (signal) => api.request<LibrarySkill[]>('GET', '/api/v1/threads/skills', { signal }),
  });

/**
 * `['shell','aux','project-runners',{slug}]`: `GET /threads/runners?project=`, the runners the
 * viewer may name and the two defaults that apply (OV4e; the Repos tab's "Runner for threads").
 */
export const runnerChoicesQuery = (api: PlatformApi, slug: string) =>
  auxQueryOptions<RunnerChoices>({
    module: 'shell',
    name: 'project-runners',
    params: { slug },
    fetch: (signal) =>
      api.request<RunnerChoices>('GET', '/api/v1/threads/runners', {
        signal,
        query: { project: slug },
      }),
  });

/** Every read this screen makes about projects: the lists, one project and its parts. */
function isProjectRead(queryKey: readonly unknown[]): boolean {
  const [scope, shape, name] = queryKey;
  return (
    scope === 'shell' &&
    (shape === 'list' || shape === 'aux') &&
    typeof name === 'string' &&
    (name === 'projects' || name.startsWith('project'))
  );
}

/**
 * After a write: the project reads are read again. A change that reaches the bootstrap (modules,
 * members, a rename, a new or archived project) also refreshes the project store, so the switcher
 * and the nav follow without a reload.
 */
export async function refreshProjectData(
  api: PlatformApi,
  options: { bootstrap?: boolean } = {},
): Promise<void> {
  await Promise.all([
    invalidateQueries({ predicate: (query) => isProjectRead(query.queryKey) }),
    options.bootstrap === true ? refreshProjects(api) : Promise.resolve(),
  ]);
}
