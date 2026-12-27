import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { Textarea } from './textarea';

const meta = { title: 'Components/Textarea', component: Textarea } satisfies Meta<typeof Textarea>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  render: () => (
    <div className="flex w-80 flex-col gap-1.25">
      <label htmlFor="comment" className="text-sm font-medium text-fg-2">
        Comment
      </label>
      <Textarea id="comment" rows={3} placeholder="Write a comment…" />
    </div>
  ),
  play: async ({ canvasElement }) => {
    const input = within(canvasElement).getByRole('textbox', { name: 'Comment' });
    await userEvent.type(input, 'Ready for @maya to review.');
    await expect(input).toHaveValue('Ready for @maya to review.');
  },
};
export const Invalid: Story = {
  render: () => (
    <div className="flex w-80 flex-col gap-1.25">
      <label htmlFor="invalid-comment" className="text-sm font-medium text-fg-2">
        Comment
      </label>
      <Textarea id="invalid-comment" rows={3} aria-invalid aria-describedby="comment-error" />
      <p id="comment-error" className="text-sm text-bad-ink">
        Write a comment before sending.
      </p>
    </div>
  ),
};
export const Disabled: Story = {
  args: {
    'aria-label': 'Comment',
    rows: 3,
    disabled: true,
    defaultValue: 'Comments are read-only.',
  },
};
export const AutoHeight: Story = {
  args: {
    'aria-label': 'Comment',
    rows: 2,
    autoHeight: true,
    defaultValue: 'A short comment.\nAdd more lines to grow the field.',
  },
};
