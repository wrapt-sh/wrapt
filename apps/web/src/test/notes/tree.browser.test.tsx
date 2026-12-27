import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes, resetMockNotes, type NoteRecord, type SpaceRecord } from '@/mocks/notes';
import { commitChange, subIdsFor } from '@/mocks/realtime';
import { resetMockTasks } from '@/mocks/tasks';
import { connected, resetWorld, startApp, stopAllApps } from '../journeys/widget-app';

/*
 * The tree at scale in real Chromium (WK2b D4): 1,200 pages, 400 of them visible
 * rows. Only a window of them may be in the DOM, the active row must stay in view with its true
 * position, and the open page deep in the tree must be opened and scrolled to on load.
 */

beforeEach(async () => {
  await resetWorld();
  resetMockNotes();
  resetMockTasks();
  localStorage.removeItem('wrapt.notes.tree');
});
afterEach(() => {
  stopAllApps();
});
afterAll(() => {
  vi.unstubAllEnvs();
});

const ROOTS = 400;

/** 400 top-level pages in Product, each with a child and a grandchild: N-3 to N-1202. */
function seedLargeTree(): void {
  const product = [...mockNotes.spaces.values()].find((s) => s.name === 'Product') as SpaceRecord;
  mockNotes.notes.clear();
  const template = (number: number, parent: string | null, rank: string): NoteRecord => ({
    id: `0198f0c0-2000-7000-8000-${String(number).padStart(12, '0')}`,
    number,
    key: `N-${String(number)}`,
    spaceId: product.id,
    parent,
    rank,
    title: `Page ${String(number)}`,
    icon: null,
    ownerId: product.owner_id ?? '0192f3a0-0000-7000-8000-000000000001',
    agentPolicy: null,
    version: 1,
    docVersion: 1,
    createdAt: '2026-10-01T10:00:00.000Z',
    updatedAt: '2026-10-01T10:00:00.000Z',
    createdByAgent: false,
    attached: [],
    markdown: '',
    deletedAt: null,
    deletedBy: null,
    trashBatch: null,
  });
  for (let i = 1; i <= ROOTS; i++) {
    const root = 3 * i;
    mockNotes.notes.set(`N-${String(root)}`, template(root, null, i.toString(36).padStart(4, '0')));
    mockNotes.notes.set(`N-${String(root + 1)}`, template(root + 1, `N-${String(root)}`, '0001'));
    mockNotes.notes.set(
      `N-${String(root + 2)}`,
      template(root + 2, `N-${String(root + 1)}`, '0001'),
    );
  }
  mockNotes.nextNumber = 3 * ROOTS + 3;
}

const tree = () => screen.findByRole('tree', { name: 'Pages' });
const items = (el: HTMLElement) => within(el).queryAllByRole('treeitem');
const activeRow = (el: HTMLElement): HTMLElement => {
  const id = el.getAttribute('aria-activedescendant');
  const row = id === null ? null : document.getElementById(id);
  if (!row) throw new Error('the active row is not in the DOM');
  return row;
};
/** What scrolls the tree: the sidebar's middle, with Recents above the rows. */
const scrollerOf = (el: HTMLElement): HTMLElement => {
  const scroller = el.closest<HTMLElement>('[data-notes-scroller]');
  if (!scroller) throw new Error('the tree has no scroller');
  return scroller;
};
const frames = async (count: number): Promise<void> => {
  for (let i = 0; i < count; i++) {
    await new Promise((resolve) => {
      requestAnimationFrame(resolve);
    });
  }
};
const inView = (el: HTMLElement, row: HTMLElement): boolean => {
  const outer = scrollerOf(el).getBoundingClientRect();
  const inner = row.getBoundingClientRect();
  return inner.top >= outer.top - 1 && inner.bottom <= outer.bottom + 1;
};

