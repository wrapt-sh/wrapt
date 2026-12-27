import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockNotes } from '@/mocks/notes';
import { runAxe } from '../axe';
import { open, queryClient, setupNotesWorld } from './harness';

setupNotesWorld();

const tree = () => screen.findByRole('tree', { name: 'Pages' });
const row = (name: string) => screen.getByRole('treeitem', { name });
const titles = (el: HTMLElement) =>
  within(el)
    .getAllByRole('treeitem')
    .map((item) => item.getAttribute('aria-label'));

/** Waits until every space of the fixture has loaded its pages. */
async function loaded() {
  const el = await tree();
  await within(el).findAllByRole('treeitem', {}, { timeout: 10_000 });
  await waitFor(
    () => {
      expect(within(el).queryAllByText('Loading pages…')).toHaveLength(0);
    },
    // Every space's rows may still be loading together on a slow runner.
    { timeout: 10_000 },
  );
  return el;
}

describe('the view bar subtitle (mockup vNotes)', () => {
  it('counts the pages in the tree once every space has loaded', async () => {
    await open('/notes/trash');
    await loaded();
    const count = [...mockNotes.notes.values()].filter((n) => n.deletedAt === null).length;
    const subtitle = await screen.findByText(
      `${String(count)} pages · agents read and write here too`,
    );
    expect(subtitle.closest('[data-view-bar="end"]')).not.toBeNull();
  });
});

