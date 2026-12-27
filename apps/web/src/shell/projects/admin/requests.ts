import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi, PlatformPath } from '@/data/api';
import { writeErrorMessage } from '@/shell/states/write-error';
import type {
  ProjectCreateBody,
  ProjectMember,
  ProjectModuleState,
  ProjectResourceBinding,
  ProjectRole,
  Skillset,
  SkillsetPatch,
  WorkspaceProject,
} from '../api';

/** The `If-Match` of a row version: the ETag the server sends is the quoted number. */
const ifMatch = (version: number): string => `"${String(version)}"`;

export async function createProject(
  api: PlatformApi,
  body: ProjectCreateBody,
  idempotencyKey: string,
): Promise<WorkspaceProject> {
  return unwrap(
    await api.request<WorkspaceProject>('POST', '/api/v1/projects', { body, idempotencyKey }),
  );
}

/** `PATCH /projects/{slug}` (name, address, description) with `If-Match` from the version read. */
export async function patchProject(
  api: PlatformApi,
  project: Pick<WorkspaceProject, 'slug' | 'version'>,
  body: { name?: string; slug?: string; description?: string },
): Promise<WorkspaceProject> {
  return unwrap(
    await api.request<WorkspaceProject>('PATCH', '/api/v1/projects/{slug}', {
      pathParams: { slug: project.slug },
      body,
      ifMatch: ifMatch(project.version),
    }),
  );
}

export async function archiveProject(
  api: PlatformApi,
  slug: string,
  archive: boolean,
): Promise<WorkspaceProject> {
  const path = archive ? '/api/v1/projects/{slug}:archive' : '/api/v1/projects/{slug}:restore';
  return unwrap(await api.request<WorkspaceProject>('POST', path, { pathParams: { slug } }));
}

export async function setModuleEnabled(
  api: PlatformApi,
  slug: string,
  module: string,
  enabled: boolean,
): Promise<ProjectModuleState> {
  const path = enabled
    ? '/api/v1/projects/{slug}/modules/{module}:enable'
    : '/api/v1/projects/{slug}/modules/{module}:disable';
  return unwrap(
    await api.request<ProjectModuleState>('POST', path, { pathParams: { slug, module } }),
  );
}

export async function addMember(
  api: PlatformApi,
  slug: string,
  userId: string,
  role: ProjectRole,
): Promise<ProjectMember> {
  return unwrap(
    await api.request<ProjectMember>('POST', '/api/v1/projects/{slug}/members', {
      pathParams: { slug },
      body: { user_id: userId, role },
    }),
  );
}

export async function setMemberRole(
  api: PlatformApi,
  slug: string,
  userId: string,
  role: ProjectRole,
): Promise<ProjectMember> {
  return unwrap(
    await api.request<ProjectMember>('PATCH', '/api/v1/projects/{slug}/members/{user}', {
      pathParams: { slug, user: userId },
      body: { role },
    }),
  );
}

export async function removeMember(api: PlatformApi, slug: string, userId: string): Promise<void> {
  unwrap(
    await api.request<undefined>('DELETE', '/api/v1/projects/{slug}/members/{user}', {
      pathParams: { slug, user: userId },
    }),
  );
}

export async function bindResource(
  api: PlatformApi,
  slug: string,
  body: {
    kind: string;
    external_id: string;
    label?: string;
    /** The connection the resource is read through (a repository found through the GitHub App). */
    connection_id?: string;
    config?: Record<string, string>;
  },
): Promise<ProjectResourceBinding> {
  return unwrap(
    await api.request<ProjectResourceBinding>('POST', '/api/v1/projects/{slug}/resources', {
      pathParams: { slug },
      body,
    }),
  );
}

