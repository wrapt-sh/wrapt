import { configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes } from '@/mocks/notes';
import { mockState } from '@/mocks/state';
import { runAxe } from '../axe';
import { open, server, setupNotesWorld } from './harness';

/* The Library (NTS-FR-07; plan notes-sidebar-library D6). */
setupNotesWorld();
// Read when the tests are collected, so not in a hook.
vi.setConfig({ testTimeout: 15_000 });
beforeAll(() => {
  configure({ asyncUtilTimeout: 5000 });
});

const userId = (index: number) => MOCK_USERS[index]?.user.id ?? '';
const table = (name: string) => screen.findByRole('table', { name });
/** The cells of each body row as text. */
const rows = (el: HTMLElement): string[][] =>
  within(el)
    .getAllByRole('row')
    .slice(1)
    .map((row) =>
      within(row)
        .getAllByRole('cell')
        .map((cell) => cell.textContent.trim()),
    );
const names = (el: HTMLElement) => rows(el).map((cells) => cells[0]);
function opened(index: number, refs: readonly string[], minutesAgo: readonly number[]): void {
  mockState.visits.set(
    userId(index),
    refs.map((ref, i) => ({
      ref,
      visited_at: new Date(Date.now() - (minutesAgo[i] ?? 0) * 60_000).toISOString(),
    })),
  );
}