describe('the page tree (WK2b D4)', () => {
  it('lists the teamspaces in their section, Shared and Private after them, and the top-level pages', async () => {
    await open('/notes/trash');
    const el = await loaded();
    expect(titles(el)).toEqual([
      'Teamspaces',
      'Product',
      'Product handbook',
      'Weekly sync notes',
      'Engineering',
      'Architecture overview',
      'Growth',
      'Beta feedback summary',
      'Customers',
      'Customer interview template',
      'Leadership, restricted',
      'Hiring plan 2027',
      'Shared',
      'Private',
      'My scratchpad',
    ]);
  });

  it('has one tab stop: the tree names the active row and the rows are not tabbable', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const el = await loaded();
    expect(el).toHaveAttribute('tabindex', '0');
    expect(el.querySelectorAll('[tabindex="0"]')).toHaveLength(0);
    expect(el).toHaveAttribute('aria-activedescendant', row('Teamspaces').id);
    el.focus();
    await user.keyboard('{ArrowDown}{ArrowDown}');
    expect(el).toHaveAttribute('aria-activedescendant', row('Product handbook').id);
  });

  it('gives each row its level, size and position from the data', async () => {
    await open('/notes/trash');
    await loaded();
    expect(row('Teamspaces')).toHaveAttribute('aria-level', '1');
    expect(row('Teamspaces')).toHaveAttribute('aria-setsize', '3');
    expect(row('Shared')).toHaveAttribute('aria-posinset', '2');
    expect(row('Private')).toHaveAttribute('aria-level', '1');
    expect(row('Private')).toHaveAttribute('aria-posinset', '3');
    expect(row('My scratchpad')).toHaveAttribute('aria-level', '2');
    expect(row('Product')).toHaveAttribute('aria-level', '2');
    expect(row('Product')).toHaveAttribute('aria-setsize', '5');
    expect(row('Product')).toHaveAttribute('aria-posinset', '1');
    expect(row('Product handbook')).toHaveAttribute('aria-level', '3');
    expect(row('Product handbook')).toHaveAttribute('aria-setsize', '2');
    expect(row('Weekly sync notes')).toHaveAttribute('aria-posinset', '2');
    expect(row('Product handbook')).toHaveAttribute('aria-expanded', 'false');
    expect(row('Weekly sync notes')).not.toHaveAttribute('aria-expanded');
    expect(row('Product')).toHaveAttribute('aria-expanded', 'true');
  });

  it('opens a page with Enter and expands with the arrow keys', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/trash');
    const el = await loaded();
    el.focus();
    // Right on the open section goes to its first teamspace, and from there to the first page.
    await user.keyboard('{ArrowRight}');
    expect(el).toHaveAttribute('aria-activedescendant', row('Product').id);
    await user.keyboard('{ArrowRight}{ArrowRight}');
    expect(row('Product handbook')).toHaveAttribute('aria-expanded', 'true');
    expect(titles(el).slice(1, 6)).toEqual([
      'Product',
      'Product handbook',
      'Roadmap',
      'Release process',
      'Weekly sync notes',
    ]);
    expect(row('Roadmap')).toHaveAttribute('aria-level', '4');
    // Right on an expanded row goes to its first child; Left goes back to the parent.
    await user.keyboard('{ArrowRight}');
    expect(el).toHaveAttribute('aria-activedescendant', row('Roadmap').id);
    await user.keyboard('{ArrowLeft}');
    expect(el).toHaveAttribute('aria-activedescendant', row('Product handbook').id);
    // Left on an expanded row collapses it.
    await user.keyboard('{ArrowLeft}');
    expect(row('Product handbook')).toHaveAttribute('aria-expanded', 'false');
    await user.keyboard('{Enter}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-1');
    });
  });

  it('jumps with Home and End and finds rows by typing', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const el = await loaded();
    el.focus();
    await user.keyboard('{End}');
    expect(el).toHaveAttribute('aria-activedescendant', row('My scratchpad').id);
    await user.keyboard('{Home}');
    expect(el).toHaveAttribute('aria-activedescendant', row('Teamspaces').id);
    await user.keyboard('w');
    expect(el).toHaveAttribute('aria-activedescendant', row('Weekly sync notes').id);
    await user.keyboard('{Home}cus');
    expect(el).toHaveAttribute('aria-activedescendant', row('Customers').id);
  });

  it('collapses and expands a space', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const el = await loaded();
    el.focus();
    await user.keyboard('{ArrowDown}{ArrowLeft}');
    expect(row('Product')).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('treeitem', { name: 'Weekly sync notes' })).toBeNull();
    await user.keyboard('{ArrowRight}');
    expect(row('Weekly sync notes')).toBeTruthy();
  });

  it('collapses the Teamspaces section from a teamspace, leaving Shared and Private', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const el = await loaded();
    el.focus();
    // Left on an open teamspace closes it, Left again goes to the section, Left closes that.
    await user.keyboard('{ArrowDown}{ArrowLeft}{ArrowLeft}');
    expect(el).toHaveAttribute('aria-activedescendant', row('Teamspaces').id);
    await user.keyboard('{ArrowLeft}');
    expect(titles(el)).toEqual(['Teamspaces', 'Shared', 'Private', 'My scratchpad']);
    await user.click(row('Teamspaces'));
    expect(row('Teamspaces')).toHaveAttribute('aria-expanded', 'true');
    expect(row('Product')).toHaveAttribute('aria-expanded', 'false');
  });

  it('expands the ancestors of the open page and marks it as the current page', async () => {
    await open('/notes/N-4');
    const el = await loaded();
    await waitFor(() => {
      expect(row('Pricing page copy')).toHaveAttribute('aria-current', 'page');
    });
    expect(row('Product handbook')).toHaveAttribute('aria-expanded', 'true');
    expect(row('Roadmap')).toHaveAttribute('aria-expanded', 'true');
    expect(row('Pricing page copy')).toHaveAttribute('aria-level', '5');
    expect(el).toHaveAttribute('aria-activedescendant', row('Pricing page copy').id);
    expect(row('Roadmap')).not.toHaveAttribute('aria-current');
  });

  it('shows "No pages" for a space without pages', async () => {
    mockNotes.notes.delete('N-11');
    await open('/notes/trash');
    const el = await loaded();
    expect(within(el).getByText('No pages')).toBeInTheDocument();
    expect(titles(el)).not.toContain('Customer interview template');
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await open('/notes/N-4');
    await loaded();
    expect(await runAxe(container)).toEqual([]);
  });

  it("opens the active row's actions with Shift+F10 and renames with F2", async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const el = await loaded();
    el.focus();
    await user.keyboard('w');
    await user.keyboard('{Shift>}{F10}{/Shift}');
    expect(await screen.findByRole('menuitem', { name: 'Move to trash' })).toBeInTheDocument();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('menuitem', { name: 'Move to trash' })).toBeNull();
    });
    // The menu loaded on first use; closing it without a choice puts focus back on the tree.
    await waitFor(() => {
      expect(el).toHaveFocus();
    });
    await user.keyboard('{F2}');
    expect(await screen.findByRole('textbox', { name: 'Rename Weekly sync notes' })).toBeVisible();
  });

  it("refetches the tree when the spaces' pages change on the server", async () => {
    await open('/notes/trash');
    const el = await loaded();
    expect(titles(el)).toContain('Weekly sync notes');
    const page = mockNotes.notes.get('N-6');
    if (page) page.title = 'Monday sync';
    await queryClient.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'notes' });
    expect(await within(el).findByRole('treeitem', { name: 'Monday sync' })).toBeInTheDocument();
  });
});

