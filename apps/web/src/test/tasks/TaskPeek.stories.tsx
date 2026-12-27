import type { Meta, StoryObj } from '@storybook/react-vite';
import { QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { getResponse } from 'msw';
import { useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { createAppApi } from '@/data/api';
import { setModuleApi } from '@/data/module-api';
import { createAppRouter } from '@/router';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createDefaultShellServices } from '@/shell/services';
import { handlers, mockTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

function TaskDrawerStory() {
  const [world] = useState(() => {
    const client = tasksWorld();
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing story task');
    task.due_date = '2020-10-23';
    const api = createAppApi({
      release: '2026.10.24',
      fetch: async (input, init) => {
        const response = await getResponse(handlers, new Request(input, init));
        if (!response) throw new Error('Unhandled task drawer story request');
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
      history: createMemoryHistory({ initialEntries: ['/tasks?peek=T-1'] }),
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
  title: 'Modules/Tasks/Peek',
  parameters: { layout: 'fullscreen' },
  beforeEach: () => () => {
    stopTasksWorld();
  },
  render: () => <TaskDrawerStory />,
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

export const Drawer: Story = {
  play: async () => {
    const drawer = await within(document.body).findByRole('dialog', {
      name: 'Prepare the product demo',
    });
    const content = within(drawer);
    const title = await content.findByRole('heading', { name: 'Prepare the product demo' });
    await waitFor(() => expect(title).toHaveFocus());
    await expect(content.getAllByRole('link', { name: 'Open full page' })).toHaveLength(1);
    await expect(content.getByRole('link', { name: 'Open full page' })).toHaveAttribute(
      'href',
      '/tasks/T-1',
    );
    await expect(content.getByRole('button', { name: 'Copy link' })).toBeVisible();
    await expect(content.getByRole('button', { name: 'Close' })).toBeVisible();
    await expect(
      await content.findByRole('button', { name: 'Set due: Oct 23, overdue' }),
    ).toHaveClass('text-bad-ink');
  },
};

export const Rename: Story = {
  play: async () => {
    const drawer = await within(document.body).findByRole('dialog', {
      name: 'Prepare the product demo',
    });
    const content = within(drawer);
    await userEvent.click(await content.findByRole('button', { name: 'Prepare the product demo' }));
    const input = content.getByRole('textbox', { name: 'Title' });
    await expect(input).toHaveFocus();
    await expect(drawer).toHaveAccessibleName('Prepare the product demo');
    await userEvent.clear(input);
    await userEvent.type(input, 'Plan the team demo{Enter}');
    await waitFor(() => expect(drawer).toHaveAccessibleName('Plan the team demo'));
  },
};
