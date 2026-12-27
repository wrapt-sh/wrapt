import type { Meta, StoryObj } from '@storybook/react-vite';
import { useState } from 'react';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { Button } from './button';
import {
  Drawer,
  DrawerBody,
  DrawerClose,
  DrawerContent,
  DrawerDescription,
  DrawerFooter,
  DrawerHeader,
  DrawerTitle,
  DrawerTrigger,
} from './drawer';

function Demo({ long = false, container }: { long?: boolean; container?: HTMLElement | null }) {
  return (
    <Drawer>
      <DrawerTrigger render={<Button />}>Open task</DrawerTrigger>
      <DrawerContent container={container}>
        <DrawerHeader>
          <DrawerTitle>T-142 Fix login redirect</DrawerTitle>
          <DrawerDescription>Opened by Ada Example, 2 days ago.</DrawerDescription>
        </DrawerHeader>
        <DrawerBody>
          {Array.from({ length: long ? 40 : 2 }, (_, i) => (
            <p key={i} className="text-md text-fg-2">
              Note {i + 1}: the redirect drops the return path after the session refresh.
            </p>
          ))}
        </DrawerBody>
        <DrawerFooter>
          <DrawerClose render={<Button />}>Close</DrawerClose>
          <Button variant="primary">Mark done</Button>
        </DrawerFooter>
      </DrawerContent>
    </Drawer>
  );
}

const meta: Meta = {
  title: 'Components/Drawer',
  parameters: { layout: 'fullscreen' },
  render: () => (
    <div className="p-4">
      <Demo />
    </div>
  ),
};
export default meta;
type Story = StoryObj;

/** Same contract as Dialog: focus in, Tab trapped, Esc closes, focus returns, backdrop present. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const body = within(document.body);
    const trigger = within(canvasElement).getByRole('button', { name: 'Open task' });
    await userEvent.click(trigger);
    const drawer = await body.findByRole('dialog', { name: 'T-142 Fix login redirect' });
    await waitFor(() => expect(drawer).toBeVisible());
    await waitFor(() => expect(drawer.contains(document.activeElement)).toBe(true));
    await expect(document.querySelector('[data-slot="drawer-backdrop"]')).not.toBeNull();
    // A short body does not overflow, so it is not a tab stop.
    const shortBody = drawer.querySelector('[data-slot="drawer-body"]');
    await expect(shortBody).not.toBeNull();
    await expect(shortBody?.hasAttribute('tabindex')).toBe(false);
    for (let i = 0; i < 6; i += 1) {
      if (document.activeElement === shortBody) throw new Error('short drawer body took focus');
      await userEvent.tab();
      await waitFor(() => expect(drawer.contains(document.activeElement)).toBe(true));
    }
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(body.queryByRole('dialog')).toBeNull());
    await expect(trigger).toHaveFocus();
  },
};

/** Left open so axe audits the portaled sheet; on a wide screen the sheet is 560 px. */
export const Open: Story = {
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Open task' }));
    const drawer = await within(document.body).findByRole('dialog', {
      name: 'T-142 Fix login redirect',
    });
    await waitFor(() => expect(drawer).toBeVisible());
    await waitFor(() => expect(drawer.getBoundingClientRect().width).toBe(560));
  },
};

/** Open, with footer actions and long content that scrolls in the body. */
export const States: Story = {
  render: () => (
    <div className="p-4">
      <Demo long />
    </div>
  ),
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Open task' }));
    const body = within(document.body);
    const drawer = await body.findByRole('dialog', { name: 'T-142 Fix login redirect' });
    await waitFor(() => expect(drawer).toBeVisible());
    const scroller = drawer.querySelector('[data-slot="drawer-body"]');
    if (!scroller) throw new Error('drawer body not found');
    await expect(scroller.scrollHeight).toBeGreaterThan(scroller.clientHeight);
    // A long body overflows, so it is focusable (keyboard scrolling) and Tab reaches it.
    await waitFor(() => expect(scroller).toHaveAttribute('tabindex', '0'));
    let reached = false;
    for (let i = 0; i < 6 && !reached; i += 1) {
      await userEvent.tab();
      reached = document.activeElement === scroller;
    }
    await expect(reached).toBe(true);
    await expect(body.getByRole('button', { name: 'Mark done' })).toBeVisible();
  },
};

function NarrowScreen() {
  const [screen, setScreen] = useState<HTMLElement | null>(null);
  return (
    // A 390 px "phone" whose transform makes it the containing block of the fixed drawer parts, so
    // the sheet is laid out against 390 px, not the test window.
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

/** Below 600 px the sheet is full width. */
export const Phone390: Story = {
  parameters: { layout: 'centered' },
  render: () => <NarrowScreen />,
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Open task' }));
    const drawer = await within(canvasElement).findByRole('dialog', {
      name: 'T-142 Fix login redirect',
    });
    await waitFor(() => expect(drawer).toBeVisible());
    await waitFor(() => expect(drawer.getBoundingClientRect().width).toBe(390));
  },
};
