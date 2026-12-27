import { cleanup, configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes, seedSharedNotes } from '@/mocks/notes';
import { mockState } from '@/mocks/state';
import { runAxe } from '../axe';
import { open, server, setupNotesWorld, signIn } from './harness';
import { announce, connect, setupLive } from './live';

/*
 * Sharing one page with people (NTS-FR-91; plan notes-page-sharing D10). `seedSharedNotes`: Maya's
 * private "Interviews" (N-16, with N-17 under it) is shared with Ines and Tom; Tom shared his
 * "Runner cost estimates" (N-18, with N-19) with Maya as Commenter; she is a Viewer of N-21, one
 * page of the Partners teamspace, whose name and whose page above ("Partner program", shared with
 * Ines) she may not learn.
 */
setupNotesWorld();
setupLive();
vi.setConfig({ testTimeout: 15_000 });
beforeAll(() => {
  configure({ asyncUtilTimeout: 5000 });
});
beforeEach(() => {
  seedSharedNotes();
});

const userId = (index: number) => MOCK_USERS[index]?.user.id ?? '';
const shareOf = (key: string, index: number) =>
  mockNotes.shares.get(key)?.find((share) => share.userId === userId(index));
// The tree is also read behind an open dialog, where it is hidden from assistive technology.
const tree = () => screen.findByRole('tree', { name: 'Pages', hidden: true });
const row = (name: string) => screen.findByRole('treeitem', { name, hidden: true });
/** The titles of the rows directly under the section `name`, in order. */
async function under(name: string): Promise<string[]> {
  const heading = await row(name);
  const all = within(await tree()).getAllByRole('treeitem', { hidden: true });
  const level = Number(heading.getAttribute('aria-level'));
  const out: string[] = [];
  for (const item of all.slice(all.indexOf(heading) + 1)) {
    const at = Number(item.getAttribute('aria-level'));
    if (at <= level) break;
    if (at === level + 1) out.push(item.getAttribute('aria-label') ?? '');
  }
  return out;
}
const dialogOf = (title: string) => screen.findByRole('dialog', { name: `Share “${title}”` });
const people = async (dialog: HTMLElement) => {
  const list = await within(dialog).findByRole('list', { name: 'People with access' });
  return within(list)
    .getAllByRole('listitem')
    .map((item) => item.querySelector('span.flex-1')?.textContent ?? '');
};

