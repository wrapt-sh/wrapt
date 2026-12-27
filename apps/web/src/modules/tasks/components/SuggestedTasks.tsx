import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { usePeek } from '@/shell/sdk';
import { taskQuery } from '../api';
import { isFullTask } from '../hooks/use-task-panel';
import { useTaskPage } from '../hooks/use-task-rows';
import {
  taskKeyboardTarget,
  useTaskNavigation,
  type TaskNavigation,
} from '../hooks/use-task-navigation';
import type { Person } from '../model/people';
import type { TaskQueryRequest, TaskSummary } from '../types';
import { SuggestionActions } from './SuggestionActions';
import { SuggestionDetails } from './SuggestionDetails';
import { TaskLoading } from './TaskLoading';
import { TaskShortcut } from './TaskShortcut';
import { TaskStatusIcon } from './TaskStatus';
import { TaskTitle } from './TaskCard';

export default function SuggestedTasks({
  request,
  viewer,
  onOpen,
  singleKeyShortcuts,
}: {
  request: TaskQueryRequest;
  viewer: Person;
  onOpen: (task: TaskSummary) => void;
  singleKeyShortcuts?: (() => boolean) | undefined;
}) {
  const [cursors, setCursors] = useState<(string | null)[]>([null]);
  const cursor = cursors.at(-1) ?? null;
  const { query } = useTaskPage(cursor ? { ...request, cursor } : request);
  const page = query.data && 'items' in query.data ? query.data : undefined;
  const rows = page?.items ?? [];
  const navigation = useTaskNavigation(rows, 'list', false, undefined, singleKeyShortcuts);
  const active = rows.find((row) => row.key === navigation.activeKey);
  const peek = usePeek();
  return (
    <section aria-label="Suggested view" className="space-y-3 px-4 md:px-6">
      {active && (
        <>
          <TaskShortcut
            id="suggested-open"
            keys="enter"
            label="Open suggestion"
            when={() => taskKeyboardTarget() && (singleKeyShortcuts?.() ?? true)}
            run={() => {
              onOpen(active);
            }}
          />
          <TaskShortcut
            id="suggested-peek"
            keys="space"
            label="Peek suggestion"
            when={taskKeyboardTarget}
            run={() => {
              void peek.open(active.key, {
                invoker: document.getElementById(navigation.id(active.key)),
              });
            }}
          />
        </>
      )}
      {query.isPending && <TaskLoading label="Loading suggested tasks" className="h-40" />}
      {query.error && (
        <p role="alert" className="text-sm text-bad-ink">
          {query.error.message}
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Retry suggestions
          </Button>
        </p>
      )}
      <div
        role="grid"
        aria-label="Suggested tasks"
        tabIndex={navigation.activeKey ? -1 : 0}
        className="space-y-3 outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
      >
        {rows.map((task) => (
          <SuggestedTaskRow
            key={task.key}
            task={task}
            viewer={viewer}
            navigation={navigation}
            onOpen={onOpen}
          />
        ))}
      </div>
      <div className="flex items-center gap-3">
        <Button
          size="sm"
          disabled={cursors.length === 1 || query.isFetching}
          onClick={() => {
            setCursors((previous) => previous.slice(0, -1));
          }}
        >
          Previous page
        </Button>
        <p aria-live="polite" className="text-sm text-fg-2">
          Page {cursors.length}
        </p>
        <Button
          size="sm"
          disabled={!page?.next_cursor || query.isFetching}
          onClick={() => {
            if (page?.next_cursor) setCursors((previous) => [...previous, page.next_cursor]);
          }}
        >
          Next page
        </Button>
      </div>
    </section>
  );
}

function SuggestedTaskRow({
  task,
  viewer,
  navigation,
  onOpen,
}: {
  task: TaskSummary;
  viewer: Person;
  navigation: TaskNavigation;
  onOpen: (task: TaskSummary) => void;
}) {
  const query = useQuery(taskQuery(task.key));
  const entity = query.data && isFullTask(query.data) ? query.data : undefined;
  const active = navigation.activeKey === task.key;
  return (
    <div
      id={navigation.id(task.key)}
      role="row"
      tabIndex={active ? 0 : -1}
      aria-selected={active}
      aria-label={`${task.key} ${task.title}`}
      data-task-key={task.key}
      data-active={active}
      onFocus={() => {
        navigation.activate(task.key);
      }}
      className="rounded-md border border-line p-4 outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent data-[active=true]:border-line-control"
    >
      <div role="gridcell" className="space-y-3">
        <div className="flex items-center gap-2">
          <TaskStatusIcon status={task.status} />
          <span className="font-mono text-sm text-fg-2">{task.key}</span>
          <TaskTitle task={task} onOpen={onOpen} managedFocus />
        </div>
        {entity ? (
          <>
            <SuggestionDetails task={entity} viewer={viewer} />
            <SuggestionActions
              task={entity}
              active={active}
              onEdit={() => {
                onOpen(task);
              }}
            />
          </>
        ) : query.error ? (
          <p role="alert" className="text-sm text-bad-ink">
            {query.error.message}
            <Button
              size="sm"
              onClick={() => {
                void query.refetch();
              }}
            >
              Retry {task.key}
            </Button>
          </p>
        ) : (
          <TaskLoading label={`Loading suggestion for ${task.key}`} className="h-24" />
        )}
      </div>
    </div>
  );
}
