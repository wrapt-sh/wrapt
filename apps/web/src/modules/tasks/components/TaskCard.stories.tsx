import { TaskPeopleProvider, storyTeammate } from './story-people';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, waitFor, within } from 'storybook/test';
import { TaskCard } from './TaskCard';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';

const task = storyRows[0];
if (!task) throw new Error('Missing story task');
const meta = {
  title: 'Modules/Tasks/Card',
  component: TaskCard,
  args: { task, viewer: storyViewer, types: storyTypes, ...storyClock },
  decorators: [
    (Story) => (
      <TaskPeopleProvider>
        <Story />
      </TaskPeopleProvider>
    ),
    (Story) => (
      <div className="m-6 max-w-xs rounded-md border border-line bg-surface px-3 py-2.5 hover:border-line-2 text-fg shadow-sm">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof TaskCard>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Summary: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.getByRole('link', { name: 'Make onboarding easier to follow' }),
    ).toHaveAttribute('href', '/tasks/T-1');
    await expect(canvas.getByRole('img', { name: 'High' })).toBeVisible();
    await expect(canvas.getByRole('img', { name: 'Maya Vale' })).toBeVisible();
    await expect(canvas.queryByText('Me')).toBeNull();
    await expect(canvas.getByText('Oct 23')).toHaveAttribute('title', 'Overdue');
    await expect(canvas.getByLabelText('3 of 5 sub-tasks done')).toBeVisible();
  },
};

const unassigned = storyRows[1];
if (!unassigned) throw new Error('Missing unassigned fixture');
export const Unassigned: Story = { args: { task: unassigned } };
export const Assigned: Story = {
  args: { task: { ...task, assignee_id: storyTeammate.id, parent: 'T-10' } },
  play: async ({ canvasElement }) => {
    const avatar = await within(canvasElement).findByRole('img', {
      name: storyTeammate.display_name,
    });
    await expect(avatar).toBeVisible();
    await waitFor(async () => {
      await expect(avatar.querySelector('[data-avatar]')).toHaveAttribute('data-initials', 'TB');
    });
  },
};
export const Restricted: Story = {
  args: { task: { ...task, visibility: 'restricted' } },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('img', { name: 'Restricted' })).toBeVisible();
  },
};