describe('the Shared section', () => {
  it('holds what others shared with her and what she shared, and Private only the rest', async () => {
    await open('/notes/trash');
    await waitFor(async () => {
      expect(await under('Shared')).toEqual([
        'Runner cost estimates',
        'Interviews',
        'Demo script for pilots',
      ]);
    });
    expect(await under('Private')).toEqual(['My scratchpad']);
    expect(within(await row('Shared')).queryByRole('button', { name: /^New/ })).toBeNull();
    const level1 = within(await tree())
      .getAllByRole('treeitem', { hidden: true })
      .filter((item) => item.getAttribute('aria-level') === '1');
    expect(level1.map((item) => item.getAttribute('aria-label'))).toEqual([
      'Teamspaces',
      'Shared',
      'Private',
    ]);
  });

  it('says so when nothing is shared', async () => {
    mockNotes.shares.clear();
    await open('/notes/trash');
    expect(await screen.findByText('No shared pages')).toBeVisible();
  });

  it('opens on the page that is open, also when it was closed', async () => {
    localStorage.setItem(
      'wrapt.notes.tree',
      JSON.stringify({ user: userId(0), open: [], closed: ['section:shared'] }),
    );
    await open('/notes/N-19');
    const page = await row('Prices per provider');
    expect(page).toHaveAttribute('aria-current', 'page');
    expect(await row('Shared')).toHaveAttribute('aria-expanded', 'true');
  });

  it('offers only what the share gives in the row menu', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const given = await row('Runner cost estimates');
    await user.click(within(given).getByRole('button', { name: /^Page actions/ }));
    const menu = await screen.findByRole('menu');
    expect(within(menu).getByRole('menuitem', { name: 'Rename' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(within(menu).queryByRole('menuitem', { name: 'Move to…' })).toBeNull();
    expect(within(menu).queryByRole('menuitem', { name: 'Move to trash' })).toBeNull();
    expect(within(menu).getByText('You can read this page but not change it.')).toBeVisible();
    await user.keyboard('{Escape}');
    // Her own page keeps its place in her private space, so all of it is hers.
    const own = await row('Interviews');
    await user.click(within(own).getByRole('button', { name: /^Page actions/ }));
    expect(await screen.findByRole('menuitem', { name: 'Move to…' })).not.toHaveAttribute(
      'aria-disabled',
    );
  });

  it('an Editor adds a sub-page under a shared page, in its own space', async () => {
    const user = userEvent.setup();
    const share = shareOf('N-18', 0);
    if (share) share.role = 'editor';
    const { router } = await open('/notes/trash');
    const given = await row('Runner cost estimates');
    await user.click(within(given).getByRole('button', { name: /^Page actions/ }));
    await user.click(await screen.findByRole('menuitem', { name: 'New subpage' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-22');
    });
    expect(mockNotes.notes.get('N-22')).toMatchObject({
      parent: 'N-18',
      spaceId: mockNotes.notes.get('N-18')?.spaceId,
    });
  });

  it('follows what changes elsewhere, without a version in the event', async () => {
    const live = await connect();
    await open('/notes/N-18');
    expect(await screen.findByRole('button', { name: 'Shared with you' })).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Page title' })).toBeDisabled();
    const share = shareOf('N-18', 0);
    if (share) share.role = 'editor';
    announce(live, 'notes.note.share_role_changed', undefined, 'N-18');
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Page title' })).toBeEnabled();
    });
    mockNotes.shares.delete('N-18');
    announce(live, 'notes.note.unshared', undefined, 'N-18');
    await waitFor(async () => {
      expect(await under('Shared')).toEqual(['Interviews', 'Demo script for pilots']);
    });
  });
});

describe('a page she has through a share', () => {
  it('names neither the teamspace nor the page above, which gives Ines access', async () => {
    const user = userEvent.setup();
    const { container } = await open('/notes/N-21');
    const crumbs = await screen.findByRole('navigation', { name: 'Breadcrumbs' });
    expect(crumbs).toHaveAttribute('title', 'Shared / Demo script for pilots');
    const access = screen.getByRole('button', { name: 'Shared with you' });
    await user.click(access);
    const dialog = await dialogOf('Demo script for pilots');
    await waitFor(async () => {
      expect(await people(dialog)).toEqual([
        'Members of its teamspace',
        'Maya Lind (you)',
        'Ines MoreauThrough a page above',
      ]);
    });
    expect(
      within(dialog).getByText('Only people who manage its teamspace can change who has access.'),
    ).toBeVisible();
    expect(within(dialog).queryByRole('button', { name: 'Share' })).toBeNull();
    expect(within(dialog).queryByRole('combobox')).toBeNull();
    for (const hidden of ['Partners', 'Partner program', 'N-20'])
      expect(container.ownerDocument.body.innerHTML).not.toContain(hidden);
  });

  it("leaves the page's place out of its menu", async () => {
    const user = userEvent.setup();
    await open('/notes/N-18');
    await user.click(await screen.findByRole('button', { name: 'Page menu' }));
    await screen.findByRole('menu');
    expect(screen.queryByRole('menuitem', { name: 'Move to…' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Move to trash' })).toBeNull();
    expect(screen.getByRole('menuitemradio', { name: 'Review' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await user.click(screen.getByRole('menuitem', { name: 'Share…' }));
    const dialog = await dialogOf('Runner cost estimates');
    expect(await within(dialog).findByText(/can change who has access/)).toHaveTextContent(
      'Only Tom Becker can change who has access.',
    );
    await waitFor(async () => {
      expect((await people(dialog))[0]).toBe('Tom Becker');
    });
  });
});

describe('the Share dialog', () => {
  const addPerson = async (
    user: ReturnType<typeof userEvent.setup>,
    dialog: HTMLElement,
    name: string,
  ) => {
    await user.click(await within(dialog).findByRole('combobox', { name: 'Person' }));
    await user.click(await screen.findByRole('option', { name: new RegExp(name) }));
  };

  it('shares a private page, moves it to Shared, changes the role and takes it back', async () => {
    const user = userEvent.setup();
    await open('/notes/N-13');
    await user.click(await screen.findByRole('button', { name: 'Private' }));
    const dialog = await dialogOf('My scratchpad');
    // Plainly: the agents of the people she adds read the page too.
    expect(
      await within(dialog).findByText(
        'People you add can open this page and its sub-pages, and their agents can read them too.',
      ),
    ).toBeVisible();
    await waitFor(async () => {
      expect(await people(dialog)).toEqual(['Maya Lind (you)']);
    });
    const send = within(dialog).getByRole('button', { name: 'Share' });
    expect(send).toBeDisabled();
    await addPerson(user, dialog, 'Omar Haddad');
    await user.selectOptions(within(dialog).getByRole('combobox', { name: 'Role' }), 'Commenter');
    await user.click(send);
    await waitFor(async () => {
      expect(await people(dialog)).toEqual(['Maya Lind (you)', 'Omar Haddad']);
    });
    expect(shareOf('N-13', 4)).toMatchObject({ role: 'commenter', by: userId(0) });
    await waitFor(async () => {
      expect(await under('Shared')).toContain('My scratchpad');
    });
    expect(await under('Private')).toEqual([]);

    await user.selectOptions(
      within(dialog).getByRole('combobox', { name: 'Role of Omar Haddad' }),
      'Editor',
    );
    await waitFor(() => {
      expect(shareOf('N-13', 4)?.role).toBe('editor');
    });
    await waitFor(() => {
      expect(within(dialog).getByRole('button', { name: 'Remove Omar Haddad' })).toBeEnabled();
    });
    await user.click(within(dialog).getByRole('button', { name: 'Remove Omar Haddad' }));
    await waitFor(async () => {
      expect(await people(dialog)).toEqual(['Maya Lind (you)']);
    });
    await waitFor(async () => {
      expect(await under('Private')).toEqual(['My scratchpad']);
    });
    await user.click(within(dialog).getByRole('button', { name: 'Done' }));
    expect(await screen.findByRole('button', { name: 'Private' })).toBeVisible();
  });

  it('says in the page bar how many people have the page', async () => {
    await open('/notes/N-16');
    expect(await screen.findByRole('button', { name: 'Shared with 2' })).toBeVisible();
    cleanup();
    signIn(0);
    mockNotes.shares.set('N-12', [
      { userId: userId(4), role: 'commenter', at: '2026-10-18T09:00:00Z', by: userId(0) },
    ]);
    await open('/notes/N-12');
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Restricted + 1' }));
    const dialog = await dialogOf('Hiring plan 2027');
    expect(
      await within(dialog).findByText(/also when they are not in Leadership\. Their agents/),
    ).toBeVisible();
    await waitFor(async () => {
      expect(await people(dialog)).toEqual(['Members of Leadership', 'Omar Haddad']);
    });
    expect(within(dialog).getByText('1 person')).toBeVisible();
  });

  it('shows who has a sub-page through the page above, and leads there to change it', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/N-17');
    await user.click(await screen.findByRole('button', { name: 'Shared with 2' }));
    const dialog = await dialogOf('Interview guide');
    await waitFor(async () => {
      expect(await people(dialog)).toContain('Ines MoreauThrough Interviews');
    });
    expect(within(dialog).queryByRole('button', { name: /^Remove/ })).toBeNull();
    const [through] = within(dialog).getAllByRole('button', { name: 'Through Interviews' });
    if (through) await user.click(through);
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-16');
    });
    const above = await dialogOf('Interviews');
    expect(await within(above).findByRole('button', { name: 'Remove Ines Moreau' })).toBeVisible();
  });

  it('refuses who has the page already and says why the server refused', async () => {
    const user = userEvent.setup();
    await open('/notes/N-16');
    await user.click(await screen.findByRole('button', { name: 'Share' }));
    const dialog = await dialogOf('Interviews');
    await addPerson(user, dialog, 'Maya Lind');
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'You already have this page',
    );
    await addPerson(user, dialog, 'Ines Moreau');
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'This person already has the page.',
    );
    expect(mockNotes.writes).toEqual([]);
    await addPerson(user, dialog, 'Gwen Hart');
    expect(within(dialog).queryByRole('alert')).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Share' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'A page cannot be shared with a guest.',
    );
  });

  it('says when the list cannot be loaded, and has no serious accessibility violations', async () => {
    const user = userEvent.setup();
    server.use(http.get('/api/v1/notes/:key/shares', () => new Response(null, { status: 400 })));
    await open('/notes/N-16');
    await user.click(await screen.findByRole('button', { name: 'Share' }));
    const dialog = await dialogOf('Interviews');
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Could not load who has access.',
    );
    server.resetHandlers();
    await user.click(within(dialog).getByRole('button', { name: 'Retry' }));
    expect(await within(dialog).findByRole('button', { name: 'Remove Ines Moreau' })).toBeVisible();
    expect(await runAxe(dialog)).toEqual([]);
  });

  it('asks before a move inside a space that changes who can open the page', async () => {
    const user = userEvent.setup();
    await open('/notes/N-13');
    await user.click(await screen.findByRole('button', { name: 'Page menu' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Move to…' }));
    const dialog = await screen.findByRole('dialog', { name: /^Move/ });
    await user.click(await within(dialog).findByRole('radio', { name: 'Interviews' }));
    await user.click(within(dialog).getByRole('button', { name: 'Move' }));
    expect(
      await screen.findByRole('heading', { name: 'Change who can see this page?' }),
    ).toBeVisible();
    expect(mockNotes.notes.get('N-13')?.parent).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Move anyway' }));
    await waitFor(() => {
      expect(mockNotes.notes.get('N-13')?.parent).toBe('N-16');
    });
  });
});

describe('the Library', () => {
  const rowsOf = (table: HTMLElement) =>
    within(table)
      .getAllByRole('row')
      .slice(1)
      .map((line) =>
        within(line)
          .getAllByRole('cell')
          .map((cell) => cell.textContent.trim()),
      );

  it('lists the shared pages with who shared them and what that gives', async () => {
    const user = userEvent.setup();
    await open('/notes/library?tab=shared');
    const table = await screen.findByRole('table', { name: 'Shared pages' });
    await waitFor(() => {
      expect(rowsOf(table).map((cells) => cells.slice(0, 3))).toEqual([
        ['Runner cost estimates', 'Tom Becker', 'Commenter'],
        ['Interviews', 'You', '2 people'],
        ['Demo script for pilots', 'Omar Haddad', 'Viewer'],
      ]);
    });
    await user.click(within(table).getByRole('button', { name: 'Pages of Runner cost estimates' }));
    expect(rowsOf(table)[1]).toEqual(['Prices per provider', '', '', '']);
    await user.type(screen.getByRole('searchbox', { name: 'Search shared' }), 'demo');
    expect(rowsOf(table).map((cells) => cells[0])).toEqual(['Demo script for pilots']);
  });

  it('leaves shared pages out of Private and says Shared in Recents', async () => {
    mockState.visits.set(
      userId(0),
      ['N-21', 'N-16', 'N-13'].map((ref, i) => ({
        ref,
        visited_at: new Date(Date.now() - (i + 1) * 60_000).toISOString(),
      })),
    );
    const user = userEvent.setup();
    const { container } = await open('/notes/library?tab=private');
    const mine = await screen.findByRole('table', { name: 'Private pages' });
    expect(rowsOf(mine).map((cells) => cells[0])).toEqual(['My scratchpad']);
    await user.click(screen.getByRole('tab', { name: 'Recents' }));
    const recents = await screen.findByRole('table', { name: 'Recent pages' });
    await waitFor(() => {
      expect(rowsOf(recents).map((cells) => cells.slice(0, 2))).toEqual([
        ['Demo script for pilots', 'Shared'],
        ['Interviews', 'Shared'],
        ['My scratchpad', 'Private'],
      ]);
    });
    expect(container.innerHTML).not.toContain('Partners');
  });

  it('explains the tab when nothing is shared', async () => {
    mockNotes.shares.clear();
    await open('/notes/library?tab=shared');
    expect(await screen.findByText('Nothing is shared yet.')).toBeVisible();
  });
});
