import { Button, Icon, Input, Popover, PopoverContent, PopoverTrigger, Switch } from '@wrapt/ui';
import { keepPreviousData, useInfiniteQuery } from '@tanstack/react-query';
import { GitBranch, LayoutGrid, Link2, UserRound } from 'lucide-react';
import { useId, useState, type ReactElement, type ReactNode } from 'react';
import { PeoplePicker } from '@/shell/people/PeoplePicker';
import { PersonName } from '@/shell/people/PersonName';
import { useShellServices } from '@/shell/services';
import type { RepoCandidate } from '@/shell/setup/panel-api';
import { examplePath } from './labels';
import type { ModuleChoice } from './module-choices';
import { newProjectRepoQuery } from './queries';
import { RepoSearch } from './RepoSearch';
import { REPO_SEARCH_DELAY_MS, useDebounced } from './use-debounced';

/** The New task window's pill (`mockup` `.nt-pill`): a rounded button with an icon and a value. */
const PILL = 'h-control-sm max-w-56 gap-1.5 rounded-full px-2.5 text-sm font-normal';

/** The mockup's `.nt-mh`: a small heading at the top of a pill's menu. */
const MENU_HEAD = 'px-2 pt-2 pb-1 text-2xs font-medium tracking-wider text-fg-3 uppercase';

/** The quiet line under a menu's list. */
const MENU_NOTE = 'px-2 pt-1.5 pb-2 text-xs text-fg-3';

/** The Public or Private badge of a discovered repository (the Repos tab's `.ob-chip`). */
const CHIP =
  'inline-flex h-5 items-center rounded-sm bg-sunken px-2 text-2xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]';

/** The repository's name, compared the way GitHub does: without regard to case. */
export const sameRepo = (a: string, b: string): boolean => a.toLowerCase() === b.toLowerCase();

/**
 * One pill and its menu. The trigger is an element, not a component: the popover clones it and
 * hands it its ref, handlers and aria attributes.
 */
function PillMenu({
  label,
  text,
  icon,
  empty,
  width = 'w-64',
  children,
}: {
  /** The property's name: the menu's label and the start of the pill's. */
  label: string;
  text: string;
  icon: ReactElement;
  /** Shows the text faint, as the placeholder of a property that is not set. */
  empty: boolean;
  width?: string;
  children: ReactNode;
}) {
  return (
    <Popover>
      <PopoverTrigger
        render={
          <Button size="sm" type="button" className={PILL} aria-label={`${label}: ${text}`} />
        }
      >
        {icon}
        <span className={empty ? 'truncate text-fg-2' : 'truncate'}>{text}</span>
      </PopoverTrigger>
      <PopoverContent aria-label={label} className={`${width} gap-0 p-0`} side="top" initialFocus>
        {children}
      </PopoverContent>
    </Popover>
  );
}

const pillIcon = (icon: typeof Link2) => <Icon icon={icon} size={14} className="text-fg-3" />;

/**
 * The address: the pill shows `/slug`; its menu edits it. The menu is portaled out of the form, so
 * the field names the form (`form`): Enter in it creates the project, as in the other fields.
 */
function AddressPill({
  address,
  onAddress,
  formId,
}: {
  address: string;
  onAddress: (next: string) => void;
  formId: string;
}) {
  const { registry } = useShellServices();
  const id = useId();
  return (
    <PillMenu
      label="Address"
      text={`/${address || 'address'}`}
      icon={pillIcon(Link2)}
      empty={address === ''}
    >
      <label htmlFor={id} className={MENU_HEAD}>
        Address
      </label>
      <div className="px-2">
        <Input
          id={id}
          form={formId}
          aria-label="Address"
          className="font-mono"
          placeholder="halcyon"
          value={address}
          onChange={(event) => {
            onAddress(event.target.value);
          }}
        />
      </div>
      <p className={MENU_NOTE}>Part of every link: {examplePath(address || 'halcyon', registry)}</p>
    </PillMenu>
  );
}

