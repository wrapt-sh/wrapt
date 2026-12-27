import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import { hasFocusOutline } from '../test/story-utils';
import { Switch } from './switch';

const meta = { title: 'Components/Switch', component: Switch } satisfies Meta<typeof Switch>;
export default meta;
type Story = StoryObj<typeof meta>;

function Labelled({
  id,
  label,
  ...props
}: React.ComponentProps<typeof Switch> & { id: string; label: string }) {
  return (
    <div className="flex items-center gap-2.5">
      <Switch id={id} {...props} />
      <label htmlFor={id} className="text-md text-fg">
        {label}
      </label>
    </div>
  );
}

function Controlled() {
  const [on, setOn] = useState(true);
  return <Labelled id="single" label="Single-key shortcuts" checked={on} onCheckedChange={setOn} />;
}

export const Default: Story = { render: () => <Controlled /> };

/** Off, on, and both disabled: the state is `aria-checked`, the name comes from the label. */
export const States: Story = {
  render: () => (
    <div className="flex flex-col gap-3 bg-surface p-4">
      <Labelled id="off" label="Off" />
      <Labelled id="on" label="On" defaultChecked />
      <Labelled id="off-disabled" label="Off, disabled" disabled />
      <Labelled id="on-disabled" label="On, disabled" defaultChecked disabled />
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const off = canvas.getByRole('switch', { name: 'Off' });
    const on = canvas.getByRole('switch', { name: 'On' });
    await expect(off).toHaveAttribute('aria-checked', 'false');
    await expect(on).toHaveAttribute('aria-checked', 'true');
    await expect(canvas.getByRole('switch', { name: 'Off, disabled' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await expect(canvas.getByRole('switch', { name: 'On, disabled' })).toHaveAttribute(
      'aria-checked',
      'true',
    );

    // A click on the switch and a click on its label both toggle.
    await userEvent.click(off);
    await expect(off).toHaveAttribute('aria-checked', 'true');
    await userEvent.click(canvas.getByText('Off'));
    await expect(off).toHaveAttribute('aria-checked', 'false');

    // The keyboard path: Tab reaches it with a visible focus outline, Space toggles.
    off.focus();
    await userEvent.keyboard('{Tab}');
    await expect(on).toHaveFocus();
    await expect(hasFocusOutline(on)).toBe(true);
    await userEvent.keyboard(' ');
    await expect(on).toHaveAttribute('aria-checked', 'false');
    await userEvent.keyboard(' ');
    await expect(on).toHaveAttribute('aria-checked', 'true');

    // A disabled switch ignores clicks.
    const disabled = canvas.getByRole('switch', { name: 'Off, disabled' });
    await userEvent.click(disabled);
    await expect(disabled).toHaveAttribute('aria-checked', 'false');
  },
};
