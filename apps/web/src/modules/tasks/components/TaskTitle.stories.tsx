import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, userEvent, within } from 'storybook/test';
import { TaskTitle } from './TaskTitle';

const meta = {
  title: 'Modules/Tasks/Title',
  component: TaskTitle,
  args: { title: 'Make invitations easier to follow', disabled: false, onSave: fn() },
  decorators: [
    (Story) => (
      <main className="m-6 max-w-2xl text-fg">
        <h1 className="mb-4 text-sm text-fg-2">Task</h1>
        <Story />
      </main>
    ),
  ],
} satisfies Meta<typeof TaskTitle>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Rename: Story = {
  play: async ({ canvasElement, args }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: args.title }));
    const input = canvas.getByRole('textbox', { name: 'Title' });
    await expect(input).toHaveFocus();
    await userEvent.clear(input);
    await userEvent.type(input, 'Review the invitation email');
    await userEvent.keyboard('{Enter}');
    await expect(args.onSave).toHaveBeenCalledWith('Review the invitation email');
  },
};
export const Cancel: Story = {
  play: async ({ canvasElement, args }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: args.title }));
    await userEvent.type(canvas.getByRole('textbox', { name: 'Title' }), ' draft');
    await userEvent.keyboard('{Escape}');
    await expect(canvas.getByRole('heading', { name: args.title })).toBeVisible();
    await expect(args.onSave).not.toHaveBeenCalled();
  },
};
export const LargePageTitle: Story = {
  args: { large: true },
  play: async ({ canvasElement, args }) => {
    const heading = within(canvasElement).getByRole('heading', { name: args.title });
    await expect(heading).toHaveClass('text-[24px]');
  },
};
