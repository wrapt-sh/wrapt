import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { hasFocusOutline } from '../test/story-utils';
import { Button } from './button';
import {
  Popover,
  PopoverClose,
  PopoverContent,
  PopoverDescription,
  PopoverTitle,
  PopoverTrigger,
} from './popover';

const meta: Meta = {
  title: 'Components/Popover',
  decorators: [
    (Story) => (
      <div className="p-24">
        <Story />
      </div>
    ),
  ],
  render: () => (
    <Popover>
      <PopoverTrigger render={<Button />}>Share</PopoverTrigger>
      <PopoverContent>
        <PopoverTitle>Share this task</PopoverTitle>
        <PopoverDescription>Anyone in the workspace with the link can view it.</PopoverDescription>
        <PopoverClose render={<Button size="sm" />}>Done</PopoverClose>
      </PopoverContent>
    </Popover>
  ),
};
export default meta;
type Story = StoryObj;

/** Opens on click; Esc closes and returns focus to the trigger. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const trigger = within(canvasElement).getByRole('button', { name: 'Share' });
    await userEvent.tab();
    await expect(trigger).toHaveFocus();
    await expect(hasFocusOutline(trigger)).toBe(true);
    await userEvent.click(trigger);
    const dialog = await within(document.body).findByRole('dialog', { name: 'Share this task' });
    await waitFor(() => expect(dialog).toBeVisible());
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(within(document.body).queryByRole('dialog')).toBeNull());
    await expect(trigger).toHaveFocus();
  },
};

/** Left open so axe audits the portaled popup. */
export const Open: Story = {
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Share' }));
    await within(document.body).findByRole('dialog', { name: 'Share this task' });
  },
};

/** Interaction state: open. Popover has no data states. */
export const States: Story = {
  play: async (context) => {
    await Open.play?.(context);
  },
};
