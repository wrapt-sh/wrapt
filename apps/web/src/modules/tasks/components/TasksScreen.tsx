import { listRows, toApiError } from '@wrapt/api-client/query';
import { Button, Icon } from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { Plus } from 'lucide-react';
import { lazy, Suspense, useRef, useState, type ComponentProps } from 'react';
import {
  SavedViewMenu,
  ViewBarSlot,
  useAllPeople,
  usePeek,
  usePeopleLookup,
  useShortcut,
  useShortcutScope,
  useWriteState,
} from '@/shell/sdk';
import {
  builtinViewsQuery,
  suggestedCountQuery,
  taskListQuery,
  typeCountsQuery,
  typesQuery,
} from '../api';
import type { BuiltInView, SavedTaskView } from '../types';
import type { Person } from '../model/people';
import { typeColor } from '../model/type-color';
import { type ChangeTaskSearch, type NewTaskPrefill, type TaskSearch } from '../hooks/task-search';
import { useTaskPage } from '../hooks/use-task-rows';
import type { NewTaskLink } from '../hooks/new-task-link';
import { useTaskActions } from '../hooks/use-task-actions';
import { useTaskView } from '../hooks/use-task-view';
import { useSavedTaskView } from '../hooks/use-saved-task-view';
import { isSavedViewModified, serializeView } from '../query/request';
import { FilterBar } from './FilterBar';
import { TaskSelect } from './TaskSelect';
import { TaskSkeleton } from './TaskSkeleton';
import { ViewSwitcher } from './ViewSwitcher';

const TaskBoard = lazy(() => import('./TaskBoard'));
const TaskList = lazy(() => import('./TaskList'));
const SuggestedTasks = lazy(() => import('./SuggestedTasks'));
const DisplayMenu = lazy(() => import('./DisplayMenu'));
const NewTaskDialog = lazy(() => import('./NewTaskDialog'));

/** New task opened from a context menu item that links the created task to the menu's task. */
function LinkedNewTaskDialog({
  link,
  ...props
}: ComponentProps<typeof NewTaskDialog> & { link: NewTaskLink }) {
  const actions = useTaskActions(link.from);
  return <NewTaskDialog {...props} onCreated={(task) => actions.linkAfterCreate(task, link)} />;
}
const fallbackView: BuiltInView = {
  id: 'all_tasks',
  name: 'All tasks',
  query: {},
  layout: {
    view: 'board',
    completed_window: '14d',
    include_suggested: false,
    base_view: null,
    properties: [],
  },
};

/** The prefilled assignee of a new task: the Assignee filter's person, if one is chosen. */
function assigneePrefill(
  owner: string | undefined,
  viewerId: string,
): Pick<NewTaskPrefill, 'assignee_id'> {
  if (owner === undefined) return {};
  if (owner === 'me') return { assignee_id: viewerId };
  if (owner === 'none') return { assignee_id: null };
  return { assignee_id: owner };
}

