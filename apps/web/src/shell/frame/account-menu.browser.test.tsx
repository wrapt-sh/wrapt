import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { renderApp } from '@/test/render-app';

const trigger = () => screen.getByRole('button', { name: /^Account menu/ });
const items = () => screen.getAllByRole('menuitem');

let slow: HTMLStyleElement | undefined;

beforeEach(() => {
  localStorage.clear();
  // A long opening transition makes the window in which the user can act before
  // `onOpenChangeComplete` fires wide and deterministic.
  slow = document.createElement('style');
  slow.textContent = '[data-slot="menu-content"] { transition-duration: 700ms !important; }';
  document.head.append(slow);
});

afterEach(() => {
  slow?.remove();
});

describe('account menu focus handoff (real Chromium)', () => {
  it('a first keyboard open still focuses the first item once the menu has opened', async () => {
    const user = userEvent.setup();
    await renderApp('/');
    trigger().focus();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: 'Profile' }));
    });
  });

  it('a later open does not pull focus back after the user moved it during the transition', async () => {
    const user = userEvent.setup();
    await renderApp('/');
    trigger().focus();
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(screen.getByRole('menuitem', { name: 'Profile' })).toHaveFocus();
    });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('menuitem', { name: 'Profile' })).toBeNull();
    });
    expect(trigger()).toHaveFocus();

    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(document.activeElement?.getAttribute('role')).toMatch(/^menuitem/);
    });
    // Still inside the 700 ms opening transition.
    await user.keyboard('{ArrowDown}');
    const moved = document.activeElement;
    expect(moved?.getAttribute('role')).toMatch(/^menuitem/);
    const index = items().indexOf(moved as HTMLElement);
    expect(index).toBeGreaterThan(0);

    // Let the transition finish and the handoff (if any) run.
    await new Promise((resolve) => setTimeout(resolve, 1000));
    expect(document.activeElement).toBe(moved);
  });
});
