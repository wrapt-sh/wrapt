import { keepPreviousData, useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { invalidateQueries } from '@/data/bound-queries';
import { isStepUpRequired, StepUpPrompt } from '@/shell/auth/StepUp';
import { ConnectDialog } from '@/shell/integrations/ConnectDialog';
import { catalogQuery } from '@/shell/integrations/queries';
import { resourcesQuery } from '@/shell/projects/admin/queries';
import { bindResource, unbindResource } from '@/shell/projects/admin/requests';
import { REPO_SEARCH_DELAY_MS, useDebounced } from '@/shell/projects/admin/use-debounced';
import { useProjectWrite } from '@/shell/projects/admin/use-write';
import { useShellServices } from '@/shell/services';
import { Glyph } from '../look/art';
import { IconBox, Problem, Soft } from '../look/parts';
import type { RepoCandidate } from '../panel-api';
import { SETUP_REPOS_KEY, setupReposQuery } from '../panel-queries';
import { SETUP_PATH } from '../state';

/** What the group says when this server has no GitHub and no allow-list. */
export const REPOS_LATER = "Add repositories later, in the project's settings.";

/** GitHub does not tell names apart by case. */
const sameRepo = (a: string, b: string): boolean => a.toLowerCase() === b.toLowerCase();

const bindingsQuery = (api: Parameters<typeof resourcesQuery>[0], slug: string) =>
  resourcesQuery(api, slug, 'github_repo');

/** How many repositories the project has. */
export function useBoundRepos(slug: string | undefined): number {
  const { api } = useShellServices();
  const bindings = useQuery({ ...bindingsQuery(api, slug ?? ''), enabled: slug !== undefined });
  return bindings.data?.items.length ?? 0;
}

/**
 * The repositories an admin may add (`GET /threads/repos/available`): those of the GitHub
 * connection, searched and in pages, or the server's allow-list. A press adds or removes one at
 * once. Without a GitHub connection, "Connect GitHub" opens the app's own dialog over this
 * screen, when the server has what it needs; otherwise they are added later.
 */
export function ProjectRepositories({ slug, labelledBy }: { slug: string; labelledBy: string }) {
  const { api } = useShellServices();
  const [text, setText] = useState('');
  const [connecting, setConnecting] = useState(false);
  const q = useDebounced(text.trim(), REPO_SEARCH_DELAY_MS);
  const options = useInfiniteQuery({
    ...setupReposQuery(api, slug, q),
    retry: false,
    placeholderData: keepPreviousData,
  });
  const catalog = useQuery({ ...catalogQuery(api), retry: false });
  const bindings = useQuery(bindingsQuery(api, slug));
  const bindingOf = (repo: string) =>
    bindings.data?.items.find((binding) => sameRepo(binding.external_id, repo));
  const refresh = () =>
    Promise.all([
      invalidateQueries({ queryKey: SETUP_REPOS_KEY }),
      invalidateQueries({ queryKey: bindingsQuery(api, slug).queryKey }),
    ]);
  const write = useProjectWrite(
    'update the repositories',
    async (option: RepoCandidate): Promise<void> => {
      const binding = bindingOf(option.repo);
      if (binding !== undefined) {
        await unbindResource(api, slug, binding.id);
        return;
      }
      await bindResource(api, slug, {
        kind: 'github_repo',
        external_id: option.repo,
        ...(option.connection_id === null ? {} : { connection_id: option.connection_id }),
        config: { base_branch: option.default_branch ?? 'main' },
      });
    },
    async () => {
      await refresh();
    },
  );

  if (options.isPending) return <p className="ob3-hint">Loading repositories…</p>;
  if (options.isError) {
    return (
      <div className="ob3-btns">
        <span className="ob3-hint">The repositories could not be loaded.</span>
        <Soft
          onClick={() => {
            void options.refetch();
          }}
        >
          Try again
        </Soft>
      </div>
    );
  }

  const pages = options.data.pages;
  const connected = pages[0]?.source === 'github';
  const list = pages.flatMap((page) => page.items);
  const github = catalog.data?.find((entry) => entry.id === 'github' && entry.configured);
  if (!connected && github === undefined && list.length === 0) {
    return <p className="ob3-hint">{REPOS_LATER}</p>;
  }
  return (
    <div className="ob3-repos" role="group" aria-labelledby={labelledBy}>
      {connected || github === undefined ? null : (
        <div className="ob3-list">
          <div className="ob3-lrow">
            <IconBox name="repo" />
            <span className="ob3-lt">
              <b>GitHub</b>
              <span>Pick from your repositories</span>
            </span>
            <Soft
              strong
              onClick={() => {
                setConnecting(true);
              }}
            >
              Connect GitHub
            </Soft>
          </div>
        </div>
      )}
      {connected ? (
        <input
          type="search"
          className="input"
          aria-label="Search repositories"
          placeholder="Search your GitHub repositories"
          autoComplete="off"
          value={text}
          onKeyDown={(event) => {
            // Enter searches; it must not send the form this field stands in.
            if (event.key === 'Enter') event.preventDefault();
          }}
          onChange={(event) => {
            setText(event.target.value);
          }}
        />
      ) : null}
      {list.length > 0 ? (
        <div className="ob3-chips two scroll">
          {list.map((option) => {
            const on = bindingOf(option.repo) !== undefined;
            return (
              <button
                key={option.repo}
                type="button"
                className="ob3-chip"
                aria-pressed={on}
                disabled={write.pending || bindings.data === undefined}
                title={
                  option.private === null
                    ? option.repo
                    : `${option.repo} · ${option.private ? 'Private' : 'Public'}`
                }
                onClick={() => {
                  write.run(option);
                }}
              >
                <span className="ob3-ci">
                  <Glyph name={on ? 'check' : 'repo'} />
                </span>
                <span className="ob3-cl mono">{option.repo}</span>
              </button>
            );
          })}
        </div>
      ) : connected ? (
        <p className="ob3-hint">No repository matches.</p>
      ) : null}
      {options.hasNextPage ? (
        <div className="ob3-btns">
          <Soft
            disabled={options.isFetchingNextPage}
            onClick={() => {
              void options.fetchNextPage();
            }}
          >
            Load more
          </Soft>
        </div>
      ) : null}
      {write.error === undefined ? null : isStepUpRequired(write.rawError) ? (
        <StepUpPrompt returnTo={SETUP_PATH} />
      ) : (
        <Problem>{write.error}</Problem>
      )}
      {connecting && github !== undefined ? (
        <ConnectDialog
          entry={github}
          mode="connect"
          scope="org"
          onClose={() => {
            setConnecting(false);
            void refresh();
          }}
        />
      ) : null}
    </div>
  );
}
