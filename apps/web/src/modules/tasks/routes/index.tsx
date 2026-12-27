import { createFileRoute, stripSearchParams } from '@tanstack/react-router';
import { lazy, Suspense } from 'react';
import { TASK_DEFAULTS, taskSearchSchema, type TaskSearch } from '../hooks/task-search';

const TasksScreen = lazy(() => import('../components/TasksScreen'));

export const Route = createFileRoute('/tasks/')({
  validateSearch: taskSearchSchema,
  search: {
    middlewares: [
      ({ search, next }) => {
        const state = next(search);
        // Saved views also need q='' to distinguish a cleared filter from an absent override.
        const defaults = state.saved
          ? {}
          : state.builtin && state.builtin !== 'all_open'
            ? { q: '' }
            : TASK_DEFAULTS;
        return stripSearchParams<TaskSearch & { peek?: string | undefined }>(defaults)({
          search: state,
          next: (value) => value,
        });
      },
    ],
  },
  component: TasksPage,
});

function TasksPage() {
  const search = Route.useSearch();
  const { shell } = Route.useRouteContext();
  const navigate = Route.useNavigate();
  return (
    <Suspense
      fallback={
        <div
          role="status"
          aria-label="Loading tasks"
          className="h-40 animate-pulse bg-sunken motion-reduce:animate-none"
        />
      }
    >
      <TasksScreen
        search={search}
        viewer={shell.user}
        singleKeyShortcuts={shell.prefs.singleKeyShortcuts}
        onSearchChange={(patch) => {
          void navigate({ search: (previous) => ({ ...previous, ...patch }), replace: true });
        }}
      />
    </Suspense>
  );
}
