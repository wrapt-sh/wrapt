import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { hasFocusOutline } from '../test/story-utils';
import { Button } from './button';
import {
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from './dialog';

function Demo({ long = false, container }: { long?: boolean; container?: HTMLElement | null }) {
  return (
    <Dialog>
      <DialogTrigger render={<Button />}>Rename project</DialogTrigger>
      <DialogContent container={container}>
        <DialogHeader>
          <DialogTitle>Rename project</DialogTitle>
          <DialogDescription>Pick a name the whole team will recognise.</DialogDescription>
        </DialogHeader>
        <DialogBody>
          {long ? (
            Array.from({ length: 24 }, (_, i) => (
              <p key={i} className="text-md text-fg-2">
                Line {i + 1}: the new name appears in the sidebar, in links and in search.
              </p>
            ))
          ) : (
            <p className="text-md text-fg-2">The key stays the same.</p>
          )}
        </DialogBody>
        <DialogFooter>
          <DialogClose render={<Button />}>Cancel</DialogClose>
          <Button variant="primary">Save</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

const meta: Meta = {
  title: 'Components/Dialog',
  parameters: { layout: 'fullscreen' },
  render: () => (
    <div className="p-4">
      <Demo />
    </div>
  ),
};
export default meta;
type Story = StoryObj;

/** Focus moves in, Tab stays inside, Esc closes, focus returns, the backdrop is present. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const body = within(document.body);
    const trigger = within(canvasElement).getByRole('button', { name: 'Rename project' });
    await userEvent.click(trigger);
    const dialog = await body.findByRole('dialog', { name: 'Rename project' });
    await waitFor(() => expect(dialog).toBeVisible());
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
    await expect(document.querySelector('[data-slot="dialog-backdrop"]')).not.toBeNull();
    const close = body.getByRole('button', { name: 'Close' });
    let closeShowedOutline = false;
    for (let i = 0; i < 6; i += 1) {
      await userEvent.tab();
      await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
      if (document.activeElement === close) closeShowedOutline = hasFocusOutline(close);
    }
    await expect(closeShowedOutline).toBe(true);
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(body.queryByRole('dialog')).toBeNull());
    await expect(trigger).toHaveFocus();
  },
};

/** Left open so axe audits the portaled dialog. */
export const Open: Story = {
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Rename project' }));
    const dialog = await within(document.body).findByRole('dialog', { name: 'Rename project' });
    await waitFor(() => expect(dialog).toBeVisible());
    // At desktop width the dialog is centred and 560 px wide.
    await waitFor(() => expect(dialog.getBoundingClientRect().width).toBe(560));
    const box = dialog.getBoundingClientRect();
    await expect(Math.round(box.left + box.width / 2)).toBe(Math.round(window.innerWidth / 2));
    // Vertically centred and sized to its content, not stretched to the viewport.
    await expect(box.top).toBeGreaterThan(0);
    await expect(Math.abs(box.top + box.height / 2 - window.innerHeight / 2)).toBeLessThanOrEqual(
      2,
    );
    await expect(Math.abs(box.height - dialog.scrollHeight)).toBeLessThanOrEqual(2);
    await expect(box.height).toBeLessThan(window.innerHeight / 2);
    // The safe-area margins of the Close button apply to the full-screen layout only.
    const close = within(document.body).getByRole('button', { name: 'Close' });
    await expect(getComputedStyle(close).marginTop).toBe('0px');
    await expect(getComputedStyle(close).marginRight).toBe('0px');
  },
};

/** Open, with footer actions and long content that scrolls inside the dialog. */
export const States: Story = {
  render: () => (
    <div className="p-4">
      <Demo long />
    </div>
  ),
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Rename project' }));
    const body = within(document.body);
    const dialog = await body.findByRole('dialog', { name: 'Rename project' });
    await waitFor(() => expect(dialog).toBeVisible());
    await expect(body.getByRole('button', { name: 'Save' })).toBeVisible();
    await expect(body.getByRole('button', { name: 'Close' })).toBeVisible();
    await expect(dialog.scrollHeight).toBeGreaterThan(dialog.clientHeight);
  },
};

function NarrowScreen() {
  const [screen, setScreen] = useState<HTMLElement | null>(null);
  return (
    // A 390 px "phone" whose transform makes it the containing block of the fixed dialog parts.
    <div
      ref={setScreen}
      className="relative h-150 w-97.5 overflow-hidden bg-bg shadow-[0_0_0_1px_var(--line-2)] [transform:translateZ(0)]"
    >
      <div className="p-4">
        <Demo container={screen} />
      </div>
    </div>
  );
}

/** Below 600 px the dialog is full screen (PRD-00 6.3). */
export const Phone390: Story = {
  parameters: { layout: 'centered' },
  render: () => <NarrowScreen />,
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Rename project' }));
    const dialog = await within(canvasElement).findByRole('dialog', { name: 'Rename project' });
    await waitFor(() => expect(dialog).toBeVisible());
    const screen = canvasElement.querySelector('.relative');
    if (!screen) throw new Error('phone container not found');
    await waitFor(async () => {
      const box = dialog.getBoundingClientRect();
      const frame = screen.getBoundingClientRect();
      await expect(box.width).toBe(390);
      await expect(box.height).toBe(frame.height);
      await expect(box.left).toBe(frame.left);
      await expect(box.top).toBe(frame.top);
    });
    await expect(getComputedStyle(dialog).borderTopLeftRadius).toBe('0px');
  },
};