describe('the page tree with 1,200 pages (WK2b D4)', () => {
  it('renders a window of the 400 visible rows, not all of them', async () => {
    seedLargeTree();
    await startApp('/notes/trash');
    const el = await tree();
    await within(el).findByRole('treeitem', { name: 'Page 3' });
    expect(items(el).length).toBeGreaterThan(5);
    expect(items(el).length).toBeLessThan(100);
    // The scroll height still covers every visible row (400 pages, 6 spaces and the section).
    expect(scrollerOf(el).scrollHeight).toBeGreaterThan(400 * 28);
  });

  it('keeps the active row in view with its true position while ArrowDown is held', async () => {
    seedLargeTree();
    const user = userEvent.setup();
    await startApp('/notes/trash');
    const el = await tree();
    await within(el).findByRole('treeitem', { name: 'Page 3' });
    el.focus();
    // From the section's row to the teamspace.
    await user.keyboard('{ArrowDown}');
    for (let n = 1; n <= 150; n++) {
      await user.keyboard('{ArrowDown}');
      if (n % 25 === 0 || n < 3) {
        const row = activeRow(el);
        // The teamspace is where she stands, so the n-th press lands on the n-th top-level page.
        expect(row).toHaveAttribute('aria-posinset', String(n));
        expect(row).toHaveAttribute('aria-setsize', String(ROOTS));
        expect(row).toHaveAttribute('aria-level', '3');
        await waitFor(() => {
          expect(inView(el, activeRow(el))).toBe(true);
        });
      }
    }
    expect(items(el).length).toBeLessThan(100);
    expect(scrollerOf(el).scrollTop).toBeGreaterThan(0);
  }, 30_000);

  it('jumps to the end and back to the start with End and Home', async () => {
    seedLargeTree();
    const user = userEvent.setup();
    await startApp('/notes/trash');
    const el = await tree();
    await within(el).findByRole('treeitem', { name: 'Page 3' });
    el.focus();
    await user.keyboard('{End}');
    await waitFor(() => {
      const row = activeRow(el);
      expect(row).toHaveAttribute('aria-label', 'Private');
      expect(inView(el, row)).toBe(true);
    });
    expect(activeRow(el)).toHaveAttribute('aria-posinset', '3');
    expect(activeRow(el)).toHaveAttribute('aria-setsize', '3');
    expect(items(el).length).toBeLessThan(100);
    // The browser reports a scroll with the next frame; the tree scrolls from where it is then.
    await frames(2);
    await user.keyboard('{Home}');
    await waitFor(() => {
      const row = activeRow(el);
      expect(row).toHaveAttribute('aria-label', 'Teamspaces');
      expect(inView(el, row)).toBe(true);
    });
    // The first row is at the top, under Recents: the place of the rows was measured right.
    const gap =
      activeRow(el).getBoundingClientRect().top - scrollerOf(el).getBoundingClientRect().top;
    expect(Math.abs(gap)).toBeLessThanOrEqual(1);
  });

  it('keeps the rows in their place when the window grows from phone to desktop width', async () => {
    const [width, height] = [window.innerWidth, window.innerHeight];
    seedLargeTree();
    const user = userEvent.setup();
    await page.viewport(390, 844);
    try {
      await startApp('/notes/trash');
      await within(await tree()).findByRole('treeitem', { name: 'Page 3' });
      await page.viewport(1440, 900);
      await waitFor(() => {
        expect(document.querySelector('[data-notes-scroller]')).not.toBeNull();
      });
      const el = await tree();
      await within(el).findByRole('treeitem', { name: 'Page 3' });
      el.focus();
      // Past the lower edge: a row is in view only when the height above the rows is known again.
      for (let n = 1; n <= 45; n++) await user.keyboard('{ArrowDown}');
      await waitFor(() => {
        expect(scrollerOf(el).scrollTop).toBeGreaterThan(0);
        expect(inView(el, activeRow(el))).toBe(true);
      });
    } finally {
      await page.viewport(width, height);
    }
  });

  it('opens a deep current page (N-1100), scrolls it into view and marks it current', async () => {
    seedLargeTree();
    await startApp('/notes/N-1100');
    const el = await tree();
    const row = await within(el).findByRole('treeitem', { name: 'Page 1100' });
    expect(row).toHaveAttribute('aria-current', 'page');
    expect(row).toHaveAttribute('aria-level', '5');
    expect(row).toHaveAttribute('aria-setsize', '1');
    // The active row is rendered before the list scrolls to it (the range always includes it), so
    // wait for the scroll before looking for its ancestors.
    await waitFor(() => {
      expect(inView(el, row)).toBe(true);
    });
    expect(scrollerOf(el).scrollTop).toBeGreaterThan(0);
    // Its ancestors are open; the pages in between are not rendered.
    expect(await within(el).findByRole('treeitem', { name: 'Page 1098' })).toHaveAttribute(
      'aria-expanded',
      'true',
    );
    expect(el).toHaveAttribute('aria-activedescendant', row.id);
    expect(items(el).length).toBeLessThan(100);
  });

  it('opens a nested page with a cold cache although its section and teamspace were left closed', async () => {
    seedLargeTree();
    const product = [...mockNotes.spaces.values()].find((s) => s.name === 'Product');
    localStorage.setItem(
      'wrapt.notes.tree',
      JSON.stringify({
        user: MOCK_USERS[0]?.user.id,
        open: [],
        closed: ['section:teamspaces', `space:${product?.id ?? ''}`],
      }),
    );
    await startApp('/notes/N-1100');
    const el = await tree();
    const row = await within(el).findByRole('treeitem', { name: 'Page 1100' });
    for (const name of ['Teamspaces', 'Product']) {
      await waitFor(() => {
        // Far above the window; the rows say it when they are scrolled to.
        const open = within(el).queryByRole('treeitem', { name });
        expect(open?.getAttribute('aria-expanded') ?? 'true').toBe('true');
      });
    }
    expect(el).toHaveAttribute('aria-activedescendant', row.id);
    expect(row).toHaveAttribute('aria-current', 'page');
    await waitFor(() => {
      expect(inView(el, row)).toBe(true);
    });
    // Recents load above the rows and push them down: the page stays in view.
    const recents = await screen.findByRole('region', { name: 'Recents' });
    await within(recents).findByRole('link', { name: 'Page 1100' });
    await waitFor(() => {
      expect(inView(el, row)).toBe(true);
    });
  });

  it('refetches the tree when a collection:notes change arrives', async () => {
    await startApp('/notes/trash');
    const el = await tree();
    await within(el).findByRole('treeitem', { name: 'Weekly sync notes' });
    await connected();
    await waitFor(() => {
      expect(subIdsFor('collection:notes').length).toBeGreaterThan(0);
    });
    const note = mockNotes.notes.get('N-6');
    if (!note) throw new Error('fixture missing');
    note.title = 'Renamed on another device';
    note.version += 1;
    commitChange(['entity:N-6', 'collection:notes'], {
      ref: 'N-6',
      event_type: 'notes.note.updated',
      op: 'updated',
      version: note.version,
    });
    expect(
      await within(el).findByRole('treeitem', { name: 'Renamed on another device' }),
    ).toBeInTheDocument();
  });
});
