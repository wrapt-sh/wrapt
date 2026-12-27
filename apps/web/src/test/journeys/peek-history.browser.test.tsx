import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useSyncExternalStore } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import { EntityChip } from '@/shell/entity/EntityChip';
import { EntityLink } from '@/shell/entity/EntityLink';
import { usePeekInvokerStore } from '@/shell/peek/invoker-store';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';

/** Lets a test remove the chip while a peek is open. */
const chipStore = (() => {
  let removed = false;
  const listeners = new Set<() => void>();
  return {
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    snapshot: () => removed,
    set: (value: boolean) => {
      removed = value;
      for (const listener of listeners) listener();
    },
  };
})();

function Page() {
  const removed = useSyncExternalStore(chipStore.subscribe, chipStore.snapshot);
  return (
    <div className="flex flex-col gap-2 p-4">
      {!removed && <EntityChip refId="T-205" title="Quality Check: list failing tests" />}
      <EntityLink refId="N-1">Pricing note</EntityLink>
    </div>
  );
}

type Rendered = Awaited<ReturnType<typeof renderLinks>>;
const peekOf = (router: Rendered['router']) =>
  (router.state.location.search as { peek?: string }).peek;
const index = (router: Rendered['router']) => router.history.location.state.__TSR_index;

function open(url = '/', entries?: string[]) {
  return renderLinks(Page, {
    services: createFixtureServices({ role: 'admin' }),
    url,
    ...(entries ? { entries } : {}),
  });
}

const chip = () => screen.getByRole('link', { name: /T-205 Quality Check/ });
const drawer = () => screen.findByRole('dialog');
const h1 = () => screen.getByRole('heading', { level: 1 });
const taskTitle = () =>
  screen.findByRole('heading', { name: 'Quality Check: list failing tests in the PR comment' });

beforeEach(() => {
  usePeekInvokerStore.getState().clear();
  chipStore.set(false);
});