export default function TasksScreen({
  search: urlSearch,
  viewer,
  onSearchChange,
  onNewTask,
  singleKeyShortcuts,
}: {
  search: TaskSearch;
  viewer: Person;
  onSearchChange: ChangeTaskSearch;
  onNewTask?: (prefill: NewTaskPrefill) => void;
  singleKeyShortcuts?: (() => boolean) | undefined;
}) {
  const saved = useSavedTaskView(urlSearch, onSearchChange);
  const search = saved.search;
  const types = useQuery(typesQuery());
  // The directory's people for the Assignee select (mockup `ownerSelect`: Everyone plus everyone).
  const directory = useAllPeople();
  const chosen =
    search.owner && search.owner !== 'me' && search.owner !== 'none' ? search.owner : undefined;
  const chosenPerson = usePeopleLookup([chosen]).people.get(chosen ?? '');
  const others = (directory.data ?? []).filter((person) => person.id !== viewer.id);
  const assigneeOptions = [
    { value: 'all', label: 'Everyone' },
    { value: 'me', label: 'Me' },
    { value: 'none', label: 'Unassigned' },
    ...others.map((person) => ({ value: person.id, label: person.display_name })),
    ...(chosen && !others.some((person) => person.id === chosen)
      ? [{ value: chosen, label: chosenPerson?.display_name ?? 'Unknown person' }]
      : []),
  ];
  const queryClient = useQueryClient();
  const [prefill, setPrefill] = useState<NewTaskPrefill>(() => ({
    ...(search.new === 1 && search.title ? { title: search.title } : {}),
    ...(search.new === 1 && search.from ? { description_md: `From [[${search.from}]]` } : {}),
    ...(search.type ? { type: search.type } : {}),
    ...assigneePrefill(search.owner, viewer.id),
  }));
  const filter = useRef<HTMLInputElement>(null);
  const views = useQuery(builtinViewsQuery());
  const suggested = useQuery(suggestedCountQuery());
  const builtin = views.data?.find((v) => v.id === search.builtin) ?? fallbackView;
  const state = useTaskView(search, builtin, saved.selected);
  const serialized = serializeView(state.viewState);
  const modified = saved.selected && isSavedViewModified(saved.selected, state.viewState);
  const ready = views.isSuccess && saved.ready;
  const { query: list, snapshot } = useTaskPage(state.request, ready);
  const counts = useQuery({ ...typeCountsQuery(state.countsRequest), enabled: ready });
  const openCounts = useQuery({
    ...taskListQuery({ ...state.request, group_by: { field: 'status', per_group_limit: 1 } }),
    enabled: ready,
  });
  const open =
    openCounts.data && 'groups' in openCounts.data
      ? openCounts.data.groups
          .filter((g) => !['done', 'canceled', 'suggested'].includes(String(g.key)))
          .reduce((n, g) => n + g.count, 0)
      : undefined;
  const peek = usePeek();
  const navigate = useNavigate();
  const write = useWriteState();
  const [link, setLink] = useState<NewTaskLink>();
  // Drop the link when the window closes, however it closed (button, Escape, browser back).
  const [wasNew, setWasNew] = useState(search.new);
  if (wasNew !== search.new) {
    setWasNew(search.new);
    if (search.new !== 1 && link) setLink(undefined);
  }
  const openNewTask = (value: NewTaskPrefill, linkTo?: NewTaskLink) => {
    if (write.disabled) return;
    setLink(linkTo);
    setPrefill({
      ...(search.type ? { type: search.type } : {}),
      ...assigneePrefill(search.owner, viewer.id),
      ...value,
    });
    onSearchChange({ new: 1 });
    onNewTask?.(value);
  };
  useShortcutScope('list:tasks');
  useShortcut({
    id: 'tasks.new',
    keys: 'c',
    scope: 'list:tasks',
    group: 'Tasks',
    label: 'New task',
    run: () => {
      openNewTask({});
    },
  });
  useShortcut({
    id: 'tasks.filter',
    keys: '/',
    scope: 'list:tasks',
    group: 'Tasks',
    label: 'Focus task filter',
    run: () => filter.current?.focus(),
  });
  const rows = list.data
    ? 'groups' in list.data
      ? list.data.groups.flatMap((g) => g.items)
      : list.data.items
    : [];
  const seen =
    search.new === 1
      ? queryClient
          .getQueriesData({ queryKey: taskListQuery().queryKey.slice(0, 3) })
          .flatMap(([, data]) => listRows(data))
          .flatMap((row) =>
            typeof row === 'object' &&
            row !== null &&
            'assignee_id' in row &&
            typeof row.assignee_id === 'string'
              ? [row.assignee_id]
              : [],
          )
      : [];
  const error = saved.error ?? list.error ?? views.error ?? types.error;
  const clear = () => {
    onSearchChange({
      q: undefined,
      type: undefined,
      owner: undefined,
      builtin: undefined,
      saved: undefined,
      suggested: undefined,
    });
  };
  const newTaskProps = {
    prefill,
    viewer,
    seen,
    onClose: () => {
      onSearchChange({ new: undefined, title: undefined, from: undefined });
    },
  };
  const common = {
    request: state.request,
    page: list.data,
    snapshot,
    viewer,
    types: types.data ?? [],
    now: state.now,
    zone: state.zone,
    order: state.order,
    properties: state.properties,
    onNewTask: openNewTask,
    singleKeyShortcuts,
    onOpen: (task: { key: string }) => {
      const results = document.getElementById(`task-${state.view}`);
      const focused = document.activeElement?.closest<HTMLElement>('[data-task-key], [role="row"]');
      const focusedTask = focused?.hasAttribute('data-task-key')
        ? focused
        : focused?.querySelector<HTMLElement>('[data-task-key]');
      const surface =
        focusedTask?.dataset.taskKey === task.key && results?.contains(focusedTask)
          ? focusedTask
          : Array.from(results?.querySelectorAll<HTMLElement>('[data-task-key]') ?? []).find(
              (element) => element.dataset.taskKey === task.key,
            );
      const invoker =
        state.view === 'list' ? surface?.closest<HTMLElement>('[role="row"]') : surface;
      void peek.open(task.key, invoker ? { invoker } : undefined);
    },
    onOpenList: (status: string) => {
      onSearchChange({ view: 'list', q: [search.q, `status:${status}`].filter(Boolean).join(' ') });
    },
  };
  return (
    <div>
      <ViewBarSlot placement="tabs">
        <nav aria-label="Task layout" className="flex items-center gap-1 py-1">
          {(['board', 'list'] as const).map((view) => (
            <button
              key={view}
              type="button"
              disabled={view === 'board' && builtin.id === 'suggested'}
              aria-current={state.view === view ? 'page' : undefined}
              className="inline-flex h-6.5 items-center rounded-sm border border-transparent px-2.5 text-md font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg disabled:opacity-50 aria-[current=page]:border-line-2 aria-[current=page]:bg-surface aria-[current=page]:text-fg aria-[current=page]:shadow-sm"
              onClick={() => {
                onSearchChange({ view });
              }}
            >
              {view === 'board' ? 'Board' : 'List'}
            </button>
          ))}
        </nav>
      </ViewBarSlot>
      <ViewBarSlot placement="end">
        <p className="text-sm whitespace-nowrap text-fg-3" aria-live="polite">
          {open === undefined ? 'Loading count…' : `${String(open)} open`}
        </p>
        <ViewSwitcher
          views={views.data ?? []}
          state={search}
          suggested={suggested.data?.total ?? 0}
          onChange={onSearchChange}
        />
        <Suspense
          fallback={
            <Button variant="ghost" size="sm" disabled>
              Saved views
            </Button>
          }
        >
          {ready ? (
            <SavedViewMenu
              collection="tasks"
              query={serialized.query}
              layout={serialized.layout}
              onApply={(view) => {
                // The shell store leaves each collection's query and layout opaque.
                saved.apply(view as unknown as SavedTaskView);
              }}
            />
          ) : (
            <Button variant="ghost" size="sm" disabled>
              Saved views
            </Button>
          )}
        </Suspense>
        {modified && (
          <div className="flex items-center gap-2 text-sm text-fg-2">
            <span role="status">Modified</span>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => {
                if (saved.selected) saved.apply(saved.selected);
              }}
            >
              Reset
            </Button>
          </div>
        )}
        <Suspense
          fallback={
            <Button variant="ghost" size="sm" disabled>
              Display
            </Button>
          }
        >
          <DisplayMenu state={state.display} onChange={onSearchChange} />
        </Suspense>
        <Button
          variant="primary"
          disabled={write.disabled}
          title={write.label ?? undefined}
          onClick={() => {
            openNewTask({});
          }}
        >
          <Icon icon={Plus} />
          New task
        </Button>
      </ViewBarSlot>
      <div className="flex flex-wrap items-center gap-1.5 px-4 pt-3.5 md:px-6">
        <div
          role="group"
          aria-label="Task types"
          className="flex flex-1 flex-wrap gap-1.5 max-md:flex-none max-md:basis-full max-md:flex-nowrap max-md:overflow-x-auto max-md:[&>*]:shrink-0"
        >
          {[
            { key: '', label: 'All', color: '' },
            ...(types.data ?? []).filter((t) => !t.archived_at),
          ].map((type) => {
            const count = counts.data?.groups
              .filter((g) => type.key === '' || g.key === type.key)
              .reduce((n, g) => n + g.count, 0);
            return (
              <Button
                key={type.key}
                size="sm"
                variant="ghost"
                className="h-6 gap-1.5 rounded-sm border border-line-2 px-2.25 text-sm font-medium text-fg-2 hover:border-fg-3 hover:bg-transparent aria-pressed:border-[color-mix(in_oklab,var(--accent)_35%,transparent)] aria-pressed:bg-accent-soft aria-pressed:text-accent-ink"
                aria-pressed={(search.type ?? '') === type.key}
                onClick={() => {
                  onSearchChange({ type: type.key || undefined });
                }}
              >
                {type.key && (
                  <span
                    aria-hidden="true"
                    className="size-2 shrink-0 rounded-full"
                    style={{ backgroundColor: typeColor(type) }}
                  />
                )}
                {type.label}{' '}
                {/* At the mockup's .7 opacity, fg-2/accent-ink counts fail AA in both themes. */}
                <span
                  aria-live="polite"
                  className="font-mono text-2xs font-normal text-fg opacity-70"
                >
                  {count ?? '…'}
                </span>
              </Button>
            );
          })}
        </div>
        <TaskSelect
          label="Assignee"
          value={search.owner ?? 'all'}
          options={assigneeOptions}
          onChange={(value) => {
            onSearchChange({ owner: value === 'all' ? undefined : value });
          }}
        />
        <FilterBar
          inputRef={filter}
          value={search.q ?? ''}
          savedConditions={Boolean(state.viewState.savedCondition)}
          onChange={(q) => {
            onSearchChange({ q: search.saved ? q : q || undefined });
          }}
        />
      </div>
      {error ? (
        <div role="alert" className="space-y-2 p-6 text-sm text-bad-ink">
          <p>{toApiError(error).problem?.detail ?? error.message}</p>
          <Button
            onClick={() => {
              void list.refetch();
              void views.refetch();
              void types.refetch();
              void saved.retry();
            }}
          >
            Retry
          </Button>
        </div>
      ) : list.isPending || !list.data || !snapshot ? (
        <TaskSkeleton />
      ) : rows.length === 0 ? (
        <div className="space-y-3 px-6 py-12 text-center">
          <p className="text-md text-fg-2">No tasks match these filters</p>
          <Button onClick={clear}>Clear filters</Button>
        </div>
      ) : (
        <Suspense fallback={<TaskSkeleton />}>
          {builtin.id === 'suggested' ? (
            <SuggestedTasks
              key={JSON.stringify(state.request)}
              request={state.request}
              viewer={viewer}
              onOpen={(task) => {
                void navigate({ to: '/tasks/$key', params: { key: task.key } });
              }}
              singleKeyShortcuts={singleKeyShortcuts}
            />
          ) : state.view === 'board' ? (
            <TaskBoard
              key={JSON.stringify(state.request)}
              {...common}
              page={list.data}
              snapshot={snapshot}
            />
          ) : (
            <TaskList
              key={JSON.stringify(state.request)}
              {...common}
              page={list.data}
              snapshot={snapshot}
            />
          )}
        </Suspense>
      )}
      {search.new === 1 && (
        <Suspense
          fallback={
            <div
              role="status"
              aria-label="Loading New task"
              className="h-10 animate-pulse bg-sunken motion-reduce:animate-none"
            />
          }
        >
          {link ? (
            <LinkedNewTaskDialog link={link} {...newTaskProps} />
          ) : (
            <NewTaskDialog {...newTaskProps} />
          )}
        </Suspense>
      )}
    </div>
  );
}
