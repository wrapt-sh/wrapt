import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type {
  DigitalOceanChoices,
  LimaRunnerStatus,
  PooledAcceptance,
  RunnerJoin,
  RunnerList,
  RunnerPairingInstaller,
  RunnerPairingList,
  RunnerServer,
  RunnerServerList,
  RunnerServerOptions,
  ServerDestroyCheck,
  Skill,
  SkillSummary,
  SkillVersionSummary,
} from '@wrapt/api-client/platform';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';

/*
 * The reads of the Admin sections Threads contributes (D11). Keys follow ADR-0021 like the rest of
 * the module: `['threads', 'aux', name, ...]`, so the module's writes refresh them with
 * `refreshThreads`.
 */

export type Setting =
  Paths['/api/v1/admin/settings/{key}']['get']['responses'][200]['content']['application/json'];

/** `GET /api/v1/admin/settings/{key}`: one runtime setting with its version for `If-Match`. */
export const settingQuery = (key: string) =>
  auxQueryOptions<Setting>({
    module: 'threads',
    name: 'admin-setting',
    params: key,
    fetch: (signal) =>
      moduleRequest<Setting>('GET', '/api/v1/admin/settings/{key}', {
        pathParams: { key },
        signal,
      }),
  });

/** A live project and the library skills of its skillset, by name. */
export interface ProjectSkillNames {
  name: string;
  skills: string[];
}

interface WorkspaceProjectList {
  items: { project: { slug: string; name: string }; modules_off: string[] }[];
}

interface ProjectSkillset {
  skills: { name: string }[];
}

/**
 * `GET /api/v1/projects` (the live ones) and `GET /api/v1/threads/skillsets/{project}` for each:
 * what the projects use, so the skill delete dialog can name the ones that lose a skill.
 */
export const projectSkillsQuery = () =>
  auxQueryOptions<ProjectSkillNames[]>({
    module: 'threads',
    name: 'admin-project-skills',
    fetch: async (signal) => {
      const list = unwrap(
        await moduleRequest<WorkspaceProjectList>('GET', '/api/v1/projects', { signal }),
      );
      // A project with Threads off answers 404 `project.module_disabled` and has no skillset to name.
      const on = list.items.filter((entry) => !entry.modules_off.includes('threads'));
      const rows = await Promise.all(
        on.map(async ({ project }) => {
          const set = unwrap(
            await moduleRequest<ProjectSkillset>('GET', '/api/v1/threads/skillsets/{project}', {
              pathParams: { project: project.slug },
              signal,
            }),
          );
          return { name: project.name, skills: set.skills.map((k) => k.name) };
        }),
      );
      // The aux query's `fetch` returns a typed-client result.
      return { data: rows, response: new Response(null, { status: 200 }) };
    },
  });

/** `GET /api/v1/threads/pool/pooled-acceptance`: empty until an admin accepts shared logins. */
export const acceptancesQuery = () =>
  auxQueryOptions<PooledAcceptance[]>({
    module: 'threads',
    name: 'pool.acceptances',
    fetch: (signal) =>
      moduleRequest<PooledAcceptance[]>('GET', '/api/v1/threads/pool/pooled-acceptance', {
        signal,
      }),
  });

/** `GET /api/v1/threads/skills`: the built-in and library skills by name (members read). */
export const skillsQuery = () =>
  auxQueryOptions<SkillSummary[]>({
    module: 'threads',
    name: 'admin-skills',
    fetch: (signal) => moduleRequest<SkillSummary[]>('GET', '/api/v1/threads/skills', { signal }),
  });

/** `GET /api/v1/threads/skills/{id}`: one library skill with the files of its latest version. */
export const skillQuery = (id: string) =>
  auxQueryOptions<Skill>({
    module: 'threads',
    name: 'admin-skill',
    params: id,
    fetch: (signal) =>
      moduleRequest<Skill>('GET', '/api/v1/threads/skills/{id}', { pathParams: { id }, signal }),
  });

/** `GET /api/v1/threads/skills/{id}/versions`: the history, newest first. */
export const skillVersionsQuery = (id: string) =>
  auxQueryOptions<SkillVersionSummary[]>({
    module: 'threads',
    name: 'admin-skill-versions',
    params: id,
    fetch: (signal) =>
      moduleRequest<SkillVersionSummary[]>('GET', '/api/v1/threads/skills/{id}/versions', {
        pathParams: { id },
        signal,
      }),
  });

/** `GET /api/v1/admin/runners`: every runner profile and the instance default (administrators). */
export const runnersQuery = () =>
  auxQueryOptions<RunnerList>({
    module: 'threads',
    name: 'admin-runners',
    fetch: (signal) => moduleRequest<RunnerList>('GET', '/api/v1/admin/runners', { signal }),
  });

/** A live project the runner drawer offers for "Use for project". */
export interface RunnerProject {
  slug: string;
  name: string;
}

/** `GET /api/v1/projects`: the live projects by slug and name. */
export const runnerProjectsQuery = () =>
  auxQueryOptions<RunnerProject[]>({
    module: 'threads',
    name: 'admin-runner-projects',
    fetch: async (signal) => {
      const list = unwrap(
        await moduleRequest<WorkspaceProjectList>('GET', '/api/v1/projects', { signal }),
      );
      const rows = list.items.map(({ project }) => ({ slug: project.slug, name: project.name }));
      // The aux query's `fetch` returns a typed-client result.
      return { data: rows, response: new Response(null, { status: 200 }) };
    },
  });

