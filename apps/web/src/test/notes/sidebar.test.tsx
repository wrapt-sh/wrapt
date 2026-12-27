import { onlineManager } from '@tanstack/react-query';
import { act, cleanup, configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { clearClientState, NOTES_TREE_KEY } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes } from '@/mocks/notes';
import { mockState } from '@/mocks/state';
import { runAxe } from '../axe';
import { open, server, setupNotesWorld, signIn } from './harness';

/*
 * The Notes sidebar (NTS-FR-06, NTS-FR-08; plan notes-sidebar-library D1 to D5): New page, Library,
 * Recents, what is remembered, Trash. The tree itself is in `tree.test.tsx`.
 */
setupNotesWorld();
// Read when the tests are collected, so not in a hook.
vi.setConfig({ testTimeout: 15_000 });
beforeAll(() => {
  configure({ asyncUtilTimeout: 5000 });
});

const sidebar = () => screen.findByRole('navigation', { name: 'Notes' });
const userId = (index: number) => MOCK_USERS[index]?.user.id ?? '';
const spaceNamed = (name: string) =>
  [...mockNotes.spaces.values()].find((s) => s.name === name && s.kind !== 'private');
const privateSpace = (index: number) =>
  [...mockNotes.spaces.values()].find((s) => s.kind === 'private' && s.owner_id === userId(index));

/** What a person opened, newest first, one minute apart. */
function opened(index: number, refs: readonly string[]): void {
  const now = Date.now() - 60 * 60_000;
  mockState.visits.set(
    userId(index),
    refs.map((ref, i) => ({ ref, visited_at: new Date(now - i * 60_000).toISOString() })),
  );
}
const recents = () => screen.findByRole('region', { name: 'Recents' });
async function recentTitles(): Promise<string[]> {
  const list = await within(await recents()).findByRole('list');
  return within(list)
    .getAllByRole('link')
    .map((link) => link.lastElementChild?.textContent ?? '');
}

