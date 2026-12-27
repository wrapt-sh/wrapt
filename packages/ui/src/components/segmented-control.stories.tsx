import type { Meta, StoryObj } from '@storybook/react-vite';
import { LayoutGrid, List } from 'lucide-react';
import { useState } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import { SegmentedControl } from './segmented-control';

const meta = {
  title: 'Components/SegmentedControl',
  component: SegmentedControl,
} satisfies Meta<typeof SegmentedControl>;
export default meta;
type Story = StoryObj<typeof meta>;

function Demo() {
  const [view, setView] = useState('chat');
  const [layout, setLayout] = useState('board');
  return (
    <div className="flex flex-col items-start gap-4 bg-surface p-4">
      <SegmentedControl
        label="Thread view"
        value={view}
        onValueChange={setView}
        options={[
          { value: 'chat', label: 'Chat' },
          { value: 'console', label: 'Console' },
        ]}
      />
      <SegmentedControl
        label="Layout"
        value={layout}
        onValueChange={setLayout}
        options={[
          { value: 'board', label: 'Board', icon: <LayoutGrid aria-hidden="true" /> },
          { value: 'list', label: 'List', icon: <List aria-hidden="true" /> },
        ]}
      />
    </div>
  );
}

export const Default: Story = {
  args: { label: 'View', value: 'chat', options: [], onValueChange: () => undefined },
  render: () => <Demo />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const chat = canvas.getByRole('button', { name: 'Chat' });
    await expect(chat).toHaveAttribute('aria-pressed', 'true');
    chat.focus();
    await userEvent.keyboard('{ArrowRight}');
    await expect(canvas.getByRole('button', { name: 'Console' })).toHaveFocus();
    await userEvent.keyboard('{Enter}');
    await expect(canvas.getByRole('button', { name: 'Console' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  },
};