/**
 * Holds every load of the page route until `release`, as the app's split route does while its
 * code loads: the URL is already the page's, and the landing stays on screen. The route object is
 * shared by the file's tests, so `restore` puts its options back.
 */
function holdPageRoute(router: Awaited<ReturnType<typeof open>>['router']) {
  const options = router.routesById['/notes/$key'].options as { loader?: unknown };
  const original = options.loader;
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  options.loader = () => held;
  return {
    release: () => {
      release();
    },
    restore: () => {
      options.loader = original;
    },
  };
}

describe('the Notes landing (WK2b D5)', () => {
  it('redirects to the most recently updated page, replacing the entry', async () => {
    const newest = [...mockNotes.notes.values()]
      .filter((n) => n.deletedAt === null)
      .sort((a, b) => b.updatedAt.localeCompare(a.updatedAt))[0];
    const { router } = await open('/notes');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/notes/${newest?.key ?? ''}`);
    });
    expect(await screen.findByRole('navigation', { name: 'Breadcrumbs' })).toBeInTheDocument();
    // A replace: Back does not return to the landing.
    expect(router.history.length).toBe(1);
  });

  it('keeps the dialog params: the redirected page opens the dialog', async () => {
    const { router } = await open('/notes?attach=T-1');
    expect(
      await screen.findByRole('dialog', { name: 'Attach a page to T-1' }, { timeout: 5000 }),
    ).toBeInTheDocument();
    expect(router.state.location.pathname).toMatch(/^\/notes\/N-\d+$/);
    expect(router.state.location.search).toEqual({ attach: 'T-1' });
  });

  it('keeps the dialog params of a visit that comes while its page loads', async () => {
    const { router } = await open('/notes');
    const page = holdPageRoute(router);
    try {
      await waitFor(() => {
        expect(router.state.location.pathname).toMatch(/^\/notes\/N-\d+$/);
      });
      const handedTo = router.state.location.pathname;
      // The palette's "New page" (`/notes?new=1`) while that page still loads: the landing, still
      // mounted, hands over again, and the page must open with the dialog.
      void router.navigate({ to: '/notes', search: { new: true } });
      await waitFor(() => {
        expect(router.state.location.pathname).toBe(handedTo);
      });
      page.release();
      expect(await screen.findByRole('dialog', { name: 'New page' })).toBeInTheDocument();
      expect(router.state.location.pathname).toBe(handedTo);
      expect(router.state.location.search).toEqual({ new: true });
    } finally {
      page.restore();
    }
  });

  it('says there are no pages when there is nothing, and stays on /notes', async () => {
    mockNotes.notes.clear();
    const { router } = await open('/notes');
    expect(await screen.findByText('No pages yet — create one or import')).toBeInTheDocument();
    expect(router.state.location.pathname).toBe('/notes');
  });
});
