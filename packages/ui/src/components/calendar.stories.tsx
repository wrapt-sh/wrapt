import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import { Calendar } from './calendar';

function Demo({ initial }: { initial: string | null }) {
  const [value, setValue] = useState<string | null>(initial);
  return (
    <div className="p-6">
      <Calendar value={value} onSelect={setValue} today="2026-10-30" />
      <p data-testid="picked" className="mt-3 text-md text-fg-2">
        {value ?? 'none'}
      </p>
    </div>
  );
}

const meta: Meta<typeof Demo> = {
  title: 'Components/Calendar',
  component: Demo,
  args: { initial: null },
};
export default meta;
type Story = StoryObj<typeof Demo>;

export const Default: Story = {};

export const Selected: Story = { args: { initial: '2026-10-12' } };

/** Click a day to pick it; the next-month button changes the grid. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: 'October 14, 2026' }));
    await expect(canvas.getByTestId('picked')).toHaveTextContent('2026-10-14');
    await userEvent.click(canvas.getByRole('button', { name: 'Next month' }));
    await expect(canvas.getByText('November 2026')).toBeVisible();
  },
};
