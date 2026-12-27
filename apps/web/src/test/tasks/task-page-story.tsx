import { QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { getResponse } from 'msw';
import { useState } from 'react';
import { createAppApi } from '@/data/api';
import { setModuleApi } from '@/data/module-api';
import { seedTaskContext } from '@/test/tasks/seed-task-context';
import { createAppRouter } from '@/router';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createDefaultShellServices } from '@/shell/services';
import { handlers, mockTasks, tasksWorld } from '@/test/tasks-app';

/**
 * The real app router on the full task page, with the Tasks mock world (the pattern of
 * `TaskPeek.stories.tsx`). When `listed` is set the task is opened as if from a list of three, so
 * the header shows "1 / 3".
 */
export function TaskPageStory({ listed = false }: { listed?: boolean }) {
  const [world] = useState(() => {
    const client = tasksWorld();
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing story task');
    const ctx = listed
      ? seedTaskContext({ keys: ['T-1', 'T-2', 'T-3'], layout: 'list', label: 'All tasks' })
      : null;
    const api = createAppApi({
      release: '2026.10.24',
      fetch: async (input, init) => {
        const response = await getResponse(handlers, new Request(input, init));
        if (!response) throw new Error('Unhandled task page story request');
        return response;
      },
    });
    setModuleApi(api);
    const router = createAppRouter({
      queryClient: client,
      shell: {
        ...createDefaultShellServices(),
        api,
        refs: createHttpRefResolver(api),
        features: ['tasks.enabled'],
        platform: 'mac',
        user: {
          id: task.created_by.user_id,
          name: 'Maya Lind',
          handle: '@maya',
          role: 'admin',
        },
      },
      history: createMemoryHistory({
        initialEntries: [ctx ? `/tasks/T-1?ctx=${ctx}` : '/tasks/T-1'],
      }),
    });
    return { client, router };
  });
  return (
    <QueryClientProvider client={world.client}>
      <RouterProvider router={world.router} />
    </QueryClientProvider>
  );
}
