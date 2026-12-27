import { Menu, MenuContent, MenuTrigger } from '@wrapt/ui';
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { describe, expect, it } from 'vitest';
import { TaskTitle } from './TaskCard';
import { TaskOpenMenuItems } from './TaskOpenMenuItems';
import { storyRows } from './story-data';

const task = storyRows[0];
if (!task) throw new Error('Missing task fixture');

async function renderTaskLink(content: ReactNode) {
  const root = createRootRoute();
  const index = createRoute({ getParentRoute: () => root, path: '/', component: () => content });
  const detail = createRoute({
    getParentRoute: () => root,
    path: '/tasks/$key',
    component: () => <p>Task destination</p>,
  });
  const router = createRouter({
    routeTree: root.addChildren([index, detail]),
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  await router.load();
  render(<RouterProvider router={router} />);
  return router;
}

describe('Task links without a peek callback', () => {
  it.each(['Open', 'Open full page', 'title'] as const)(
    '%s without onOpen navigates through the router',
    async (action) => {
      const router = await renderTaskLink(
        action === 'title' ? (
          <TaskTitle task={task} />
        ) : (
          <Menu>
            <MenuTrigger>Actions</MenuTrigger>
            <MenuContent>
              <TaskOpenMenuItems task={task} />
            </MenuContent>
          </Menu>
        ),
      );
      if (action !== 'title')
        await userEvent.setup().click(await screen.findByRole('button', { name: 'Actions' }));
      const link = await screen.findByRole(action === 'title' ? 'link' : 'menuitem', {
        name: action === 'title' ? task.title : action,
      });
      expect(link).toHaveAttribute('href', '/tasks/T-1');
      // A canceled native default plus the router destination proves an in-app navigation.
      expect(fireEvent.click(link)).toBe(false);
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/tasks/T-1');
      });
      expect(await screen.findByText('Task destination')).toBeInTheDocument();
    },
  );
});
