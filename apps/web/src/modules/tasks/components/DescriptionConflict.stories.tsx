import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, userEvent, within } from 'storybook/test';
import { DescriptionConflict } from './DescriptionConflict';
import { panelStoryTask } from './task-panel-story-data';

const meta = {
  title: 'Modules/Tasks/Description conflict',
  component: DescriptionConflict,
  args: {
    conflict: {
      current: panelStoryTask,
      theirs: 'Review the invitation flow.',
      mine: 'Review the trial flow.',
      merged_with_markers:
        '<<<<<<< theirs\nReview the invitation flow.\n=======\nReview the trial flow.\n>>>>>>> mine\n',
    },
    disabled: false,
    onSave: fn(),
    onTakeTheirs: fn(),
  },
  decorators: [
    (Story) => (
      <main className="m-6 max-w-2xl text-fg">
        <h1 className="mb-4 text-xl font-semibold">Task description</h1>
        <h2 className="sr-only">Concurrent edits</h2>
        <Story />
      </main>
    ),
  ],
} satisfies Meta<typeof DescriptionConflict>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Resolve: Story = {
  play: async ({ canvasElement, args }) => {
    const canvas = within(canvasElement);
    const merged = canvas.getByRole('textbox', { name: 'Merged description' });
    await userEvent.clear(merged);
    await userEvent.type(merged, 'Review both flows.');
    await userEvent.click(canvas.getByRole('button', { name: 'Save merged description' }));
    await expect(args.onSave).toHaveBeenCalledWith('Review both flows.');
  },
};
export const ExpiredBase: Story = {
  args: { conflict: { current: panelStoryTask, theirs: 'Their text', mine: 'My text' } },
  play: async ({ canvasElement, args }) => {
    const canvas = within(canvasElement);
    await expect(canvas.queryByRole('textbox', { name: 'Merged description' })).toBeNull();
    await userEvent.click(canvas.getByRole('button', { name: 'Take theirs' }));
    await expect(args.onTakeTheirs).toHaveBeenCalled();
  },
};