describe('the top of the sidebar', () => {
  it('makes a page in the private space and opens it, ready for its title', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/trash');
    const button = await within(await sidebar()).findByRole('button', { name: 'New page' });
    await waitFor(() => {
      expect(button).toHaveAttribute('title', 'New page in Private');
    });
    await user.click(button);
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/notes\/N-\d+$/);
    });
    expect(mockNotes.writes.at(-1)).toMatchObject({
      method: 'POST',
      path: '/api/v1/notes',
      body: { space_id: privateSpace(0)?.id, title: 'Untitled' },
    });
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    expect(title).toHaveValue('');
    await waitFor(() => {
      expect(title).toHaveFocus();
    });
  });

  it('asks for a teamspace when there is no private space to write to', async () => {
    const user = userEvent.setup();
    signIn(0);
    const own = privateSpace(0);
    if (own) mockNotes.spaces.delete(own.id);
    server.use(
      http.get('/api/v1/notes/spaces', async ({ request }) => {
        const all = await fetchOriginalSpaces(request);
        return Response.json({ items: all.filter((s) => s.kind !== 'private') });
      }),
    );
    await open('/notes/trash');
    const button = await within(await sidebar()).findByRole('button', { name: 'New page' });
    await screen.findByRole('treeitem', { name: 'Product' });
    expect(button).toHaveAttribute('title', 'New page');
    await user.click(button);
    expect(await screen.findByRole('dialog', { name: 'New page' })).toBeInTheDocument();
    server.resetHandlers();
  });

  it('is disabled with the reason where she may add nothing, and offline', async () => {
    server.use(
      http.get('/api/v1/notes/spaces', async ({ request }) => {
        const all = await fetchOriginalSpaces(request);
        return Response.json({ items: all.map((s) => ({ ...s, my_role: 'viewer' })) });
      }),
    );
    await open('/notes/trash');
    const button = await within(await sidebar()).findByRole('button', { name: 'New page' });
    await waitFor(() => {
      expect(button).toBeDisabled();
    });
    expect(button).toHaveAttribute('title', 'You cannot add pages here.');
    cleanup();
    server.resetHandlers();

    signIn(0);
    await open('/notes/trash');
    const again = await within(await sidebar()).findByRole('button', { name: 'New page' });
    await screen.findByRole('treeitem', { name: 'Product' });
    expect(again).toBeEnabled();
    act(() => {
      onlineManager.setOnline(false);
    });
    await waitFor(() => {
      expect(again).toBeDisabled();
    });
  });

  it('marks the Library and the Trash as the current page', async () => {
    const { router } = await open('/notes/library?tab=private');
    const nav = await sidebar();
    const library = within(nav).getByRole('link', { name: 'Library' });
    expect(library).toHaveAttribute('aria-current', 'page');
    expect(within(nav).getByRole('link', { name: 'Trash' })).not.toHaveAttribute('aria-current');
    await userEvent.click(within(nav).getByRole('link', { name: 'Trash' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/trash');
    });
    expect(within(await sidebar()).getByRole('link', { name: 'Trash' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });
});

describe('Recents', () => {
  it('lists the five pages opened last, newest first, and leads to all of them', async () => {
    opened(0, ['N-6', 'T-209', 'N-4', 'N-1', 'N-12', 'N-11', 'N-8']);
    const { router } = await open('/notes/trash');
    expect(await recentTitles()).toEqual([
      'Weekly sync notes',
      'Pricing page copy',
      'Product handbook',
      'Hiring plan 2027',
      'Customer interview template',
    ]);
    await userEvent.click(within(await recents()).getByRole('link', { name: 'View all' }));
    await waitFor(() => {
      expect(router.state.location.href).toBe('/notes/library?tab=recents');
    });
  });

  it('says what it is for when nothing was opened', async () => {
    await open('/notes/trash');
    const section = await recents();
    expect(await within(section).findByText('Pages you open show up here.')).toBeInTheDocument();
    expect(within(section).queryByRole('link', { name: 'View all' })).toBeNull();
  });

  it('leaves out the trash and what she can no longer read', async () => {
    // Tom is not in Leadership (N-12), and N-6 is in the trash.
    opened(1, ['N-12', 'N-6', 'N-1']);
    const page = mockNotes.notes.get('N-6');
    if (page) page.deletedAt = new Date().toISOString();
    await open('/notes/trash', { user: 1 });
    expect(await recentTitles()).toEqual(['Product handbook']);
  });

  it('puts a page she opens on top, also when she opened it a moment ago', async () => {
    opened(0, ['N-6', 'N-1']);
    const user = userEvent.setup();
    const { router } = await open('/notes/trash');
    expect(await recentTitles()).toEqual(['Weekly sync notes', 'Product handbook']);
    await router.navigate({ to: '/notes/$key', params: { key: 'N-8' } });
    await waitFor(async () => {
      expect(await recentTitles()).toEqual([
        'Architecture overview',
        'Weekly sync notes',
        'Product handbook',
      ]);
    });
    await user.click(within(await recents()).getByRole('link', { name: 'Product handbook' }));
    await waitFor(async () => {
      expect((await recentTitles())[0]).toBe('Product handbook');
    });
    // The server records a page again only after five minutes; this tab knows better.
    await user.click(within(await recents()).getByRole('link', { name: 'Architecture overview' }));
    await waitFor(async () => {
      expect((await recentTitles())[0]).toBe('Architecture overview');
    });
  });

  it('keeps a page she reopens although many others were opened since', async () => {
    const { router } = await open('/notes/N-8');
    await waitFor(async () => {
      expect(await recentTitles()).toEqual(['Architecture overview']);
    });
    // Sixteen visits later the server's newest fifteen no longer hold it, and it does not record
    // the same page twice in five minutes.
    const others = Array.from({ length: 16 }, (_, i) => `N-${String(901 + i)}`);
    opened(0, [...others, 'N-8']);
    await router.navigate({ to: '/notes/$key', params: { key: 'N-1' } });
    await waitFor(async () => {
      expect(await recentTitles()).toEqual(['Product handbook', 'Architecture overview']);
    });
    await router.navigate({ to: '/notes/$key', params: { key: 'N-8' } });
    await waitFor(async () => {
      expect(await recentTitles()).toEqual(['Architecture overview', 'Product handbook']);
    });
    // The server answers for it too: a page that is gone does not stay because this tab opened it.
    const page = mockNotes.notes.get('N-8');
    if (page) page.deletedAt = new Date().toISOString();
    await router.navigate({ to: '/notes/$key', params: { key: 'N-4' } });
    await waitFor(async () => {
      expect(await recentTitles()).toEqual(['Pricing page copy', 'Product handbook']);
    });
  });

  it('offers Retry when it cannot load, and the tree is not affected', async () => {
    const user = userEvent.setup();
    opened(0, ['N-1']);
    server.use(http.get('/api/v1/me/visits', () => new Response(null, { status: 400 })));
    await open('/notes/trash');
    const section = await recents();
    expect(await within(section).findByRole('alert')).toHaveTextContent(
      'Could not load your recent pages.',
    );
    expect(await screen.findByRole('treeitem', { name: 'Product' })).toBeInTheDocument();
    server.resetHandlers();
    await user.click(within(section).getByRole('button', { name: 'Retry' }));
    expect(await recentTitles()).toEqual(['Product handbook']);
  });
});

describe('what is open is remembered', () => {
  const settled = () =>
    waitFor(() => {
      expect(screen.queryAllByText('Loading pages…')).toHaveLength(0);
    });

  it('comes back after a reload, and a closed teamspace is not fetched', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await user.click(await screen.findByRole('treeitem', { name: 'Engineering' }));
    await settled();
    const handbook = screen.getByRole('treeitem', { name: 'Product handbook' });
    const arrow = handbook.querySelector('button[aria-hidden]');
    if (arrow) await user.click(arrow);
    expect(await screen.findByRole('treeitem', { name: 'Roadmap' })).toBeInTheDocument();
    cleanup();

    signIn(0);
    const asked: string[] = [];
    const listen = ({ request }: { request: Request }) => {
      asked.push(new URL(request.url).pathname);
    };
    server.events.on('request:start', listen);
    await open('/notes/trash');
    expect(await screen.findByRole('treeitem', { name: 'Roadmap' })).toBeInTheDocument();
    expect(screen.getByRole('treeitem', { name: 'Engineering' })).toHaveAttribute(
      'aria-expanded',
      'false',
    );
    await settled();
    server.events.removeListener('request:start', listen);
    const engineering = spaceNamed('Engineering')?.id ?? '';
    expect(asked.filter((path) => path.includes(engineering))).toEqual([]);
  });

  it("does not open another person's rows, and sign-out clears them", async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await user.click(await screen.findByRole('treeitem', { name: 'Product' }));
    expect(localStorage.getItem(NOTES_TREE_KEY)).toContain(userId(0));
    cleanup();

    await open('/notes/trash', { user: 1 });
    expect(await screen.findByRole('treeitem', { name: 'Product' })).toHaveAttribute(
      'aria-expanded',
      'true',
    );
    expect(localStorage.getItem(NOTES_TREE_KEY)).toBeNull();

    localStorage.setItem(NOTES_TREE_KEY, '{}');
    await clearClientState();
    expect(localStorage.getItem(NOTES_TREE_KEY)).toBeNull();
  });
});

