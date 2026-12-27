import { configure, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { mockPhone } from '@/test/phone';
import { open, setupNotesWorld } from './harness';

/* Notes on a phone (OS3e): a horizontal page strip, a 26 px title, a page bar that fits. */
setupNotesWorld();
beforeAll(() => {
  configure({ asyncUtilTimeout: 5000 });
  vi.setConfig({ testTimeout: 15_000 });
});

let restore: (() => void) | undefined;
afterEach(() => {
  restore?.();
  restore = undefined;
});

describe('Notes on a phone', () => {
  it('lays the page tree out as a horizontal strip', async () => {
    restore = mockPhone();
    await open('/notes/N-3');
    const tree = await screen.findByRole('tree', { name: 'Pages' });
    expect(tree.className).toContain('overflow-x-auto');
    expect(tree.className).not.toContain('max-h-[50dvh]');
    const items = await within(tree).findAllByRole('treeitem');
    for (const item of items) expect(item.style.position).not.toBe('absolute');
    const nav = screen.getByRole('navigation', { name: 'Notes' });
    expect(nav.className).not.toContain('max-md:max-h-[40dvh]');
  });

  it('keeps the vertical, windowed tree on desktop', async () => {
    await open('/notes/N-3');
    const tree = await screen.findByRole('tree', { name: 'Pages' });
    expect(tree.className).not.toContain('overflow-x-auto');
    const items = await within(tree).findAllByRole('treeitem');
    expect(items[0]?.style.position).toBe('absolute');
  });

  it('sets the page title at 26 px on a phone and keeps 40 px from tablet up', async () => {
    await open('/notes/N-3');
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    expect(title.className).toContain('max-md:text-[26px]');
    expect(title.className).toContain('text-[40px]');
  });

  it('drops the secondary page-bar labels on a phone so the breadcrumbs do not overlap', async () => {
    await open('/notes/N-3');
    const crumbs = await screen.findByRole('navigation', { name: 'Breadcrumbs' });
    const bar = crumbs.closest('[data-slot="page-bar"]');
    expect(bar).not.toBeNull();
    expect(screen.getByText(/^Edited /).className).toContain('max-md:hidden');
    expect(screen.getByRole('button', { name: 'Share' }).className).toContain('max-md:hidden');
  });

  it('keeps space chips at their full name and makes New page, Library and Trash compact on a phone', async () => {
    restore = mockPhone();
    await open('/notes/N-3');
    const tree = await screen.findByRole('tree', { name: 'Pages' });
    const items = await within(tree).findAllByRole('treeitem');
    const space = items.find((item) => item.getAttribute('aria-label') === 'Product');
    const name = space?.querySelector('[data-space-name]');
    expect(name?.className).not.toContain('truncate');
    expect(name?.className).not.toContain('min-w-0');
    expect(name?.className).toContain('shrink-0');
    const nav = screen.getByRole('navigation', { name: 'Notes' });
    for (const label of ['New page', 'Library', 'Trash']) {
      expect(within(nav).getByText(label).className).toContain('max-md:sr-only');
    }
    expect(within(nav).getByRole('button', { name: 'New page' })).toBeInTheDocument();
    expect(within(nav).getByRole('link', { name: 'Library' })).toBeInTheDocument();
    expect(within(nav).getByRole('link', { name: 'Trash' })).toBeInTheDocument();
    // Recents are one tap away, in the Library.
    expect(within(nav).queryByRole('region', { name: 'Recents' })).toBeNull();
  });

  it('leaves the Access and Members columns out of the Library, with the lock beside the name', async () => {
    restore = mockPhone();
    await open('/notes/library');
    const table = await screen.findByRole('table', { name: 'Teamspaces' });
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((head) => head.textContent),
    ).toEqual(['Name', 'New page']);
    const row = within(table).getByRole('button', { name: 'Pages of Leadership' }).closest('tr');
    expect(row).toHaveTextContent('Restricted');
    await userEvent.click(within(table).getByRole('button', { name: 'Pages of Product' }));
    const page = await within(table).findByRole('link', { name: 'Product handbook' });
    // A wider span would make hidden columns and squeeze the names.
    expect(page.closest('td')).toHaveAttribute('colspan', '2');
  });

  it('shows only the parent crumb and the current page on a phone, with the full path on the nav', async () => {
    restore = mockPhone();
    await open('/notes/N-3');
    const crumbs = await screen.findByRole('navigation', { name: 'Breadcrumbs' });
    const links = within(crumbs).getAllByRole('link');
    const shown = links.filter((link) => !link.className.includes('max-md:hidden'));
    expect(shown).toHaveLength(Math.min(2, links.length));
    expect(shown.at(-1)?.getAttribute('aria-current')).toBe('page');
    const path = crumbs.getAttribute('title') ?? '';
    for (const link of links) expect(path).toContain(link.textContent.trim());
    expect(path).toContain(' / ');
  });
});
