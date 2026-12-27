import type { Meta, StoryObj } from '@storybook/react-vite';
import { Kbd } from './kbd';

const meta = { title: 'Components/Kbd', component: Kbd, args: { children: '⌘K' } } satisfies Meta<
  typeof Kbd
>;
export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};

/** Kbd has no interaction states; the data states are the kinds of key it shows. */
export const States: Story = {
  render: () => (
    <div className="flex items-center gap-2 text-fg-2">
      <Kbd>⌘K</Kbd>
      <Kbd>Esc</Kbd>
      <Kbd>Enter</Kbd>
      <Kbd>⇧</Kbd>
      <Kbd>G</Kbd>
      <Kbd>G</Kbd>
    </div>
  ),
};