describe('the sections', () => {
  it('"+" beside Teamspaces makes a teamspace, "+" beside Private a page there', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/trash');
    const nav = await sidebar();
    await user.click(await within(nav).findByRole('button', { name: 'New teamspace' }));
    expect(await screen.findByRole('dialog', { name: 'New teamspace' })).toBeInTheDocument();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await user.click(within(nav).getByRole('button', { name: 'New page in Private' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/notes\/N-\d+$/);
    });
    expect(mockNotes.writes.at(-1)).toMatchObject({ body: { space_id: privateSpace(0)?.id } });
  });

  it('has no serious accessibility violations with Recents', async () => {
    opened(0, ['N-6', 'N-4']);
    const { container } = await open('/notes/N-4');
    await recentTitles();
    expect(await runAxe(container)).toEqual([]);
  });
});

/** The mock server's own answer, for a handler that changes it. */
async function fetchOriginalSpaces(request: Request): Promise<{ kind: string }[]> {
  const { noteHandlers } = await import('@/mocks/notes');
  for (const handler of noteHandlers) {
    const result = await handler.run({ request: request.clone(), requestId: 'original' });
    if (result?.response) {
      return ((await result.response.json()) as { items: { kind: string }[] }).items;
    }
  }
  throw new Error('no handler');
}
