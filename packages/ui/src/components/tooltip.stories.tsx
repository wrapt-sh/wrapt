import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { Button } from './button';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from './tooltip';

const meta: Meta = {
  title: 'Components/Tooltip',
  decorators: [
    (Story) => (
      <TooltipProvider delay={0}>
        <div className="p-16">
          <Story />
        </div>
      </TooltipProvider>
    ),
  ],
  render: () => (
    <Tooltip>
      <TooltipTrigger render={<Button />}>Archive</TooltipTrigger>
      <TooltipContent>Move to the archive</TooltipContent>
    </Tooltip>
  ),
};
export default meta;
type Story = StoryObj;

/** Opens on keyboard focus, closes on Esc. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const trigger = within(canvasElement).getByRole('button', { name: 'Archive' });
    await userEvent.tab();
    await expect(trigger).toHaveFocus();
    const tip = await within(document.body).findByRole('tooltip');
    await expect(tip).toHaveTextContent('Move to the archive');
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(within(document.body).queryByRole('tooltip')).toBeNull());
  },
};

/** Left open so axe audits the portaled popup. */
export const Open: Story = {
  play: async () => {
    await userEvent.tab();
    await within(document.body).findByRole('tooltip');
  },
};

export const States: Story = {
  play: async (context) => {
    await Open.play?.(context);
  },
};