/** `PATCH …/resources/{id}`: the base branch is the one editable setting; `If-Match` is its version. */
export async function setBaseBranch(
  api: PlatformApi,
  slug: string,
  binding: Pick<ProjectResourceBinding, 'id' | 'version'>,
  baseBranch: string,
): Promise<ProjectResourceBinding> {
  return unwrap(
    await api.request<ProjectResourceBinding>('PATCH', '/api/v1/projects/{slug}/resources/{id}', {
      pathParams: { slug, id: binding.id },
      body: { config: { base_branch: baseBranch } },
      ifMatch: ifMatch(binding.version),
    }),
  );
}

/**
 * `GET|PATCH /threads/skillsets/{project}`: the skills threads of the project start with. The path
 * is cast until the generated client carries it (PJ5).
 */
export const SKILLSET_PATH = '/api/v1/threads/skillsets/{project}' as PlatformPath;

/**
 * `PATCH /threads/skillsets/{project}` with `If-Match` from the version read. `412` means the
 * skills changed since, `403` that the person may only read them.
 */
export async function saveSkillset(
  api: PlatformApi,
  slug: string,
  version: number,
  body: SkillsetPatch,
): Promise<Skillset> {
  return unwrap(
    await api.request<Skillset>('PATCH', SKILLSET_PATH, {
      pathParams: { project: slug },
      body,
      ifMatch: ifMatch(version),
    }),
  );
}

/**
 * `POST /admin/runners:setProjectDefault` (workspace administrators): the project's default runner
 * by slug; `null` removes it, so the instance default applies (OV4e).
 */
export async function setProjectRunner(
  api: PlatformApi,
  slug: string,
  name: string | null,
): Promise<{ name: string | null }> {
  return unwrap(
    await api.request<{ name: string | null }>('POST', '/api/v1/admin/runners:setProjectDefault', {
      body: { project: slug, name },
      idempotencyKey: newIdempotencyKey(),
    }),
  );
}

export async function unbindResource(api: PlatformApi, slug: string, id: string): Promise<void> {
  unwrap(
    await api.request<undefined>('DELETE', '/api/v1/projects/{slug}/resources/{id}', {
      pathParams: { slug, id },
    }),
  );
}

/** The problem codes of an error: the `code` and the module's own `module_code`. */
export function problemCodes(error: unknown): string[] {
  if (!(error instanceof ApiError)) return [];
  const problem = error.problem as unknown as Record<string, unknown> | undefined;
  const moduleCode = problem?.['module_code'];
  return [error.code, typeof moduleCode === 'string' ? moduleCode : undefined].filter(
    (code): code is string => code !== undefined,
  );
}

/** Whether an error carries one of the given problem codes. */
export function hasProblem(error: unknown, ...codes: string[]): boolean {
  const own = problemCodes(error);
  return codes.some((code) => own.includes(code));
}

/**
 * A sentence for a failed write of the project screens. The server's own words are used where a
 * rule failed (taken name, reserved address, already bound, isolation off); the last-admin rule
 * and the guards have their own copy.
 */
export function projectErrorMessage(error: unknown, action: string): string {
  if (hasProblem(error, 'projects.last_admin'))
    return 'A project needs at least one admin. Make someone else an admin first.';
  if (error instanceof ApiError) {
    const problem = error.problem as unknown as Record<string, unknown> | undefined;
    const detail = typeof problem?.['detail'] === 'string' ? problem['detail'] : undefined;
    const title = typeof problem?.['title'] === 'string' ? problem['title'] : undefined;
    const errors = problem?.['errors'];
    const first = Array.isArray(errors)
      ? (errors[0] as { message?: unknown } | undefined)
      : undefined;
    const message = typeof first?.message === 'string' ? first.message : undefined;
    if (hasProblem(error, 'projects.isolation_off')) {
      return 'Projects are still being prepared for this workspace.';
    }
    if (error.kind === 'conflict' || error.kind === 'validation')
      return message ?? detail ?? title ?? writeErrorMessage(error, action);
  }
  return writeErrorMessage(error, action);
}