/** The modules of the installed plugins, each with a switch; all are on at first. */
function ModulesPill({
  modules,
  enabled,
  onToggle,
}: {
  modules: readonly ModuleChoice[];
  enabled: Readonly<Record<string, boolean>>;
  onToggle: (id: string, on: boolean) => void;
}) {
  const on = modules.filter((m) => enabled[m.id] !== false).length;
  const all = on === modules.length;
  const text =
    modules.length === 0
      ? 'No modules'
      : all
        ? `All ${String(modules.length)} modules`
        : `${String(on)} of ${String(modules.length)} modules`;
  return (
    <PillMenu label="Modules" text={text} icon={pillIcon(LayoutGrid)} empty={all}>
      <p className={MENU_HEAD}>Modules</p>
      <div className="flex max-h-72 flex-col overflow-y-auto px-1">
        {modules.map((module) => (
          <label
            key={module.id}
            className="flex items-center gap-2 rounded-sm px-1.5 py-1 text-md hover:bg-hover"
          >
            <Switch
              aria-label={module.label}
              checked={enabled[module.id] !== false}
              onCheckedChange={(next) => {
                onToggle(module.id, next);
              }}
            />
            {module.label}
          </label>
        ))}
      </div>
      <p className={MENU_NOTE}>
        The installed plugins. A project admin can change this later; data is kept when a module is
        switched off.
      </p>
    </PillMenu>
  );
}

/**
 * The repositories the project starts with (`GET /threads/repos/available` with no project): the
 * GitHub connection's, searchable and paged, or the server's allow-list. A switch adds or drops a
 * repository; it is bound with its default branch once the project exists.
 */
function ReposPill({
  repos,
  onRepos,
}: {
  repos: readonly RepoCandidate[];
  onRepos: (next: RepoCandidate[]) => void;
}) {
  const text =
    repos.length === 0
      ? 'Repos'
      : repos.length === 1
        ? (repos[0]?.repo.split('/').at(-1) ?? 'Repos')
        : `${String(repos.length)} repos`;
  return (
    <PillMenu
      label="Repos"
      text={text}
      icon={pillIcon(GitBranch)}
      empty={repos.length === 0}
      width="w-90"
    >
      <RepoChoices repos={repos} onRepos={onRepos} />
    </PillMenu>
  );
}

function RepoChoices({
  repos,
  onRepos,
}: {
  repos: readonly RepoCandidate[];
  onRepos: (next: RepoCandidate[]) => void;
}) {
  const { api } = useShellServices();
  const [search, setSearch] = useState('');
  const q = useDebounced(search.trim(), REPO_SEARCH_DELAY_MS);
  const picker = useInfiniteQuery({
    ...newProjectRepoQuery(api, q),
    retry: false,
    placeholderData: keepPreviousData,
  });
  const pages = picker.data?.pages ?? [];
  const github = pages.at(0)?.source === 'github';
  const choices = pages.flatMap((page) => page.items);
  const picked = (repo: string) => repos.some((r) => sameRepo(r.repo, repo));
  return (
    <>
      <p className={MENU_HEAD}>{github ? 'Repositories on GitHub' : 'Repositories'}</p>
      {github || q !== '' ? (
        <div className="px-2 pb-1">
          <RepoSearch value={search} onChange={setSearch} />
        </div>
      ) : null}
      {picker.isPending ? (
        <p role="status" className={MENU_NOTE}>
          Loading repositories
        </p>
      ) : picker.isError ? (
        <div className="flex items-center gap-2 px-2 pb-2">
          <p role="alert" className="text-sm text-bad-ink">
            The repositories could not be loaded.
          </p>
          <Button
            size="sm"
            type="button"
            onClick={() => {
              void picker.refetch();
            }}
          >
            Retry
          </Button>
        </div>
      ) : choices.length === 0 ? (
        <p className={MENU_NOTE}>
          {q === ''
            ? 'No repositories are set up for threads yet. Connect GitHub in Admin → Integrations, or add them on the Repos tab later.'
            : 'No repository matches.'}
        </p>
      ) : (
        <div className="flex max-h-72 flex-col overflow-y-auto px-1">
          {choices.map((option) => (
            <label
              key={option.repo}
              className="flex items-center gap-2 rounded-sm px-1.5 py-1 text-md hover:bg-hover"
            >
              <Switch
                aria-label={option.repo}
                checked={picked(option.repo)}
                onCheckedChange={(on) => {
                  onRepos(
                    on ? [...repos, option] : repos.filter((r) => !sameRepo(r.repo, option.repo)),
                  );
                }}
              />
              <span className="min-w-0 flex-1 truncate font-mono text-sm">{option.repo}</span>
              {option.private === null ? null : (
                <span className={CHIP}>{option.private ? 'Private' : 'Public'}</span>
              )}
              {option.default_branch ? (
                <span className="font-mono text-xs text-fg-3">{option.default_branch}</span>
              ) : null}
            </label>
          ))}
          {picker.hasNextPage ? (
            <Button
              size="sm"
              type="button"
              variant="ghost"
              className="m-1 self-start"
              disabled={picker.isFetchingNextPage}
              onClick={() => {
                void picker.fetchNextPage();
              }}
            >
              Load more
            </Button>
          ) : null}
        </div>
      )}
      <p className={MENU_NOTE}>
        {github ? 'From your GitHub connection. ' : ''}A thread in this project checks out every
        repo picked here, from its default branch.
      </p>
    </>
  );
}

