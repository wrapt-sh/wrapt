import { TaskPeopleProvider, storyTeammate } from './story-people';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, userEvent, within } from 'storybook/test';
import { Button } from '@wrapt/ui';
import type { Task } from '../types';
import { TaskPropertiesSidebar } from './TaskPropertiesSidebar';
import { panelStoryTask } from './task-panel-story-data';
import { storyRows, storyTypes, storyViewer } from './story-data';

const meta = {
  title: 'Modules/Tasks/Properties sidebar',
  component: TaskPropertiesSidebar,
  args: {
    task: panelStoryTask,
    types: storyTypes,
    viewer: storyViewer,
    disabled: false,
    onApply: fn(),
  },
  decorators: [
    (Story) => (
      <TaskPeopleProvider>
        <Story />
      </TaskPeopleProvider>
    ),
    (Story) => (
      <main className="m-6 w-58 text-fg">
        <h1 className="mb-4 text-xl font-semibold">Task properties</h1>
        <Story />
      </main>
    ),
  ],
} satisfies Meta<typeof TaskPropertiesSidebar>;
export default meta;
type Story = StoryObj<typeof meta>;
const orgTask: Task = {
  ...panelStoryTask,
  labels: [],
  parent: null,
  due_date: null,
  visibility: 'org',
};
export const OtherAssignee: Story = {
  args: { task: { ...panelStoryTask, assignee_id: storyTeammate.id } },
  play: async ({ canvasElement }) => {
    await expect(
      await within(canvasElement).findByRole('button', {
        name: `Set assignee: ${storyTeammate.display_name}`,
      }),
    ).toHaveTextContent(storyTeammate.display_name);
  },
};
export const Full: Story = {
  play: async ({ canvasElement, args }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('Restricted')).toBeVisible();
    await userEvent.click(canvas.getByRole('button', { name: /^Set status:/ }));
    await userEvent.click(
      await within(document.body).findByRole('option', { name: /In progress/ }),
    );
    await expect(args.onApply).toHaveBeenCalledWith(
      expect.objectContaining({ status: 'in_progress' }),
    );
  },
};
export const Summary: Story = {
  args: { task: storyRows[0] ?? panelStoryTask },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByRole('status', { name: 'Loading visibility' })).toBeVisible();
  },
};
export const ReadOnly: Story = {
  args: { disabled: true },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('button', { name: /^Set status:/ }),
    ).toBeDisabled();
  },
};

export const EmptyReadsAsAction: Story = {
  args: {
    task: orgTask,
    visibilityControl: (
      <div className="space-y-1">
        <Button size="sm" variant="ghost" aria-label="Set visibility: Org">
          Org
        </Button>
      </div>
    ),
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    for (const name of ['Set tags: Add label', 'Set parent: Set parent', 'Set due: Add due date'])
      await expect(canvas.getByRole('button', { name })).toBeVisible();
    await expect(canvas.queryByText('No tags')).toBeNull();
  },
};

/** A narrow window: two columns above the work. */
export const Narrow: Story = {
  args: { grid: true },
  decorators: [
    (Story) => (
      <div className="[container-type:inline-size]" style={{ width: 358 }}>
        <Story />
      </div>
    ),
  ],
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByRole('button', { name: /^Set priority:/ }),
    ).toBeVisible();
  },
};
