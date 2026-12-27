import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { Combobox, type ComboboxOption } from './combobox';

const OPTIONS: ComboboxOption[] = [
  { value: 'frontend', label: 'frontend', color: '#3b82f6' }, // color-check-ignore: label colours are data, not theme colours
  { value: 'backend', label: 'backend', color: '#10b981' }, // color-check-ignore: label colours are data, not theme colours
  { value: 'customer', label: 'customer', color: '#f59e0b' }, // color-check-ignore: label colours are data, not theme colours
  { value: 'design', label: 'design' },
];

function Demo({ initial, canCreate }: { initial: string[]; canCreate: boolean }) {
  const [value, setValue] = useState<string[]>(initial);
  const [options, setOptions] = useState<ComboboxOption[]>(OPTIONS);
  return (
    <div className="w-72 p-6 pb-64">
      <Combobox
        aria-label="Tags"
        placeholder="Add tags…"
        options={options}
        value={value}
        onValueChange={setValue}
        {...(canCreate
          ? {
              onCreate: (name: string) => {
                setOptions((o) => [...o, { value: name, label: name }]);
                setValue((v) => [...v, name]);
              },
              createLabel: (name: string) => `Create tag "${name}"`,
            }
          : {})}
      />
    </div>
  );
}

const meta: Meta<typeof Demo> = {
  title: 'Components/Combobox',
  component: Demo,
  args: { initial: [], canCreate: true },
};
export default meta;
type Story = StoryObj<typeof Demo>;

export const Default: Story = {};

export const WithChips: Story = { args: { initial: ['frontend', 'design'] } };

/** Typing filters the list; an unknown name offers the create item. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const input = within(canvasElement).getByRole('combobox', { name: 'Tags' });
    await userEvent.click(input);
    await userEvent.type(input, 'brand');
    const create = await within(document.body).findByRole('option', {
      name: 'Create tag "brand"',
    });
    await userEvent.click(create);
    await waitFor(() =>
      expect(within(canvasElement).getByRole('button', { name: 'Remove brand' })).toBeVisible(),
    );
  },
};