describe('Teamspaces', () => {
  it('lists each teamspace with who can open it, and not the private space', async () => {
    await open('/notes/library');
    expect(await screen.findByRole('heading', { level: 1, name: 'Library' })).toBeVisible();
    expect(screen.getByRole('tab', { name: 'Teamspaces' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    const body = rows(await table('Teamspaces'));
    // The tile's letter stands before the name; a restricted one also says so for a phone.
    expect(body.map((cells) => cells.slice(1, 3))).toEqual([
      ['Workspace', 'Everyone'],
      ['Workspace', 'Everyone'],
      ['Workspace', 'Everyone'],
      ['Workspace', 'Everyone'],
      ['Restricted', '1'],
    ]);
    const el = await table('Teamspaces');
    expect(
      within(el)
        .getAllByRole('button', { name: /^Pages of / })
        .map((b) => b.getAttribute('aria-label')),
    ).toEqual(
      ['Product', 'Engineering', 'Growth', 'Customers', 'Leadership'].map((n) => `Pages of ${n}`),
    );
  });

  it('opens a teamspace and its pages, and a page', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/library');
    const el = await table('Teamspaces');
    await user.click(within(el).getByRole('button', { name: 'Pages of Product' }));
    const handbook = await within(el).findByRole('button', { name: 'Pages of Product handbook' });
    expect(handbook).toHaveAttribute('aria-expanded', 'false');
    await user.click(handbook);
    expect(await within(el).findByRole('link', { name: 'Roadmap' })).toBeInTheDocument();
    expect(handbook).toHaveAttribute('aria-expanded', 'true');
    // What is open stays while she looks at another tab.
    await user.click(screen.getByRole('tab', { name: 'Private' }));
    await table('Private pages');
    await user.click(screen.getByRole('tab', { name: 'Teamspaces' }));
    const again = await table('Teamspaces');
    await user.click(await within(again).findByRole('link', { name: 'Roadmap' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-2');
    });
  });

  it('adds a page to a teamspace, not where she can only read', async () => {
    const user = userEvent.setup();
    await open('/notes/library', { user: 1 });
    const el = await table('Teamspaces');
    expect(within(el).getByRole('button', { name: 'New page in Customers' })).toBeDisabled();
    await user.click(within(el).getByRole('button', { name: 'New page in Growth' }));
    const growth = [...mockNotes.spaces.values()].find((s) => s.name === 'Growth');
    await waitFor(() => {
      expect(mockNotes.writes.at(-1)).toMatchObject({
        method: 'POST',
        body: { space_id: growth?.id, title: 'Untitled' },
      });
    });
  });

  it('makes a teamspace with the existing dialog', async () => {
    const user = userEvent.setup();
    await open('/notes/library');
    const main = (await screen.findByRole('heading', { level: 1, name: 'Library' })).parentElement;
    if (!main) throw new Error('no header');
    await user.click(within(main).getByRole('button', { name: 'New teamspace' }));
    const dialog = await screen.findByRole('dialog', { name: 'New teamspace' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Support');
    await user.click(within(dialog).getByRole('button', { name: 'Create teamspace' }));
    expect(
      await within(await table('Teamspaces')).findByRole('button', { name: 'Pages of Support' }),
    ).toBeInTheDocument();
  });

  it('says so when a project has none', async () => {
    for (const space of mockNotes.spaces.values()) {
      if (space.kind !== 'private') mockNotes.spaces.delete(space.id);
    }
    await open('/notes/library');
    expect(await screen.findByText('No teamspaces yet.')).toBeInTheDocument();
  });

  it('offers Retry when the teamspaces cannot load', async () => {
    const user = userEvent.setup();
    server.use(http.get('/api/v1/notes/spaces', () => new Response(null, { status: 400 })));
    await open('/notes/library');
    const panel = await screen.findByRole('tabpanel');
    expect(await within(panel).findByRole('alert')).toHaveTextContent(
      'Could not load the teamspaces.',
    );
    server.resetHandlers();
    await user.click(within(panel).getByRole('button', { name: 'Retry' }));
    expect(await table('Teamspaces')).toBeInTheDocument();
  });

  it("offers Retry when a teamspace's pages cannot load, also in a search", async () => {
    const user = userEvent.setup();
    const broken = () => {
      server.use(
        http.get('/api/v1/notes/spaces/:id/tree', () => new Response(null, { status: 400 })),
      );
    };
    broken();
    await open('/notes/library');
    const el = await table('Teamspaces');
    await user.click(within(el).getByRole('button', { name: 'Pages of Product' }));
    expect(await within(el).findByText('Could not load the pages')).toBeInTheDocument();
    await user.type(screen.getByRole('searchbox', { name: 'Search teamspaces' }), 'road');
    expect(
      (await within(el).findAllByRole('button', { name: /^Retry: pages of / })).length,
    ).toBeGreaterThan(1);
    server.resetHandlers();
    await user.click(within(el).getByRole('button', { name: 'Retry: pages of Product' }));
    expect(await within(el).findByRole('link', { name: 'Roadmap' })).toBeInTheDocument();
  });
});

describe('Recents and Private', () => {
  it('lists every page she opened, with its place and when', async () => {
    opened(0, ['N-12', 'N-6', 'N-13'], [4, 180, 60 * 24]);
    await open('/notes/library?tab=recents');
    const body = rows(await table('Recent pages'));
    await waitFor(async () => {
      expect(rows(await table('Recent pages'))[0]?.[1]).toBe('Leadership');
    });
    expect(body).toHaveLength(3);
    expect(rows(await table('Recent pages')).map((cells) => [cells[0], cells[2]])).toEqual([
      [expect.stringContaining('Hiring plan 2027') as string, '4 minutes ago'],
      ['Weekly sync notes', '3 hours ago'],
      [expect.any(String) as string, 'yesterday'],
    ]);
  });

  it("lists the person's own pages, and offers the first one", async () => {
    const user = userEvent.setup();
    await open('/notes/library?tab=private');
    expect(names(await table('Private pages'))).toEqual(['My scratchpad']);
    const page = [...mockNotes.notes.values()].find((n) => n.title === 'My scratchpad');
    if (page) mockNotes.notes.delete(page.key);
    const { queryClient } = await import('./harness');
    await queryClient.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'notes' });
    const panel = await screen.findByRole('tabpanel');
    expect(await within(panel).findByText('No private pages yet.')).toBeInTheDocument();
    await user.click(within(panel).getByRole('button', { name: 'New page' }));
    await waitFor(() => {
      expect(mockNotes.writes.at(-1)).toMatchObject({
        method: 'POST',
        body: { title: 'Untitled' },
      });
    });
  });
});

describe('the tabs and the search', () => {
  it('puts the tab in the URL, without the default one', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/library?tab=nonsense');
    expect(await screen.findByRole('tab', { name: 'Teamspaces' })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await user.click(screen.getByRole('tab', { name: 'Private' }));
    await waitFor(() => {
      expect(router.state.location.href).toBe('/notes/library?tab=private');
    });
    // Arrow keys move between the tabs.
    for (const tab of ['shared', 'recents']) {
      await user.keyboard('{ArrowLeft}');
      await waitFor(() => {
        expect(router.state.location.href).toBe(`/notes/library?tab=${tab}`);
      });
    }
    await user.keyboard('{ArrowLeft}');
    await waitFor(() => {
      expect(router.state.location.href).toBe('/notes/library');
    });
  });

  it('finds pages in teamspaces that were never opened, and keeps the text across tabs', async () => {
    const user = userEvent.setup();
    await open('/notes/library');
    await table('Teamspaces');
    const search = screen.getByRole('searchbox', { name: 'Search teamspaces' });
    await user.type(search, 'hiring');
    await waitFor(async () => {
      const el = await table('Teamspaces');
      expect(
        within(el)
          .getAllByRole('link')
          .map((a) => a.textContent),
      ).toEqual([expect.stringContaining('Hiring plan 2027') as string]);
    });
    await user.clear(search);
    await user.type(search, 'pricing');
    const el = await table('Teamspaces');
    expect(await within(el).findByRole('link', { name: 'Pricing page copy' })).toBeInTheDocument();
    expect(within(el).getByText('Product handbook / Roadmap')).toBeInTheDocument();
    await user.click(screen.getByRole('tab', { name: 'Private' }));
    expect(await screen.findByText('No pages match “pricing”.')).toBeInTheDocument();
    expect(screen.getByRole('searchbox', { name: 'Search private' })).toHaveValue('pricing');
  });

  it('has no serious accessibility violations in any tab', async () => {
    const user = userEvent.setup();
    opened(0, ['N-12', 'N-6'], [4, 180]);
    const { container } = await open('/notes/library');
    const el = await table('Teamspaces');
    await user.click(within(el).getByRole('button', { name: 'Pages of Product' }));
    await within(el).findByRole('link', { name: 'Product handbook' });
    expect(await runAxe(container)).toEqual([]);
    await user.click(screen.getByRole('tab', { name: 'Recents' }));
    await table('Recent pages');
    expect(await runAxe(container)).toEqual([]);
    await user.click(screen.getByRole('tab', { name: 'Private' }));
    await table('Private pages');
    expect(await runAxe(container)).toEqual([]);
  });
});
