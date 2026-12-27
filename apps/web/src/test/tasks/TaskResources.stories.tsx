import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { stopTasksWorld } from '@/test/tasks-app';
import { TaskPageStory } from './task-page-story';

const meta = {
  title: 'Modules/Tasks/Links',
  parameters: { layout: 'fullscreen' },
  beforeEach: () => () => {
    stopTasksWorld();
  },
  render: () => <TaskPageStory />,
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

/** The "+" menu is the one place to add a pull request, a file or a relation. */
export const AddMenu: Story = {
  play: async ({ canvasElement }) => {
    const region = within(await within(canvasElement).findByRole('region', { name: 'Task T-1' }));
    await expect(region.getByRole('heading', { name: 'Links' })).toBeVisible();
    await userEvent.click(region.getByRole('button', { name: 'Add link' }));
    const menu = within(await within(document.body).findByRole('menu'));
    for (const name of ['Link pull request', 'Attach file', 'Add relation'])
      // The menu fades in; wait until each item has settled.
      await waitFor(() => expect(menu.getByRole('menuitem', { name })).toBeVisible());
  },
};
