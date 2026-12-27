import { cn, Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useQueryClient } from '@tanstack/react-query';
import { FileDiff } from 'lucide-react';
import { threadQuery } from '../api';
import type { GitRepoStatus, ThreadGit } from '../types';
import { CHIP } from './HeaderChips';

/**
 * The chip keeps its sunken background when hovered, focused or open and marks those states with
 * a stronger ring instead: on the hover background the green and red counts fall below 4.5:1 in
 * the light theme (4.19:1 and 4.43:1), where the mockup's `.th-dirty:hover` changes the background.
 */
const OPEN_ON_SUNKEN =
  'hover:bg-sunken hover:shadow-[inset_0_0_0_1px_var(--line-2)] focus-visible:bg-sunken data-popup-open:bg-sunken data-popup-open:text-fg data-popup-open:shadow-[inset_0_0_0_1px_var(--line-2)]';

/** U+2212, the mockup's minus for deletions. */
const MINUS = '−';

const sum = (repos: GitRepoStatus[], pick: (repo: GitRepoStatus) => number) =>
  repos.reduce((total, repo) => total + pick(repo), 0);

function Counts({ additions, deletions }: { additions: number; deletions: number }) {
  return (
    <>
      <span className="text-good-ink tabular-nums">+{additions}</span>
      <span className="text-bad-ink tabular-nums">
        {MINUS}
        {deletions}
      </span>
    </>
  );
}

/**
 * The changes chip (mockup `changesChip`, TC8): "n files +a −d" over the uncommitted changes of
 * every repo of the thread, hidden on a clean tree. The totals follow `Thread.git`, which live
 * updates keep fresh; the popover lists the files per repo and refetches the thread when it opens
 * so the list is current. File rows are not controls: the product has no diff viewer. The query
 * client is only needed once there is something to show, so a clean header renders without one.
 */
export function ChangesChip({
  threadKey,
  git,
}: {
  threadKey: string;
  git: ThreadGit | null | undefined;
}) {
  const repos = git?.repos ?? [];
  const files = sum(repos, (repo) => repo.files_changed);
  if (files === 0) return null;
  return <ChangesPopover threadKey={threadKey} repos={repos} files={files} />;
}

function ChangesPopover({
  threadKey,
  repos,
  files,
}: {
  threadKey: string;
  repos: GitRepoStatus[];
  files: number;
}) {
  const queryClient = useQueryClient();
  const changed = repos.filter((repo) => repo.files_changed > 0);
  const several = changed.length > 1;
  return (
    <Popover
      onOpenChange={(open) => {
        if (open) void queryClient.invalidateQueries({ queryKey: threadQuery(threadKey).queryKey });
      }}
    >
      <PopoverTrigger
        title="Uncommitted changes"
        className={cn(CHIP, OPEN_ON_SUNKEN, 'flex-none cursor-pointer')}
      >
        <Icon icon={FileDiff} size={12} className="flex-none" />
        <span>
          {files} {files === 1 ? 'file' : 'files'}
        </span>
        <Counts
          additions={sum(repos, (repo) => repo.additions)}
          deletions={sum(repos, (repo) => repo.deletions)}
        />
      </PopoverTrigger>
      <PopoverContent
        align="end"
        aria-label="Uncommitted changes"
        className="max-h-[min(560px,70vh)] w-85 gap-0.5 p-1.5 text-md"
      >
        <div className="px-2 pt-1.5 pb-1 text-xs font-medium text-fg-3">Uncommitted changes</div>
        {/* The list scrolls between the title and the footer (mockup `.thp`: at most
            min(560px, 70vh)); it takes focus so the keyboard can scroll it too. */}
        <div
          role="group"
          aria-label="Changed files"
          // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrollable region must be reachable by keyboard (axe scrollable-region-focusable)
          tabIndex={0}
          className="-mx-1 flex min-h-0 flex-col gap-0.5 overflow-y-auto rounded-md px-1 outline-offset-[-2px] focus-visible:outline-2 focus-visible:outline-accent"
        >
          {changed.map((repo) => (
            <section key={repo.repo} className="flex flex-col gap-px">
              {several ? (
                <h3 className="m-0 px-2 pt-1.5 pb-0.5 font-mono text-xs font-medium text-fg-3">
                  {repo.repo}
                </h3>
              ) : null}
              <ul className="m-0 flex list-none flex-col gap-px p-0">
                {repo.files.map((file) => (
                  <li
                    key={file.path}
                    className="flex items-center gap-2 rounded-md px-2 py-1 text-xs"
                  >
                    <span className="min-w-0 flex-1 truncate font-mono" title={file.path}>
                      {file.path}
                    </span>
                    <Counts additions={file.additions} deletions={file.deletions} />
                  </li>
                ))}
              </ul>
              {repo.more > 0 ? (
                <div className="px-2 py-1 text-xs text-fg-3">and {repo.more} more</div>
              ) : null}
            </section>
          ))}
        </div>
        <div className="-mx-1.5 -mb-1.5 mt-1 flex-none border-t border-line px-3.5 pt-2 pb-2.25 text-xs leading-snug text-fg-3">
          The agent commits as it finishes each step. Ask it in chat to commit now.
        </div>
      </PopoverContent>
    </Popover>
  );
}
