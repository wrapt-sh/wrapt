import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, within } from 'storybook/test';
import { TaskSource } from './TaskSource';

const meta = {
  title: 'Modules/Tasks/Source',
  component: TaskSource,
  args: {
    source: {
      ref: 'M-41',
      anchor: '@01:40',
      excerpt: 'Review the invitation flow before the next fictional demo.',
      meta: null,
    },
    renderChip: (ref) => (
      <a
        href={`/r/${ref}`}
        className="rounded-md border border-line-2 bg-surface px-2 py-1 font-mono text-fg underline outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
      >
        {ref}
      </a>
    ),
  },
  decorators: [
    (Story) => (
      <main className="m-6 max-w-xl space-y-3 text-fg">
        <h1 className="text-xl font-semibold">Came from</h1>
        <Story />
      </main>
    ),
  ],
} satisfies Meta<typeof TaskSource>;
export default meta;
type Story = StoryObj<typeof meta>;
export const AnchoredSource: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const chip = canvas.getByRole('link', { name: 'M-41@01:40' });
    chip.focus();
    await expect(chip).toHaveFocus();
    await expect(
      canvas.getByText('Review the invitation flow before the next fictional demo.'),
    ).toBeVisible();
  },
};
export const Manual: Story = {
  args: { source: null },
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByText('Created manually')).toBeVisible();
  },
};
