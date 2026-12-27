import type { Paths } from '@wrapt/api-client/client';
import { unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';

// Indexed through the exported Paths: these are the generated schema DTOs, without copies.
type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

export type WorkspaceProject = Json<Paths['/api/v1/projects/{slug}']['get']['responses'][200]>;
export type ProjectList = Json<Paths['/api/v1/projects']['get']['responses'][200]>;
export type ProjectListEntry = ProjectList['items'][number];
export type ProjectMemberList = Json<
  Paths['/api/v1/projects/{slug}/members']['get']['responses'][200]
>;
export type ProjectMember = ProjectMemberList['items'][number];
export type ProjectModuleList = Json<
  Paths['/api/v1/projects/{slug}/modules']['get']['responses'][200]
>;
export type ProjectModuleState = ProjectModuleList['items'][number];
export type ProjectResourceList = Json<
  Paths['/api/v1/projects/{slug}/resources']['get']['responses'][200]
>;
export type ProjectResourceBinding = ProjectResourceList['items'][number];
export type ProjectRole = ProjectMember['role'];
export type ProjectCreateBody = Json<Paths['/api/v1/projects']['post']['requestBody']>;

/** `GET /projects?scope=all` lists every project including archived ones (workspace admins). */
export type ProjectsScope = 'mine' | 'all';

/** What the guard needs to know about one slug. */
export type ProjectLookup = { kind: 'found'; project: WorkspaceProject } | { kind: 'refused' };

/**
 * `GET /api/v1/projects/{slug}`: the slug, an old slug (it resolves to the current project) or an
 * id. A 403 or 404 is `refused`: the person cannot open it, or there is no such project, which the
 * UI treats the same way (it names nothing). Any other failure is thrown for the route error view.
 */
export async function lookupProject(
  api: Pick<PlatformApi, 'request'>,
  slug: string,
  signal?: AbortSignal,
): Promise<ProjectLookup> {
  const result = await api.request<WorkspaceProject>('GET', '/api/v1/projects/{slug}', {
    pathParams: { slug },
    signal,
  });
  const { status } = result.response;
  if (status === 403 || status === 404) return { kind: 'refused' };
  if (!result.response.ok || result.data === undefined) {
    return unwrapFailure(result);
  }
  return { kind: 'found', project: result.data };
}

/** `unwrap` throws the `ApiError` of a failed result; the type says it never returns. */
function unwrapFailure(result: FetchResultLike<WorkspaceProject>): never {
  unwrap(result);
  throw new Error('Expected a failed result');
}

/**
 * `GET /api/v1/projects/{slug}/modules`: the module switches of one project, as the bootstrap
 * lists them. A failed or malformed read is an empty list (every module reads as on): the guard
 * uses it only to fill the module states of a project that is not in the bootstrap.
 */
export async function lookupProjectModules(
  api: Pick<PlatformApi, 'request'>,
  slug: string,
  signal?: AbortSignal,
): Promise<{ id: string; enabled: boolean }[]> {
  try {
    const result = await api.request<ProjectModuleList>('GET', '/api/v1/projects/{slug}/modules', {
      pathParams: { slug },
      signal,
    });
    const items = result.data?.items;
    if (!result.response.ok || !Array.isArray(items)) return [];
    return items.map((m) => ({ id: m.module, enabled: m.enabled }));
  } catch {
    return [];
  }
}

/*
 * The Threads endpoints the Repos tab calls (PJ5). The shell may not import the Threads module, so
 * their DTOs are named here, from the server's schemas (`Skillset`, `UpdateSkillset`).
 * They are local until the generated client carries the PJ5 fields.
 */

/** One skill of a project's skillset. */
export interface SkillsetSkill {
  id: string;
  name: string;
}

/** `GET|PATCH /threads/skillsets/{project}`: what threads of the project start with. */
export interface Skillset {
  project: { id: string; slug: string; name: string };
  /** The live library skills, in order (at most 20). */
  skills: SkillsetSkill[];
  include_builtins: boolean;
  /** The `If-Match` of the next edit. */
  version: number;
}

/** `PATCH /threads/skillsets/{project}` (a merge patch: absent fields stay). */
export interface SkillsetPatch {
  skills?: string[];
  include_builtins?: boolean;
}

/** A skill of the library (`GET /threads/skills`); a built-in has no id. */
export interface LibrarySkill {
  id?: string | null;
  name: string;
  description?: string;
  source: 'built_in' | 'library';
  latest_version?: number | null;
}

/** The most skills a project's skillset can hold. */
export const SKILLSET_LIMIT = 20;

/*
 * OV4e: the runner choices of project settings (`GET /threads/runners?project=`). The words and
 * the shapes come from the generated client's platform types; the shell keeps its own state words
 * because it may not import a module.
 */
export type {
  RunnerChoices,
  RunnerOption,
  RunnerRef,
  RunnerState,
} from '@wrapt/api-client/platform';
