import { TaskPeopleProvider } from './story-people';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { TaskRowView } from './TaskRow';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';

const task = storyRows[0];
if (!task) throw new Error('Missing story task');
const meta = {
  title: 'Modules/Tasks/Row',
  component: TaskRowView,
  args: {
    task,
    viewer: storyViewer,
    types: storyTypes,
    ...storyClock,
    manual: false,
    onMove: () => undefined,
  },
  decorators: [
    (Story) => (
      <TaskPeopleProvider>
        <Story />
      </TaskPeopleProvider>
    ),
    (Story) => (
      <div className="bg-bg py-6 text-fg">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof TaskRowView>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Summary: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('img', { name: 'To do' })).toBeVisible();
    await expect(canvas.getByRole('img', { name: 'Blocked' })).toBeVisible();
    await expect(canvas.queryByRole('button', { name: /^Actions for/ })).toBeNull();
    canvas.getByRole('link', { name: task.title }).focus();
    await userEvent.keyboard('{Shift>}{F10}{/Shift}');
    const item = await within(document.body).findByRole('menuitem', { name: /^Status/ });
    await waitFor(async () => {
      await expect(item).toBeVisible();
    });
    await userEvent.keyboard('{Escape}');
  },
};

export const Selected: Story = { args: { active: true } };
export const Completed: Story = {
  args: { task: { ...task, status: 'done', created_at: '2026-10-20T10:00:00Z' } as typeof task },
};
export const Restricted: Story = {
  args: { task: { ...task, visibility: 'restricted' } },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('img', { name: 'Restricted' })).toBeVisible();
  },
};
