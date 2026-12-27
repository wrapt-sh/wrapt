import type { Meta, StoryObj } from '@storybook/react-vite';
import { Copy, Pencil, Trash2, Users } from 'lucide-react';
import { useState } from 'react';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { Icon } from '../glyphs/icon';
import { hasFocusOutline } from '../test/story-utils';
import { Button } from './button';
import { Kbd } from './kbd';
import {
  Menu,
  MenuCheckboxItem,
  MenuContent,
  MenuGroup,
  MenuGroupLabel,
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSeparator,
  MenuShortcut,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
  MenuTrigger,
} from './menu';

function Demo({ onEdit }: { onEdit?: () => void }) {
  const [theme, setTheme] = useState('system');
  const [pinned, setPinned] = useState(true);
  return (
    <Menu>
      <MenuTrigger render={<Button />}>Options</MenuTrigger>
      <MenuContent>
        <MenuItem onClick={onEdit}>
          <Icon icon={Pencil} />
          Edit
          <MenuShortcut>
            <Kbd>E</Kbd>
          </MenuShortcut>
        </MenuItem>
        <MenuItem>
          <Icon icon={Copy} />
          Duplicate
        </MenuItem>
        <MenuItem disabled>
          <Icon icon={Trash2} />
          Delete
        </MenuItem>
        <MenuSeparator />
        <MenuCheckboxItem checked={pinned} onCheckedChange={setPinned}>
          Pinned
        </MenuCheckboxItem>
        <MenuSeparator />
        <MenuGroup>
          <MenuGroupLabel>Theme</MenuGroupLabel>
          <MenuRadioGroup value={theme} onValueChange={setTheme}>
            <MenuRadioItem value="system">System</MenuRadioItem>
            <MenuRadioItem value="light">Light</MenuRadioItem>
            <MenuRadioItem value="dark">Dark</MenuRadioItem>
          </MenuRadioGroup>
        </MenuGroup>
      </MenuContent>
    </Menu>
  );
}

const meta: Meta = {
  title: 'Components/Menu',
  decorators: [
    (Story) => (
      <div className="h-96 w-64 p-3">
        <Story />
      </div>
    ),
  ],
  render: () => <Demo onEdit={fn()} />,
};
export default meta;
type Story = StoryObj;

/** Open with Enter, arrows, radio and checkbox items toggle, Esc closes and returns focus. */
export const Interaction: Story = {
  play: async ({ canvasElement }) => {
    const body = within(document.body);
    const trigger = within(canvasElement).getByRole('button', { name: 'Options' });
    await userEvent.tab();
    await expect(trigger).toHaveFocus();
    await expect(hasFocusOutline(trigger)).toBe(true);
    await userEvent.keyboard('{Enter}');
    const menu = await body.findByRole('menu');
    await waitFor(() => expect(menu).toBeVisible());

    const edit = body.getByRole('menuitem', { name: /Edit/ });
    const duplicate = body.getByRole('menuitem', { name: 'Duplicate' });
    await waitFor(() => expect(edit).toHaveAttribute('data-highlighted'));
    await userEvent.keyboard('{ArrowDown}');
    await waitFor(() => expect(duplicate).toHaveAttribute('data-highlighted'));
    // The keyboard-focused item is outlined, not only tinted.
    await expect(document.activeElement).toBe(duplicate);
    await expect(hasFocusOutline(duplicate)).toBe(true);

    const pinned = body.getByRole('menuitemcheckbox', { name: 'Pinned' });
    await expect(pinned).toHaveAttribute('aria-checked', 'true');
    await userEvent.click(pinned);
    await expect(pinned).toHaveAttribute('aria-checked', 'false');

    const dark = body.getByRole('menuitemradio', { name: 'Dark' });
    await expect(body.getByRole('menuitemradio', { name: 'System' })).toHaveAttribute(
      'aria-checked',
      'true',
    );
    await userEvent.click(dark);
    await expect(dark).toHaveAttribute('aria-checked', 'true');
    await expect(body.getByRole('menuitemradio', { name: 'System' })).toHaveAttribute(
      'aria-checked',
      'false',
    );

    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(body.queryByRole('menu')).toBeNull());
    await expect(trigger).toHaveFocus();
  },
};

/** Left open with an item highlighted, so axe audits the popup and a highlighted item. */
export const Open: Story = {
  play: async ({ canvasElement }) => {
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Options' }));
    const body = within(document.body);
    const menu = await body.findByRole('menu');
    await waitFor(() => expect(menu).toBeVisible());
    await userEvent.hover(body.getByRole('menuitem', { name: 'Duplicate' }));
    await waitFor(() =>
      expect(body.getByRole('menuitem', { name: 'Duplicate' })).toHaveAttribute('data-highlighted'),
    );
  },
};

/** Interaction states: open, highlighted item, disabled item, checked radio and checkbox items. */
export const States: Story = {
  play: async (context) => {
    await Open.play?.(context);
    const body = within(document.body);
    await expect(body.getByRole('menuitem', { name: /Delete/ })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await expect(body.getByRole('menuitemcheckbox', { name: 'Pinned' })).toHaveAttribute(
      'aria-checked',
      'true',
    );
    await expect(body.getByRole('menuitemradio', { name: 'System' })).toHaveAttribute(
      'aria-checked',
      'true',
    );
  },
};

/** A grouped menu with hints, a checked current value and a submenu (ArrowRight/Enter opens, ArrowLeft/Escape closes). */
export const Submenu: Story = {
  render: () => (
    <Menu>
      <MenuTrigger render={<Button />}>Task</MenuTrigger>
      <MenuContent className="rounded-lg">
        <MenuItem icon={Pencil} hint="R">
          Rename
        </MenuItem>
        <MenuSub>
          <MenuSubTrigger icon={Users} hint="S">
            Status
          </MenuSubTrigger>
          <MenuSubContent className="rounded-lg">
            <MenuItem checked>Todo</MenuItem>
            <MenuItem>In progress</MenuItem>
            <MenuItem>Done</MenuItem>
          </MenuSubContent>
        </MenuSub>
        <MenuSeparator />
        <MenuItem icon={Trash2}>Delete</MenuItem>
      </MenuContent>
    </Menu>
  ),
  play: async ({ canvasElement }) => {
    const body = within(document.body);
    await userEvent.click(within(canvasElement).getByRole('button', { name: 'Task' }));
    const trigger = await body.findByRole('menuitem', { name: /Status/ });
    await expect(trigger).toHaveAttribute('aria-haspopup', 'menu');
    // Keyboard only: a hover would open the submenu without moving focus into it.
    trigger.focus();
    await waitFor(async () => {
      await expect(trigger).toHaveFocus();
    });
    await userEvent.keyboard('{ArrowRight}');
    const todo = await body.findByRole('menuitem', { name: 'Todo' });
    await waitFor(async () => {
      await expect(todo).toBeVisible();
    });
    await userEvent.keyboard('{ArrowLeft}');
    await waitFor(async () => {
      await expect(body.queryByRole('menuitem', { name: 'Todo' })).toBeNull();
    });
  },
};