/** `GET /api/v1/admin/runners/{name}/secrets`: the names set for a profile, never a value. */
export interface RunnerSecretNames {
  names: string[];
}

/** The stored secret names of one runner (administrators); the drawer reads it while open. */
export const runnerSecretNamesQuery = (runner: string) =>
  auxQueryOptions<RunnerSecretNames>({
    module: 'threads',
    name: 'runner-secret-names',
    params: runner,
    fetch: (signal) =>
      moduleRequest<RunnerSecretNames>('GET', '/api/v1/admin/runners/{name}/secrets', {
        pathParams: { name: runner },
        signal,
      }),
  });

/** `GET /api/v1/admin/runner-pairings`: the pending pairings, then the last 50 (administrators). */
export const runnerPairingsQuery = () =>
  auxQueryOptions<RunnerPairingList>({
    module: 'threads',
    name: 'admin-runner-pairings',
    fetch: (signal) =>
      moduleRequest<RunnerPairingList>('GET', '/api/v1/admin/runner-pairings', { signal }),
  });

/** `GET /api/v1/admin/runner-pairing-installer`: the command that installs the runner; `null` until the server has its artifacts. */
export const runnerPairingInstallerQuery = () =>
  auxQueryOptions<RunnerPairingInstaller>({
    module: 'threads',
    name: 'admin-runner-pairing-installer',
    fetch: (signal) =>
      moduleRequest<RunnerPairingInstaller>('GET', '/api/v1/admin/runner-pairing-installer', {
        signal,
      }),
  });

/** `GET /api/v1/admin/runner-servers/options`: the five choices of Add a machine, whether each can be used now, and the DigitalOcean accounts. */
export const runnerServerOptionsQuery = () =>
  auxQueryOptions<RunnerServerOptions>({
    module: 'threads',
    name: 'admin-runner-server-options',
    fetch: (signal) =>
      moduleRequest<RunnerServerOptions>('GET', '/api/v1/admin/runner-servers/options', {
        signal,
      }),
  });

/** `GET /api/v1/admin/runner-pairing-tokens/{id}/join`: where Wrapt's attempt to reach a waiting server stands. */
export const runnerJoinQuery = (id: string) =>
  auxQueryOptions<RunnerJoin>({
    module: 'threads',
    name: 'admin-runner-join',
    params: id,
    fetch: (signal) =>
      moduleRequest<RunnerJoin>('GET', '/api/v1/admin/runner-pairing-tokens/{id}/join', {
        pathParams: { id },
        signal,
      }),
  });

/** `GET /api/v1/admin/runner-servers/digitalocean/choices?connection=`: the regions and sizes the account can use. */
export const digitalOceanChoicesQuery = (connection: string) =>
  auxQueryOptions<DigitalOceanChoices>({
    module: 'threads',
    name: 'admin-runner-do-choices',
    params: connection,
    fetch: (signal) =>
      moduleRequest<DigitalOceanChoices>(
        'GET',
        '/api/v1/admin/runner-servers/digitalocean/choices',
        { query: { connection }, signal },
      ),
  });

/** `GET /api/v1/admin/runner-servers`: the servers not destroyed or released, then the 50 most recent others. */
export const runnerServersQuery = () =>
  auxQueryOptions<RunnerServerList>({
    module: 'threads',
    name: 'admin-runner-servers',
    fetch: (signal) =>
      moduleRequest<RunnerServerList>('GET', '/api/v1/admin/runner-servers', { signal }),
  });

/** `GET /api/v1/admin/runner-servers/{id}`: one server, with where it is in its life and its pairing. */
export const runnerServerQuery = (id: string) =>
  auxQueryOptions<RunnerServer>({
    module: 'threads',
    name: 'admin-runner-server',
    params: id,
    fetch: (signal) =>
      moduleRequest<RunnerServer>('GET', '/api/v1/admin/runner-servers/{id}', {
        pathParams: { id },
        signal,
      }),
  });

/** `GET /api/v1/admin/runner-servers/{id}/destroy-check`: whether the server can be destroyed, and what remains on it. */
export const serverDestroyCheckQuery = (id: string) =>
  auxQueryOptions<ServerDestroyCheck>({
    module: 'threads',
    name: 'admin-runner-server-destroy-check',
    params: id,
    fetch: (signal) =>
      moduleRequest<ServerDestroyCheck>('GET', '/api/v1/admin/runner-servers/{id}/destroy-check', {
        pathParams: { id },
        signal,
      }),
  });

/**
 * `GET /api/v1/admin/lima-runner`: whether a Lima VM can be set up on this computer and where it
 * is (administrators; a member gets 404). Only Admin > Runners reads it; the panel polls it while
 * a setup, a start or a turn-off is under way.
 */
export const limaRunnerQuery = () =>
  auxQueryOptions<LimaRunnerStatus>({
    module: 'threads',
    name: 'admin-lima-runner',
    fetch: (signal) =>
      moduleRequest<LimaRunnerStatus>('GET', '/api/v1/admin/lima-runner', { signal }),
  });
