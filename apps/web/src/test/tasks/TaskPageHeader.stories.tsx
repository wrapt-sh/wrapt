import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { stopTasksWorld } from '@/test/tasks-app';
import { TaskPageStory } from './task-page-story';

const meta = {
  title: 'Modules/Tasks/Page header',
  parameters: { layout: 'fullscreen' },
  beforeEach: () => () => {
    stopTasksWorld();
    window.sessionStorage.clear();
  },
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

/** Opened from a list: breadcrumb, star, and "1 / 3" with the arrows (previous is disabled). */
export const FromAList: Story = {
  render: () => <TaskPageStory listed />,
  play: async ({ canvasElement }) => {
    const region = within(await within(canvasElement).findByRole('region', { name: 'Task T-1' }));
    const crumb = within(region.getByRole('navigation', { name: 'Breadcrumb' }));
    await expect(crumb.getByRole('link', { name: 'Tasks' })).toHaveAttribute('href', '/tasks');
    await expect(region.getByLabelText('Task 1 of 3')).toBeVisible();
    await expect(region.getByRole('button', { name: 'Previous task' })).toBeDisabled();
    await expect(region.getByRole('button', { name: 'Next task' })).toBeEnabled();
  },
};

/** Opened by URL: no list, so no position; the star is the task favourite on the server. */
export const WithoutAList: Story = {
  render: () => <TaskPageStory />,
  play: async ({ canvasElement }) => {
    const region = within(await within(canvasElement).findByRole('region', { name: 'Task T-1' }));
    await expect(region.queryByRole('button', { name: 'Next task' })).toBeNull();
    const star = region.getByRole('button', { name: 'Star T-1' });
    await userEvent.click(star);
    await expect(await region.findByRole('button', { name: 'Unstar T-1' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  },
};
