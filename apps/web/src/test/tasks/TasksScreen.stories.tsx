import type { Meta, StoryObj } from '@storybook/react-vite';
import { QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { useState } from 'react';
import { getResponse } from 'msw';
import { expect, userEvent, within } from 'storybook/test';
import { createAppApi } from '@/data/api';
import { setModuleApi } from '@/data/module-api';
import { handlers } from '@/mocks/handlers';
import { MOCK_USERS } from '@/mocks/fixtures';
import { seedDemoTasks } from '@/mocks/tasks-demo';
import { createAppRouter } from '@/router';
import { createDefaultShellServices } from '@/shell/services';
import { stopTasksWorld, tasksWorld } from '@/test/tasks-app';

function Demo({ view }: { view: 'board' | 'list' }) {
  const [world] = useState(() => {
    const client = tasksWorld();
    seedDemoTasks();
    const api = createAppApi({
      release: '2026.10.24',
      // Exercise the real handlers without needing a service-worker asset in Storybook.
      fetch: async (input, init) => {
        const response = await getResponse(handlers, new Request(input, init));
        if (!response) throw new Error('Unhandled Tasks story request');
        return response;
      },
    });
    const viewer = MOCK_USERS[0];
    if (!viewer) throw new Error('Missing story viewer');
    setModuleApi(api);
    const router = createAppRouter({
      queryClient: client,
      shell: {
        ...createDefaultShellServices(),
        api,
        features: ['tasks.enabled'],
        platform: 'mac',
        user: { id: viewer.user.id, name: 'Maya Lind', handle: '@maya', role: 'admin' },
      },
      history: createMemoryHistory({ initialEntries: [`/tasks?view=${view}`] }),
    });
    return { client, router };
  });
  return (
    <QueryClientProvider client={world.client}>
      <RouterProvider router={world.router} />
    </QueryClientProvider>
  );
}

const meta = {
  title: 'Modules/Tasks/Screen',
  parameters: { layout: 'fullscreen' },
  beforeEach: () => () => {
    stopTasksWorld();
  },
  render: () => <Demo view="board" />,
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

export const Board: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const heading = await canvas.findByRole('heading', { name: 'Tasks', level: 1 });
    if (!heading.parentElement) throw new Error('Missing view bar');
    const bar = within(heading.parentElement);
    await expect(await bar.findByText('21 open')).toBeVisible();
    await expect(bar.getByRole('button', { name: 'Board' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    await expect(bar.getByRole('button', { name: 'New task' })).toBeVisible();
    await expect(bar.getByRole('combobox', { name: 'View' })).toHaveTextContent('All tasks');
    await expect(bar.getByRole('button', { name: 'Saved views' })).toHaveAttribute(
      'data-variant',
      'ghost',
    );
    await expect(bar.getByRole('button', { name: 'Display' })).toHaveAttribute(
      'data-variant',
      'ghost',
    );
    await expect(canvas.getByRole('combobox', { name: 'Assignee' })).toHaveTextContent('Everyone');
    const search = canvas.getByRole('textbox', { name: 'Filter tasks' });
    await expect(search.getBoundingClientRect().width).toBe(200);
    await userEvent.click(search);
    await expect(search.getBoundingClientRect().width).toBe(360);
    await userEvent.click(heading);
    await expect(search.getBoundingClientRect().width).toBe(200);
    await expect(await canvas.findByText('Send the Willow Bay pilot proposal')).toBeVisible();
  },
};

export const List: Story = {
  render: () => <Demo view="list" />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(await canvas.findByRole('button', { name: 'List' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    await expect(await canvas.findByRole('grid', { name: 'Tasks' })).toBeVisible();
    await expect(canvas.queryByRole('textbox', { name: /Quick add/ })).toBeNull();
    await userEvent.click(canvas.getByRole('button', { name: 'New task in To do' }));
    await expect(await canvas.findByRole('textbox', { name: 'Quick add in To do' })).toHaveFocus();
    await expect(canvas.getByRole('group', { name: 'Task types' })).toBeVisible();
  },
};
