import type { Meta, StoryObj } from '@storybook/react-vite';
import { ListChecks } from 'lucide-react';
import { expect, within } from 'storybook/test';
import { withShell } from '@/test/with-shell';
import { EntityChip } from './EntityChip';

const meta = {
  title: 'Shell/EntityChip',
  component: EntityChip,
  decorators: [withShell()],
  render: (args) => (
    <div className="p-4">
      <EntityChip {...args} />
    </div>
  ),
} satisfies Meta<typeof EntityChip>;
export default meta;

type Story = StoryObj<typeof meta>;

const link = (canvasElement: HTMLElement) => within(canvasElement).getByRole('link');

/** SHL-FR-21: the key and the title. */
export const Active: Story = {
  args: { refId: 'T-205', title: 'Comment sorting', state: 'active' },
  play: async ({ canvasElement }) => {
    await expect(link(canvasElement)).toHaveTextContent('T-205 Comment sorting');
    await expect(link(canvasElement)).toHaveAttribute('href', '/r/T-205');
  },
};

export const WithIcon: Story = {
  args: {
    refId: 'T-205',
    title: 'Quality Check: list failing tests in the PR comment',
    icon: <ListChecks size={12} aria-hidden="true" />,
  },
  play: async ({ canvasElement }) => {
    await expect(link(canvasElement)).toHaveTextContent('T-205 Quality Check');
  },
};

/** A long title is cut with an ellipsis, not wrapped. */
export const LongTitle: Story = {
  args: {
    refId: 'T-226',
    title: 'Prep Kestrel intro: research their stack and agent usage before the call on Thursday',
  },
  play: async ({ canvasElement }) => {
    const chip = link(canvasElement);
    await expect(chip.getBoundingClientRect().height).toBeLessThan(30);
  },
};

export const Archived: Story = {
  args: { refId: 'T-205', title: 'Comment sorting', state: 'archived' },
  play: async ({ canvasElement }) => {
    await expect(link(canvasElement)).toHaveTextContent('T-205 Comment sorting archived');
  },
};

/** SHL-FR-21: "C-41 · no access", no title. */
export const Restricted: Story = {
  args: { refId: 'C-41', title: 'Kestrel Robotics', state: 'restricted' },
  play: async ({ canvasElement }) => {
    await expect(link(canvasElement)).toHaveTextContent('C-41 · no access');
    await expect(within(canvasElement).queryByText(/Kestrel/)).toBeNull();
  },
};

/** SHL-FR-21: "T-12 · deleted". */
export const Deleted: Story = {
  args: { refId: 'T-12', state: 'deleted' },
  play: async ({ canvasElement }) => {
    await expect(link(canvasElement)).toHaveTextContent('T-12 · deleted');
  },
};

/** SHL-FR-21: "Not found", the same words for a private and a nonexistent entity. */
export const Unavailable: Story = {
  args: { refId: 'C-99999', state: 'unavailable' },
  play: async ({ canvasElement }) => {
    await expect(link(canvasElement)).toHaveTextContent(/^Not found$/);
    await expect(within(canvasElement).queryByText(/C-99999/)).toBeNull();
  },
};
