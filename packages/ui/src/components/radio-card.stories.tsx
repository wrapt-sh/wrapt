import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, within } from 'storybook/test';
import { RadioCardGroup, type RadioCardOption } from './radio-card';

const meta = {
  title: 'Components/RadioCardGroup',
  component: RadioCardGroup,
} satisfies Meta<typeof RadioCardGroup>;
export default meta;
type Story = StoryObj<typeof meta>;

const OPTIONS: RadioCardOption[] = [
  {
    value: 'local',
    title: 'Just me, on this computer',
    description: 'Agents work next to you, in this computer’s folders.',
    recommended: true,
  },
  {
    value: 'server',
    title: 'Just me, on a server',
    description: 'One person, with threads that run on a machine you keep.',
  },
  {
    value: 'team',
    title: 'My team',
    description: 'Several people, invited by email.',
    disabled: true,
    disabledReason: 'Open this page through the server’s public address to choose it.',
  },
];

function Demo({ initial }: { initial: string | null }) {
  const [value, setValue] = useState<string | null>(initial);
  return (
    <div className="max-w-xl">
      <RadioCardGroup
        label="How will you use it"
        options={OPTIONS}
        value={value}
        onValueChange={setValue}
      />
    </div>
  );
}

export const Default: Story = {
  args: {
    label: 'How will you use it',
    options: OPTIONS,
    value: null,
    onValueChange: () => undefined,
  },
  render: () => <Demo initial={null} />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const first = canvas.getByRole('radio', { name: /on this computer/ });
    await userEvent.click(first);
    await expect(first).toBeChecked();
    await userEvent.keyboard('{ArrowRight}');
    await expect(canvas.getByRole('radio', { name: /on a server/ })).toBeChecked();
  },
};

export const Chosen: Story = {
  args: {
    label: 'How will you use it',
    options: OPTIONS,
    value: 'server',
    onValueChange: () => undefined,
  },
  render: () => <Demo initial="server" />,
};