describe('peek history in Chromium', () => {
  it('@SHL-FR-20 @SHL-FR-23 a chip click puts peek in the URL, adds one entry and focuses the title', async () => {
    const user = userEvent.setup();
    const { router } = await open();
    expect(router.history.length).toBe(1);
    await user.click(chip());
    const title = await taskTitle();
    await waitFor(() => {
      expect(title).toHaveFocus();
    });
    expect(peekOf(router)).toBe('T-205');
    expect(router.history.length).toBe(2);
    expect(index(router)).toBe(1);
    expect(await drawer()).toBeVisible();
  });

  it('@SHL-FR-23 the polite live region stays reachable while the modal drawer is open', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(chip());
    await drawer();
    const region = screen
      .getAllByRole('status', { hidden: true })
      .find((el) => el.getAttribute('aria-live') === 'polite');
    expect(region).toBeDefined();
    expect(region?.closest('[aria-hidden="true"], [inert]')).toBeNull();
  });

  it('@SHL-FR-23 a click on a link inside the peek replaces it: no new entry', async () => {
    const user = userEvent.setup();
    const { router } = await open();
    await user.click(chip());
    await taskTitle();
    await user.click(within(await drawer()).getByRole('link', { name: 'Note N-1' }));
    await waitFor(() => {
      expect(peekOf(router)).toBe('N-1');
    });
    expect(router.history.length).toBe(2);
    expect(index(router)).toBe(1);
    expect(await screen.findByRole('heading', { name: 'Acme positioning v3' })).toBeVisible();
  });

  it('@SHL-FR-23 Back closes the peek, returns to the page before the click and focuses the chip', async () => {
    const user = userEvent.setup();
    const { router } = await open();
    await user.click(chip());
    await taskTitle();
    await user.click(within(await drawer()).getByRole('link', { name: 'Note N-1' }));
    await waitFor(() => {
      expect(peekOf(router)).toBe('N-1');
    });
    act(() => {
      router.history.back();
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(peekOf(router)).toBeUndefined();
    expect(router.state.location.pathname).toBe('/');
    expect(index(router)).toBe(0);
    await waitFor(() => {
      expect(chip()).toHaveFocus();
    });
  });

  it('@SHL-FR-23 a deep link with ?peek= opens the drawer without adding an entry', async () => {
    const { router } = await open('/?peek=T-205');
    expect(await drawer()).toBeVisible();
    await taskTitle();
    expect(router.history.length).toBe(1);
  });

  it('@SHL-FR-23 Close on a deep link removes peek with a replace and focuses the h1', async () => {
    const user = userEvent.setup();
    const { router } = await open('/?peek=T-205');
    await user.click(await screen.findByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(peekOf(router)).toBeUndefined();
    expect(router.history.length).toBe(1);
    expect(index(router)).toBe(0);
    await waitFor(() => {
      expect(h1()).toHaveFocus();
    });
  });

  it('@SHL-FR-23 Close on a pushed peek goes back and focuses the chip', async () => {
    const user = userEvent.setup();
    const { router } = await open();
    await user.click(chip());
    await taskTitle();
    await user.click(screen.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(index(router)).toBe(0);
    await waitFor(() => {
      expect(chip()).toHaveFocus();
    });
  });

  it('@SHL-FR-23 Esc closes the peek once and returns focus to the chip', async () => {
    const user = userEvent.setup();
    // A page before the one with the chip, so a second Back would be visible.
    const { router } = await open('/', ['/inbox', '/']);
    await user.click(chip());
    await taskTitle();
    expect(index(router)).toBe(2);
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(peekOf(router)).toBeUndefined();
    // One Back, not two: Esc must not close through both Base UI and the shortcut scope.
    expect(router.state.location.pathname).toBe('/');
    expect(index(router)).toBe(1);
    await waitFor(() => {
      expect(chip()).toHaveFocus();
    });
  });

  it('@SHL-FR-23 a scrim click closes the peek and returns focus to the chip', async () => {
    const user = userEvent.setup();
    const { router } = await open();
    await user.click(chip());
    await taskTitle();
    const backdrop = document.querySelector<HTMLElement>('[data-slot="drawer-backdrop"]');
    expect(backdrop).not.toBeNull();
    await user.click(backdrop as HTMLElement);
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(index(router)).toBe(0);
    await waitFor(() => {
      expect(chip()).toHaveFocus();
    });
  });

  it('@SHL-FR-23 with the chip removed while the peek is open, focus goes to the h1', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(chip());
    await taskTitle();
    act(() => {
      chipStore.set(true);
    });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await waitFor(() => {
      expect(h1()).toHaveFocus();
    });
  });

  it('@SHL-FR-20 a Shift-click on a chip goes to the full page, not the peek', async () => {
    const user = userEvent.setup();
    const { router } = await open();
    await user.keyboard('{Shift>}');
    await user.click(chip());
    await user.keyboard('{/Shift}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-205');
    });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('@SHL-FR-23 leaving the page with a peek open: Back reopens it, Close goes back once more', async () => {
    const user = userEvent.setup();
    const { router } = await open();
    expect(router.history.length).toBe(1);

    // Open: pushed, entry 1 of 2.
    await user.click(chip());
    await taskTitle();
    expect(router.history.length).toBe(2);
    expect(index(router)).toBe(1);

    // A module-rail link while the peek is open pushes the new route without `peek`. A real pointer
    // cannot reach it (the modal drawer's scrim takes the click), so the link is clicked in the DOM,
    // the way the palette or a shortcut that passes the overlay would navigate.
    act(() => {
      screen.getByRole('link', { name: 'Inbox', hidden: true }).click();
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/inbox');
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(peekOf(router)).toBeUndefined();
    expect(router.history.length).toBe(3);
    expect(index(router)).toBe(2);

    // Back: the page with the peek open again.
    act(() => {
      router.history.back();
    });
    expect(await drawer()).toBeVisible();
    await taskTitle();
    expect(router.state.location.pathname).toBe('/');
    expect(peekOf(router)).toBe('T-205');
    expect(router.history.length).toBe(3);
    expect(index(router)).toBe(1);

    // Close: the entry was pushed, so back once more, to the page before the peek.
    await user.click(screen.getByRole('button', { name: 'Close' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(peekOf(router)).toBeUndefined();
    expect(router.state.location.pathname).toBe('/');
    expect(router.history.length).toBe(3);
    expect(index(router)).toBe(0);
  });
});
