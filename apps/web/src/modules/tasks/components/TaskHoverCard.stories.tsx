import { TaskPeopleProvider } from './story-people';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { TaskHoverCardView } from './TaskHoverCard';
import { panelStoryTask } from './task-panel-story-data';
import { storyClock, storyViewer } from './story-data';

const meta = {
  title: 'Modules/Tasks/Hover card',
  component: TaskHoverCardView,
  args: { task: { ...panelStoryTask, due_date: '2026-10-30' }, viewer: storyViewer, ...storyClock },
  decorators: [
    (Story) => (
      <TaskPeopleProvider>
        <Story />
      </TaskPeopleProvider>
    ),
    (Story) => (
      <main className="space-y-4 bg-bg p-6 text-fg">
        <h1 className="text-xl font-semibold">Task reference</h1>
        <div className="w-80 rounded-md border border-line bg-surface p-4">
          <Story />
        </div>
      </main>
    ),
  ],
} satisfies Meta<typeof TaskHoverCardView>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Restricted: Story = {
  play: async ({ canvasElement }) => {
    const card = within(canvasElement);
    await expect(card.getByRole('img', { name: 'Restricted' })).toBeVisible();
    await expect(card.getByRole('img', { name: 'To do' })).toBeVisible();
    await expect(card.getByText('Oct 30')).toBeVisible();
    await expect(card.getByText('Me')).toBeVisible();
  },
};
export const Suggested: Story = {
  args: {
    task: {
      ...panelStoryTask,
      status: 'suggested',
      assignee_id: null,
      visibility: 'org',
      due_date: null,
    },
  },
  play: async ({ canvasElement }) => {
    const card = within(canvasElement);
    await expect(card.getByRole('img', { name: 'Suggested' })).toBeVisible();
    await expect(card.getByText('Unassigned')).toBeVisible();
    await expect(card.getByText('No due date')).toBeVisible();
  },
};
