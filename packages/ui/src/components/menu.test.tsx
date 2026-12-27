import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Pencil } from 'lucide-react';
import { describe, expect, it } from 'vitest';
import {
  Menu,
  MenuContent,
  MenuItem,
  MenuSub,
  MenuSubContent,
  MenuSubTrigger,
  MenuTrigger,
  virtualAnchor,
} from './menu';

function Demo() {
  return (
    <Menu defaultOpen>
      <MenuTrigger>Open</MenuTrigger>
      <MenuContent>
        <MenuItem icon={Pencil} hint="Alt F" keys="Alt+F">
          Rename
        </MenuItem>
        <MenuItem checked>Current</MenuItem>
        <MenuItem>Plain</MenuItem>
        <MenuSub>
          <MenuSubTrigger icon={Pencil} hint="S">
            Status
          </MenuSubTrigger>
          <MenuSubContent>
            <MenuItem>Done</MenuItem>
          </MenuSubContent>
        </MenuSub>
      </MenuContent>
    </Menu>
  );
}

describe('virtualAnchor', () => {
  it('is a zero-size rectangle at the point', () => {
    expect(virtualAnchor(12, 34).getBoundingClientRect()).toEqual({
      x: 12,
      y: 34,
      width: 0,
      height: 0,
      top: 34,
      right: 12,
      bottom: 34,
      left: 12,
    });
  });
});

describe('MenuItem', () => {
  it('renders the icon, the hint and the check', async () => {
    render(<Demo />);
    const rename = await screen.findByRole('menuitem', { name: /Rename/ });
    expect(rename.querySelector('[data-slot=icon]')).not.toBeNull();
    expect(rename).toHaveTextContent('Alt F');
    expect(rename).toHaveAttribute('aria-keyshortcuts', 'Alt+F');
    const current = screen.getByRole('menuitem', { name: 'Current' });
    expect(current.querySelector('[data-slot=menu-item-check]')).not.toBeNull();
    const plain = screen.getByRole('menuitem', { name: 'Plain' });
    expect(plain.querySelector('[data-slot=menu-item-check]')).toBeNull();
    expect(plain.querySelector('[data-slot=menu-item-hint]')).toBeNull();
    expect(plain).not.toHaveAttribute('aria-keyshortcuts');
  });
});

describe('MenuSub', () => {
  it('exposes aria-haspopup and aria-expanded on the trigger', async () => {
    render(<Demo />);
    const trigger = await screen.findByRole('menuitem', { name: /Status/ });
    expect(trigger).toHaveAttribute('aria-haspopup', 'menu');
    expect(trigger).toHaveAttribute('aria-expanded', 'false');
    expect(trigger).toHaveTextContent('S');
  });

  it('opens on ArrowRight and closes on ArrowLeft', async () => {
    const user = userEvent.setup();
    render(<Demo />);
    const trigger = await screen.findByRole('menuitem', { name: /Status/ });
    // Keyboard only: a hover would open the submenu without moving focus into it.
    act(() => {
      trigger.focus();
    });
    await waitFor(() => {
      expect(trigger).toHaveFocus();
    });
    await user.keyboard('{ArrowRight}');
    expect(await screen.findByRole('menuitem', { name: 'Done' })).toBeVisible();
    expect(trigger).toHaveAttribute('aria-expanded', 'true');
    await user.keyboard('{ArrowLeft}');
    await waitFor(() => {
      expect(screen.queryByRole('menuitem', { name: 'Done' })).toBeNull();
    });
    expect(screen.getByRole('menuitem', { name: /Status/ })).toBeInTheDocument();
  });

  it('opens on Enter and closes the submenu only on Escape', async () => {
    const user = userEvent.setup();
    render(<Demo />);
    const trigger = await screen.findByRole('menuitem', { name: /Status/ });
    await user.hover(trigger);
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('menuitem', { name: 'Done' })).toBeVisible();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('menuitem', { name: 'Done' })).toBeNull();
    });
  });
});
