import { createFileRoute } from '@tanstack/react-router';
import { lazy, Suspense } from 'react';
import { z } from 'zod';

const TaskPage = lazy(() => import('../components/TaskPage'));

export const Route = createFileRoute('/tasks/$key')({
  validateSearch: z.object({ ctx: z.string().optional() }),
  component: TaskRoute,
});

function TaskRoute() {
  const { key } = Route.useParams();
  return (
    <Suspense
      fallback={
        <p role="status" className="p-6 text-sm text-fg-2">
          Loading task…
        </p>
      }
    >
      <TaskPage taskKey={key} />
    </Suspense>
  );
}