/** The project admins: the creator always, and anyone picked here. */
function AdminsPill({
  admins,
  onAdmins,
}: {
  admins: readonly string[];
  onAdmins: (ids: string[]) => void;
}) {
  const { user } = useShellServices();
  const text = admins.length === 0 ? 'Admin: you' : `You + ${String(admins.length)}`;
  return (
    <PillMenu
      label="Admins"
      text={text}
      icon={pillIcon(UserRound)}
      empty={admins.length === 0}
      width="w-80"
    >
      <p className={MENU_HEAD}>Project admins</p>
      <p className="px-2 pb-1.5 text-md">
        <PersonName userId={user.id} /> <span className="text-xs text-fg-3">(you)</span>
      </p>
      <div className="px-2 pb-1">
        <PeoplePicker
          label="Additional admins"
          placeholder="Add an admin"
          multiple
          value={admins}
          onChange={(ids) => {
            onAdmins(ids.filter((id) => id !== user.id));
          }}
        />
      </div>
      <p className={MENU_NOTE}>Add the rest of the team on the Members tab.</p>
    </PillMenu>
  );
}

export interface NewProjectPillsProps {
  /** The id of the dialog's form: the Address field submits it from its portaled menu. */
  formId: string;
  address: string;
  onAddress: (next: string) => void;
  modules: readonly ModuleChoice[];
  enabled: Readonly<Record<string, boolean>>;
  onModule: (id: string, on: boolean) => void;
  repos: readonly RepoCandidate[];
  onRepos: (next: RepoCandidate[]) => void;
  /** Absent when nobody else is in Wrapt (one person, on this computer or alone on a server). */
  admins?: { value: readonly string[]; onChange: (ids: string[]) => void } | undefined;
}

/** The property pills of the New project window (`mockup` `MODALS.newproject`). */
export function NewProjectPills(props: NewProjectPillsProps) {
  return (
    <div role="group" aria-label="Properties" className="mt-1 flex flex-wrap gap-1.5">
      <AddressPill address={props.address} onAddress={props.onAddress} formId={props.formId} />
      <ModulesPill modules={props.modules} enabled={props.enabled} onToggle={props.onModule} />
      <ReposPill repos={props.repos} onRepos={props.onRepos} />
      {props.admins ? (
        <AdminsPill admins={props.admins.value} onAdmins={props.admins.onChange} />
      ) : null}
    </div>
  );
}
