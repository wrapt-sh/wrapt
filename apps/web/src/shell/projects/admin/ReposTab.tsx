import { Button, Input, Switch } from '@wrapt/ui';
import { keepPreviousData, useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { GitBranch, Plus } from 'lucide-react';
import { useEffect, useId, useState } from 'react';
import { useWriteState } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import type { RepoCandidate } from '@/shell/setup/panel-api';
import type { ProjectResourceBinding, WorkspaceProject } from '../api';
import { refreshProjectData, repoPickerQuery, resourcesQuery } from './queries';
import { RepoSearch } from './RepoSearch';
import { bindResource, setBaseBranch, unbindResource } from './requests';
import { ProjectRunnerPanel } from './ProjectRunnerPanel';
import { SkillsPanel } from './SkillsPanel';
import { ErrorLine, PANEL_FOOT, Panel, SELECT_CLASS, TAG, TH } from './ui';
import { REPO_SEARCH_DELAY_MS, useDebounced } from './use-debounced';
import { useProjectWrite } from './use-write';
import { REPO_FORMAT } from './validate';

const baseBranchOf = (binding: ProjectResourceBinding): string => {
  const value = (binding.config as Record<string, unknown>)['base_branch'];
  return typeof value === 'string' && value !== '' ? value : 'main';
};

/** The mockup's `.ob-chip`: the Public or Private badge of a discovered repository. */
const CHIP =
  'inline-flex h-5 items-center rounded-sm bg-sunken px-2 text-2xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/** The name of a repository the way GitHub compares it: without regard to case. */
const sameRepo = (a: string, b: string): boolean => a.toLowerCase() === b.toLowerCase();

function RepoRow({
  binding,
  slug,
  canEdit,
}: {
  binding: ProjectResourceBinding;
  slug: string;
  canEdit: boolean;
}) {
  const { api } = useShellServices();
  const write = useWriteState();
  const current = baseBranchOf(binding);
  const [draft, setDraft] = useState(current);
  const save = useProjectWrite(
    'save the base branch',
    (branch: string) => setBaseBranch(api, slug, binding, branch),
    () => refreshProjectData(api),
  );
  const remove = useProjectWrite(
    'remove the repo',
    () => unbindResource(api, slug, binding.id),
    () => refreshProjectData(api),
  );
  const dirty = draft.trim() !== current;
  const repo = binding.external_id;
  return (
    <tr className="border-b border-line align-middle last:border-b-0">
      <td className="px-2.5 py-2">
        <span className={TAG}>
          <GitBranch aria-hidden="true" className="size-3" />
          {repo}
        </span>
      </td>
      <td className="px-2.5 py-2">
        {canEdit ? (
          <form
            className="flex items-center gap-1.5"
            onSubmit={(event) => {
              event.preventDefault();
              if (dirty) save.run(draft.trim());
            }}
          >
            <Input
              aria-label={`Base branch of ${repo}`}
              className="h-7 w-45 font-mono"
              value={draft}
              onChange={(event) => {
                setDraft(event.target.value);
              }}
            />
            {dirty && (
              <Button
                type="submit"
                size="sm"
                aria-label={`Save base branch of ${repo}`}
                disabled={write.disabled || save.pending}
              >
                Save
              </Button>
            )}
          </form>
        ) : (
          <span className="font-mono">{current}</span>
        )}
        <ErrorLine>{save.error ?? remove.error}</ErrorLine>
      </td>
      {canEdit ? (
        <td className="px-2.5 py-2 text-right">
          <Button
            size="sm"
            aria-label={`Remove ${repo}`}
            disabled={write.disabled || remove.pending}
            onClick={() => {
              remove.run(undefined);
            }}
          >
            Remove
          </Button>
        </td>
      ) : null}
    </tr>
  );
}

/**
 * The Repos tab (`mockup` `prjRepos`): the project's `github_repo` bindings with the base branch
 * (`PATCH …/resources/{id}`, `If-Match` from the binding's version), add by `owner/name` and
 * remove, then the skills panel and the runner for threads (OV4e). The picker lists the repos an admin may bind
 * (`GET /threads/repos/available?project=`, administrators only). With the GitHub App connected
 * it is a searchable, paged list of the installation's repositories (`prjGhRows`: a switch, a
 * Public or Private badge, the default branch, "Load more") and a switch adds the repo with its
 * default branch as the base branch, or removes it by its binding's id. Without a connection it is
 * the allow-list: the select marks the bound repos and fills the typed entry, and a repo that is
 * not on the list is still typed in as `owner/name`.
 */
export function ReposTab({ project, canEdit }: { project: WorkspaceProject; canEdit: boolean }) {
  const { api } = useShellServices();
  const write = useWriteState();
  const ids = useId();
  const repos = useQuery(resourcesQuery(api, project.slug, 'github_repo'));
  // Project admins who are not workspace admins get 403 here: the picker is then left out.
  const [search, setSearch] = useState('');
  const q = useDebounced(search.trim(), REPO_SEARCH_DELAY_MS);
  const picker = useInfiniteQuery({
    ...repoPickerQuery(api, project.slug, q),
    enabled: canEdit,
    retry: false,
    placeholderData: keepPreviousData,
  });
  // The allow-list picker is one select with no paging controls: read every page of it.
  const { data: pickerData, hasNextPage, isFetchingNextPage, fetchNextPage } = picker;
  const allowListOnly = pickerData?.pages.at(0)?.source === 'allow_list';
  useEffect(() => {
    if (allowListOnly && hasNextPage && !isFetchingNextPage) void fetchNextPage();
  }, [allowListOnly, hasNextPage, isFetchingNextPage, fetchNextPage]);
  const [repo, setRepo] = useState('');
  const [branch, setBranch] = useState('main');
  const [problem, setProblem] = useState<string>();
  const add = useProjectWrite(
    'add the repo',
    (v: { repo: string; branch: string }) =>
      bindResource(api, project.slug, {
        kind: 'github_repo',
        external_id: v.repo,
        config: { base_branch: v.branch },
      }),
    async () => {
      setRepo('');
      setBranch('main');
      await refreshProjectData(api);
    },
  );
  const toggle = useProjectWrite(
    'update the repos',
    async ({ option, on }: { option: RepoCandidate; on: boolean }): Promise<void> => {
      if (on) {
        await bindResource(api, project.slug, {
          kind: 'github_repo',
          external_id: option.repo,
          ...(option.connection_id === null ? {} : { connection_id: option.connection_id }),
          config: { base_branch: option.default_branch ?? 'main' },
        });
        return;
      }
      const binding = repos.data?.items.find((b) => sameRepo(b.external_id, option.repo));
      if (binding !== undefined) await unbindResource(api, project.slug, binding.id);
    },
    () => refreshProjectData(api),
  );
  if (repos.isPending) return <LoadingState label="Loading repos" />;
  if (repos.isError)
    return (
      <ErrorState
        title="Couldn't load the repos"
        onRetry={() => {
          void repos.refetch();
        }}
      />
    );
  const rows = repos.data.items;
  const pages = picker.data?.pages ?? [];
  const github = pages.at(0)?.source === 'github';
  const choices = pages.flatMap((page) => page.items);
  return (
    <div className="flex flex-col gap-4">
      <Panel
        title="Repos"
        aside="A thread started in this project checks out every repo on this list"
      >
        {rows.length > 0 ? (
          <div className="overflow-x-auto px-3.5 pb-3.5">
            <table aria-label="Repos" className="w-full border-collapse text-md">
              <thead>
                <tr className="border-b border-line text-left text-[11.5px] text-fg-3">
                  <th className={TH}>Repo</th>
                  <th className={TH}>Base branch</th>
                  {canEdit ? (
                    <th className="px-2.5 py-1.5">
                      <span className="sr-only">Actions</span>
                    </th>
                  ) : null}
                </tr>
              </thead>
              <tbody>
                {rows.map((binding) => (
                  <RepoRow
                    key={`${binding.id}:${String(binding.version)}`}
                    binding={binding}
                    slug={project.slug}
                    canEdit={canEdit}
                  />
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="px-3.5 pb-3.5 text-md text-fg-3">
            No repos. Threads in this project still have the project’s context.
          </p>
        )}
        {canEdit && !github ? (
          <form
            className={PANEL_FOOT}
            onSubmit={(event) => {
              event.preventDefault();
              const name = repo.trim();
              const base = branch.trim() === '' ? 'main' : branch.trim();
              if (!REPO_FORMAT.test(name)) {
                setProblem('Use owner/name, for example acme/app.');
                return;
              }
              setProblem(undefined);
              add.run({ repo: name, branch: base });
            }}
          >
            {choices.length > 0 ? (
              <select
                aria-label="Pick a repo from the allow-list"
                className={`${SELECT_CLASS} w-auto max-w-60`}
                value=""
                onChange={(event) => {
                  if (event.target.value !== '') setRepo(event.target.value);
                }}
              >
                <option value="">Pick a repo…</option>
                {choices.map((choice) => (
                  <option key={choice.repo} value={choice.repo} disabled={choice.bound}>
                    {choice.bound
                      ? `${choice.repo} (bound, ${choice.base_branch ?? 'main'})`
                      : choice.repo}
                  </option>
                ))}
              </select>
            ) : null}
            <Input
              id={`${ids}-repo`}
              aria-label="Repository (owner/name)"
              placeholder="owner/name"
              className="w-60 font-mono"
              value={repo}
              onChange={(event) => {
                setRepo(event.target.value);
              }}
            />
            <Input
              aria-label="Base branch for the new repo"
              placeholder="main"
              className="w-35 font-mono"
              value={branch}
              onChange={(event) => {
                setBranch(event.target.value);
              }}
            />
            <Button type="submit" disabled={write.disabled || add.pending}>
              <Plus aria-hidden="true" className="size-3.5" />
              Add repo
            </Button>
            <ErrorLine>{problem ?? add.error}</ErrorLine>
          </form>
        ) : null}
      </Panel>
      {canEdit && github ? (
        <Panel
          title="Repositories on GitHub"
          aside="From your GitHub connection. Switch one on to add it with its default branch as the base branch"
        >
          <div className="px-3.5 pb-2.5">
            <RepoSearch value={search} onChange={setSearch} />
          </div>
          {choices.length > 0 ? (
            <div className="overflow-x-auto px-3.5 pb-3.5">
              <table aria-label="Repositories on GitHub" className="w-full border-collapse text-md">
                <tbody>
                  {choices.map((option) => {
                    const bound = rows.some((b) => sameRepo(b.external_id, option.repo));
                    return (
                      <tr
                        key={option.repo}
                        className="border-b border-line align-middle last:border-b-0"
                      >
                        <td className="w-10 px-2.5 py-2">
                          <Switch
                            aria-label={option.repo}
                            checked={bound}
                            disabled={write.disabled || toggle.pending}
                            onCheckedChange={(on) => {
                              toggle.run({ option, on });
                            }}
                          />
                        </td>
                        <td className="px-2.5 py-2 font-mono">{option.repo}</td>
                        <td className="px-2.5 py-2">
                          {option.private === null ? null : (
                            <span className={CHIP}>{option.private ? 'Private' : 'Public'}</span>
                          )}
                        </td>
                        <td className="px-2.5 py-2 font-mono text-fg-3">{option.default_branch}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          ) : (
            <p className="px-3.5 pb-3.5 text-md text-fg-3">No repository matches.</p>
          )}
          {picker.hasNextPage ? (
            <div className={PANEL_FOOT}>
              <Button
                size="sm"
                disabled={picker.isFetchingNextPage}
                onClick={() => {
                  void picker.fetchNextPage();
                }}
              >
                Load more
              </Button>
            </div>
          ) : null}
          <div className="px-3.5 pb-2">
            <ErrorLine>{toggle.error}</ErrorLine>
          </div>
        </Panel>
      ) : null}
      <SkillsPanel project={project} canEdit={canEdit} />
      <ProjectRunnerPanel project={project} />
    </div>
  );
}
