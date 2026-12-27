import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, within } from 'storybook/test';
import { Checkbox, type CheckboxProps } from './checkbox';

const meta = { title: 'Components/Checkbox', component: Checkbox } satisfies Meta<typeof Checkbox>;
export default meta;
type Story = StoryObj<typeof meta>;

function Labelled(props: CheckboxProps) {
  return (
    <div className="flex items-center gap-2">
      <Checkbox id="select-task" {...props} />
      <label htmlFor="select-task" className="text-md text-fg">
        Select task
      </label>
    </div>
  );
}

export const Unchecked: Story = {
  render: () => <Labelled />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const checkbox = canvas.getByRole('checkbox', { name: 'Select task' });
    await expect(checkbox).not.toBeChecked();
    await userEvent.click(canvas.getByText('Select task'));
    await expect(checkbox).toBeChecked();
    checkbox.focus();
    await userEvent.keyboard(' ');
    await expect(checkbox).not.toBeChecked();
  },
};
export const Checked: Story = { render: () => <Labelled defaultChecked /> };
export const Indeterminate: Story = {
  render: () => <Labelled indeterminate />,
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByRole('checkbox')).toBePartiallyChecked();
  },
};
export const Disabled: Story = { render: () => <Labelled disabled /> };
