import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import { FilterBar } from './FilterBar';

function Demo({
  savedConditions = false,
  initial = 'status:todo priority:high',
}: {
  savedConditions?: boolean;
  initial?: string;
}) {
  const [value, setValue] = useState(initial);
  return (
    <div className="min-h-64 max-w-2xl space-y-4 bg-bg p-6 text-fg">
      <FilterBar value={value} onChange={setValue} savedConditions={savedConditions} />
      <p className="mt-40 text-sm text-fg-2" data-testid="query">
        Running: {value}
      </p>
    </div>
  );
}
const meta = { title: 'Modules/Tasks/Filters', render: () => <Demo /> } satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;
export const Chips: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('textbox', { name: 'Filter tasks' }));
    await userEvent.click(canvas.getByRole('button', { name: 'Edit priority:high' }));
    const edit = canvas.getByRole('textbox', { name: 'Edit filter' });
    await userEvent.clear(edit);
    await userEvent.type(edit, 'priority:urgent{Enter}');
    await expect(canvas.getByRole('textbox', { name: 'Filter tasks' })).toHaveValue(
      'status:todo priority:urgent',
    );
    await userEvent.click(canvas.getByRole('button', { name: 'Remove status:todo' }));
    await expect(canvas.getByRole('textbox', { name: 'Filter tasks' })).toHaveValue(
      'priority:urgent',
    );
  },
};
export const ParseError: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const input = canvas.getByRole('textbox', { name: 'Filter tasks' });
    await userEvent.click(input);
    await userEvent.keyboard('{End} priority:');
    await expect(input).toHaveAttribute('aria-invalid', 'true');
    await expect(canvas.getByRole('status')).toHaveTextContent(/position/);
    await expect(canvas.getByTestId('query')).toHaveTextContent(
      'Running: status:todo priority:high',
    );
  },
};
export const SavedConditions: Story = {
  render: () => <Demo savedConditions />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('textbox', { name: 'Filter tasks' }));
    await expect(canvas.getByText('Saved conditions')).toBeVisible();
    await userEvent.click(canvas.getByRole('button', { name: 'Remove status:todo' }));
    await expect(canvas.getByText('Saved conditions')).toBeVisible();
    await expect(canvas.queryByRole('button', { name: /Remove Saved conditions/ })).toBeNull();
  },
};

export const Compact: Story = {
  render: () => <Demo initial="" />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const input = canvas.getByRole('textbox', { name: 'Filter tasks' });
    await expect(input).toHaveAttribute('placeholder', 'Filter tasks');
    await expect(input.getBoundingClientRect().width).toBe(200);
    await expect(input.getBoundingClientRect().height).toBe(28);
    await userEvent.click(input);
    await expect(input.getBoundingClientRect().width).toBe(360);
    await userEvent.type(input, 'status:todo priority:high');
    await expect(canvas.getByRole('region', { name: 'Filter conditions' })).toBeVisible();
    await userEvent.keyboard('{Escape}');
    await expect(canvas.queryByRole('region', { name: 'Filter conditions' })).toBeNull();
  },
};
