import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import TaskSearchRow from '../search';

const meta = {
  title: 'Modules/Tasks/Search row',
  component: TaskSearchRow,
  args: {
    item: {
      ref: 'T-1',
      kind: 'task',
      title: 'Prepare the product demo',
      highlights: { title: [[12, 19]], snippet: [] },
      chip: { status: 'in_review' },
    },
  },
  decorators: [
    (Story) => (
      <main className="space-y-4 bg-bg p-6 text-fg">
        <h1 className="text-xl font-semibold">Task search</h1>
        <div className="flex max-w-lg items-center gap-2 rounded-md border border-line bg-surface p-3">
          <Story />
        </div>
      </main>
    ),
  ],
} satisfies Meta<typeof TaskSearchRow>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Highlighted: Story = {
  play: async ({ canvasElement }) => {
    const row = within(canvasElement);
    await expect(row.getByRole('img', { name: 'In review' })).toBeVisible();
    await expect(row.getByText('T-1')).toBeVisible();
    await expect(canvasElement.querySelector('mark')).toHaveTextContent('product');
  },
};
