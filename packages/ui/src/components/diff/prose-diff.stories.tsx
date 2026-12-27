import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { Markdown } from '../markdown';
import { ProseDiff } from './prose-diff';

const meta = {
  title: 'Components/ProseDiff',
  component: ProseDiff,
  decorators: [
    (Story) => (
      <div className="max-w-4xl bg-surface p-5">
        <Story />
      </div>
    ),
  ],
  args: {
    before:
      '## Release notes\n\nReview the old title for [[T-205]].\n\n- Check the source\n- Publish later',
    after:
      '## Release notes\n\nReview the new title for [[T-205]].\n\n- Check the source\n- Publish after approval',
  },
} satisfies Meta<typeof ProseDiff>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Inline: Story = {
  play: async ({ canvasElement }) => {
    const region = within(canvasElement).getByRole('region', { name: 'Text changes' });
    await expect(region).toHaveAttribute('data-layout', 'inline');
    region.focus();
    await userEvent.keyboard('n');
    await expect(canvasElement.querySelector('del')).toHaveFocus();
    await userEvent.keyboard('n');
    await expect(canvasElement.querySelector('ins')).toHaveFocus();
  },
};

export const SideBySide: Story = {
  args: { layout: 'side-by-side' },
};

export const Fallback: Story = {
  args: {
    before: 'Original paragraph. '.repeat(1600),
    after: 'Rewritten paragraph. '.repeat(1600),
  },
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).getByText('Too many changes to compare word by word'),
    ).toBeVisible();
    await expect(canvasElement.querySelectorAll('del, ins')).toHaveLength(2);
  },
};

export const WithPreview: Story = {
  args: { renderPreview: (markdown) => <Markdown markdown={markdown} /> },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: 'Preview' }));
    await expect(canvas.getByRole('heading', { name: 'Release notes' })).toBeVisible();
    await expect(canvas.queryByText('removed:')).not.toBeInTheDocument();
  },
};
