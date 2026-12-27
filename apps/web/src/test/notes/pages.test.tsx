import { onlineManager } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent, { type UserEvent } from '@testing-library/user-event';
import { http } from 'msw';
import { describe, expect, it } from 'vitest';
import { getCollabServer } from '@/mocks/collab';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockNotes } from '@/mocks/notes';
import { registeredCommands } from '@/shell/palette/commands-store';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { open, server, setupNotesWorld } from './harness';

setupNotesWorld();

const ULID = /^[0-9A-HJKMNP-TV-Z]{26}$/;
const MAYA = MOCK_USERS[0]?.user.id ?? '';
const writes = () => mockNotes.writes;
const lastWrite = () => writes().at(-1);
const spaceId = (name: string) =>
  [...mockNotes.spaces.values()].find((s) => s.name === name)?.id ?? '';

const tree = () => screen.findByRole('tree', { name: 'Pages' });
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

/** Opens a row's menu and picks an item. */
async function pickFromMenu(user: UserEvent, page: string, item: string) {
  await user.click(await screen.findByRole('button', { name: `Page actions for ${page}` }));
  await user.click(await screen.findByRole('menuitem', { name: item }));
}
const menuItem = async (user: UserEvent, page: string, item: string) => {
  await user.click(await screen.findByRole('button', { name: `Page actions for ${page}` }));
  return screen.findByRole('menuitem', { name: item });
};

describe('create while /notes is still landing', () => {
  it('a late landing redirect does not replace the page just created', async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    // Hold only the landing's "recent pages" read (no space filter); the tree's reads go on.
    server.use(
      http.get('/api/v1/notes', async ({ request }) => {
        const url = new URL(request.url);
        if (url.searchParams.get('limit') === '20' && !url.searchParams.has('space')) await gate;
        return undefined;
      }),
    );
    const user = userEvent.setup();
    const { router } = await open('/notes');
    const add = await screen.findByRole('button', { name: 'New page in Engineering' });
    // The landing is still waiting for its read, so /notes has not redirected yet.
    expect(router.state.location.pathname).toBe('/notes');
    expect(document.querySelector('p.p-8')).toHaveTextContent('Loading pages…');
    await user.click(add);
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/notes\/N-\d+$/);
    });
    const created = router.state.location.pathname;
    release();
    // Let the landing's read finish and its redirect (if any) run.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 300));
    });
    expect(router.state.location.pathname).toBe(created);
    const title = await screen.findByRole('textbox', { name: 'Page title' });
    expect(title).toHaveValue('');
    expect(title).toHaveAttribute('placeholder', 'New page');
  });
});

describe('create (WK2b D5)', () => {
  it('"New page in Product" posts with an Idempotency-Key and opens the page with the title selected', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/trash');
    await loaded();
    await user.click(screen.getByRole('button', { name: 'New page in Product' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-14');
    });
    const post = lastWrite();
    expect(post).toMatchObject({
      method: 'POST',
      path: '/api/v1/notes',
      body: { space_id: spaceId('Product'), title: 'Untitled' },
    });
    expect(post?.idempotencyKey).toMatch(ULID);
    const field = await screen.findByRole('textbox', { name: 'Page title' });
    expect(field).toHaveValue('');
    expect(field).toHaveAttribute('placeholder', 'New page');
    await waitFor(() => {
      expect(field).toHaveFocus();
    });
    expect((field as HTMLInputElement).selectionStart).toBe(0);
    expect((field as HTMLInputElement).selectionEnd).toBe(0);
  });

  it('"New subpage" creates under the page', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes/N-4');
    await loaded();
    await pickFromMenu(user, 'Roadmap', 'New subpage');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-14');
    });
    expect(lastWrite()?.body).toMatchObject({ parent: 'N-2', space_id: spaceId('Product') });
  });

  it('shows the refusal of a create in a notice', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    mockNotes.failWrites = { status: 422, times: 1, detail: 'No more pages today.' };
    await user.click(screen.getByRole('button', { name: 'New page in Product' }));
    expect(await screen.findByText('No more pages today.')).toBeInTheDocument();
  });

  it('opens the new-page dialog for ?new=1 with the spaces the user can write to', async () => {
    const user = userEvent.setup();
    const { router } = await open('/notes?new=1');
    const dialog = await screen.findByRole('dialog', { name: 'New page' });
    const select = within(dialog).getByRole('combobox', { name: 'Place' });
    await waitFor(() => {
      expect(within(select).getAllByRole('option').length).toBeGreaterThan(0);
    });
    // Customers is read-only for everyone.
    expect(
      within(select)
        .getAllByRole('option')
        .map((o) => o.textContent),
    ).toEqual(['Product', 'Engineering', 'Growth', 'Leadership', 'Private']);
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'Launch notes');
    await user.click(within(dialog).getByRole('button', { name: 'Create page' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-14');
    });
    expect(lastWrite()?.body).toEqual({ space_id: spaceId('Product'), title: 'Launch notes' });
  });

  it('preselects the space from the URL and attaches to a valid ref', async () => {
    const user = userEvent.setup();
    await open(`/notes?new=1&space=${spaceId('Engineering')}&attach=T-205`);
    const dialog = await screen.findByRole('dialog', { name: 'New page' });
    expect(within(dialog).getByText('Attached to T-205')).toBeInTheDocument();
    await waitFor(() => {
      expect(within(dialog).getByRole('combobox', { name: 'Place' })).toHaveValue(
        spaceId('Engineering'),
      );
    });
    await user.click(within(dialog).getByRole('button', { name: 'Create page' }));
    await waitFor(() => {
      expect(lastWrite()?.body).toEqual({
        space_id: spaceId('Engineering'),
        title: 'Untitled',
        attach_to: ['T-205'],
      });
    });
  });

  it('ignores an invalid attach ref', async () => {
    const user = userEvent.setup();
    await open('/notes?new=1&attach=not-a-ref');
    const dialog = await screen.findByRole('dialog', { name: 'New page' });
    expect(within(dialog).queryByText(/Attached to/)).toBeNull();
    await waitFor(() => {
      expect(within(dialog).getByRole('button', { name: 'Create page' })).toBeEnabled();
    });
    await user.click(within(dialog).getByRole('button', { name: 'Create page' }));
    await waitFor(() => {
      expect(lastWrite()?.body).not.toHaveProperty('attach_to');
    });
  });

  it("shows the server's detail in the dialog when the create is refused", async () => {
    const user = userEvent.setup();
    await open('/notes?new=1');
    const dialog = await screen.findByRole('dialog', { name: 'New page' });
    await waitFor(() => {
      expect(within(dialog).getByRole('button', { name: 'Create page' })).toBeEnabled();
    });
    mockNotes.failWrites = { status: 422, times: 1, detail: 'Titles must be unique today.' };
    await user.click(within(dialog).getByRole('button', { name: 'Create page' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Titles must be unique today.',
    );
  });
});

describe('rename and icon (WK2b D5)', () => {
  it('renames inline from the tree menu: Enter saves with a merge patch and no If-Match', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    await pickFromMenu(user, 'Weekly sync notes', 'Rename');
    const field = await screen.findByRole('textbox', { name: 'Rename Weekly sync notes' });
    await waitFor(() => {
      expect(field).toHaveFocus();
    });
    await user.clear(field);
    await user.type(field, 'Monday sync{Enter}');
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'PATCH',
        path: '/api/v1/notes/N-6',
        body: { title: 'Monday sync' },
        ifMatch: null,
      });
    });
    expect(lastWrite()?.idempotencyKey).toMatch(ULID);
    expect(await screen.findByRole('treeitem', { name: 'Monday sync' })).toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: /Rename/ })).toBeNull();
    // Focus goes back to the tree.
    await waitFor(() => {
      expect(screen.getByRole('tree', { name: 'Pages' })).toHaveFocus();
    });
  });

  it('saves on blur and reverts on Escape', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    await pickFromMenu(user, 'Weekly sync notes', 'Rename');
    let field = await screen.findByRole('textbox', { name: 'Rename Weekly sync notes' });
    await user.clear(field);
    await user.type(field, 'Discarded{Escape}');
    expect(writes().filter((w) => w.method === 'PATCH')).toHaveLength(0);
    expect(screen.getByRole('treeitem', { name: 'Weekly sync notes' })).toBeInTheDocument();

    await pickFromMenu(user, 'Weekly sync notes', 'Rename');
    field = await screen.findByRole('textbox', { name: 'Rename Weekly sync notes' });
    await user.clear(field);
    await user.type(field, 'Saved on blur');
    await user.click(document.body);
    await waitFor(() => {
      expect(lastWrite()?.body).toEqual({ title: 'Saved on blur' });
    });
  });

  it('refuses an empty title and caps the length at 255', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    await pickFromMenu(user, 'Weekly sync notes', 'Rename');
    const field = await screen.findByRole('textbox', { name: 'Rename Weekly sync notes' });
    await user.clear(field);
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('alert')).toHaveTextContent('Use 1 to 255 characters.');
    expect(field).toHaveAttribute('aria-invalid', 'true');
    expect(writes().filter((w) => w.method === 'PATCH')).toHaveLength(0);
    await user.click(field);
    await user.paste('x'.repeat(300));
    expect((field as HTMLInputElement).value).toHaveLength(255);
  });

  it("rolls the title back and shows the server's detail when the patch is refused", async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    mockNotes.failWrites = { status: 403, times: 1, detail: 'You can read this page only.' };
    await pickFromMenu(user, 'Weekly sync notes', 'Rename');
    const field = await screen.findByRole('textbox', { name: 'Rename Weekly sync notes' });
    await user.clear(field);
    await user.type(field, 'Refused title{Enter}');
    expect(await screen.findByText('You can read this page only.')).toBeInTheDocument();
    expect(await screen.findByRole('treeitem', { name: 'Weekly sync notes' })).toBeInTheDocument();
    expect(screen.queryByRole('treeitem', { name: 'Refused title' })).toBeNull();
  });

  it('renames from the page title field with the same rules', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    const field = await screen.findByRole('textbox', { name: 'Page title' });
    expect(field).toHaveValue('Pricing page copy');
    await user.clear(field);
    await user.type(field, 'Pricing{Enter}');
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: '/api/v1/notes/N-4', body: { title: 'Pricing' } });
    });
    await user.clear(field);
    await user.type(field, 'Nope{Escape}');
    expect(field).toHaveValue('Pricing');
  });

  it('changes the icon with one grapheme, clears it when empty and refuses two', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    await pickFromMenu(user, 'Weekly sync notes', 'Change icon');
    let input = await screen.findByRole('textbox', { name: 'Icon' });
    await user.type(input, '👨‍👩‍👧');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: '/api/v1/notes/N-6', body: { icon: '👨‍👩‍👧' } });
    });

    await pickFromMenu(user, 'Weekly sync notes', 'Change icon');
    input = await screen.findByRole('textbox', { name: 'Icon' });
    await user.clear(input);
    await user.type(input, 'ab');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Use a single emoji.');
    const patches = () => writes().filter((w) => w.method === 'PATCH');
    expect(patches()).toHaveLength(1);

    await user.clear(input);
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(lastWrite()?.body).toEqual({ icon: null });
    });
  });
});

describe('move (WK2b D6)', () => {
  const MOVE = '/api/v1/notes/N-2:move';
  const placeRadio = (name: string) => screen.getByRole('radio', { name });

  it('disables the page and its descendants in the dialog', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await loaded();
    await pickFromMenu(user, 'Roadmap', 'Move to…');
    const dialog = await screen.findByRole('dialog', { name: 'Move Roadmap' });
    await within(dialog).findByRole('radio', { name: 'Weekly sync notes' });
    for (const name of ['Roadmap', 'Q4 plan', 'Pricing page copy']) {
      expect(placeRadio(name)).toBeDisabled();
    }
    expect(placeRadio('Weekly sync notes')).toBeEnabled();
    expect(placeRadio('Top level of Product')).toBeEnabled();
    expect(placeRadio('Top level of Private')).toBeEnabled();
    // The Customers space is read-only: nothing to move into.
    expect(placeRadio('Top level of Customers')).toBeDisabled();
    expect(within(dialog).getByRole('button', { name: 'Move' })).toBeDisabled();
  });

  it('moves within the space under another page', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await loaded();
    await pickFromMenu(user, 'Roadmap', 'Move to…');
    const dialog = await screen.findByRole('dialog', { name: 'Move Roadmap' });
    await user.click(await within(dialog).findByRole('radio', { name: 'Weekly sync notes' }));
    await user.click(within(dialog).getByRole('button', { name: 'Move' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(lastWrite()).toMatchObject({ method: 'POST', path: MOVE, body: { parent: 'N-6' } });
    expect(lastWrite()?.idempotencyKey).toMatch(ULID);
    expect(mockNotes.notes.get('N-2')?.parent).toBe('N-6');
  });

  it('asks before a move that changes who can see the page, and resends with the flag', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await loaded();
    await pickFromMenu(user, 'Roadmap', 'Move to…');
    const dialog = await screen.findByRole('dialog', { name: 'Move Roadmap' });
    await user.click(await within(dialog).findByRole('radio', { name: 'Top level of Private' }));
    await user.click(within(dialog).getByRole('button', { name: 'Move' }));
    expect(await screen.findByText(/changes who can see/)).toBeInTheDocument();
    expect(writes().filter((w) => w.path === MOVE)).toHaveLength(1);
    expect(lastWrite()?.body).toEqual({ parent: null, space_id: spaceId('Private') });
    await user.click(screen.getByRole('button', { name: 'Move anyway' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(lastWrite()?.body).toEqual({
      parent: null,
      space_id: spaceId('Private'),
      confirm_visibility_change: true,
    });
    expect(mockNotes.notes.get('N-2')?.spaceId).toBe(spaceId('Private'));
  });

  it('sends nothing more when the confirmation is cancelled', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await loaded();
    await pickFromMenu(user, 'Roadmap', 'Move to…');
    const dialog = await screen.findByRole('dialog', { name: 'Move Roadmap' });
    await user.click(await within(dialog).findByRole('radio', { name: 'Top level of Private' }));
    await user.click(within(dialog).getByRole('button', { name: 'Move' }));
    await screen.findByText(/changes who can see/);
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writes().filter((w) => w.path === MOVE)).toHaveLength(1);
    expect(mockNotes.notes.get('N-2')?.spaceId).toBe(spaceId('Product'));
  });

  it("shows the server's detail for a refused move (422 cycle, 403)", async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await loaded();
    await pickFromMenu(user, 'Roadmap', 'Move to…');
    let dialog = await screen.findByRole('dialog', { name: 'Move Roadmap' });
    await user.click(await within(dialog).findByRole('radio', { name: 'Release process' }));
    // Another tab nests Release process under Roadmap first: the server sees a cycle.
    const release = mockNotes.notes.get('N-5');
    if (release) release.parent = 'N-2';
    await user.click(within(dialog).getByRole('button', { name: 'Move' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'A page cannot move under itself or its descendants.',
    );
    if (release) release.parent = 'N-1';
    await user.click(within(dialog).getByRole('radio', { name: 'Weekly sync notes' }));
    // Maya loses her rights meanwhile.
    const product = mockNotes.spaces.get(spaceId('Product'));
    product?.members.set(MAYA, 'viewer');
    if (product) product.default_role = 'viewer';
    await user.click(within(dialog).getByRole('button', { name: 'Move' }));
    dialog = await screen.findByRole('dialog', { name: 'Move Roadmap' });
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'You can read this page but not change it.',
    );
  });

  it('moves up and down among the siblings, and disables the ends', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await loaded();
    // Roadmap (N-2) is first under Product handbook, Release process (N-5) second.
    expect(await menuItem(user, 'Roadmap', 'Move up')).toHaveAttribute('aria-disabled', 'true');
    await user.keyboard('{Escape}');
    expect(await menuItem(user, 'Release process', 'Move down')).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    await user.keyboard('{Escape}');

    await pickFromMenu(user, 'Roadmap', 'Move down');
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: MOVE, body: { after: 'N-5' } });
    });
    await waitFor(() => {
      const titles = within(screen.getByRole('tree', { name: 'Pages' }))
        .getAllByRole('treeitem')
        .map((i) => i.getAttribute('aria-label'));
      expect(titles.indexOf('Release process')).toBeLessThan(titles.indexOf('Roadmap'));
    });
    await pickFromMenu(user, 'Roadmap', 'Move up');
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: MOVE, body: { before: 'N-5' } });
    });
  });

  it('shows the refusal of Move up in a notice', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await loaded();
    mockNotes.failWrites = { status: 403, times: 1, detail: 'Not allowed to reorder here.' };
    await pickFromMenu(user, 'Roadmap', 'Move down');
    expect(await screen.findByText('Not allowed to reorder here.')).toBeInTheDocument();
  });
});

describe('trash and restore (WK2b D7)', () => {
  it('trashes a page with a toast whose Undo restores it', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const el = await loaded();
    await pickFromMenu(user, 'Weekly sync notes', 'Move to trash');
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'DELETE', path: '/api/v1/notes/N-6' });
    });
    expect(lastWrite()?.idempotencyKey).toMatch(ULID);
    const notice = await screen.findByText('Moved to trash');
    expect(notice).toBeInTheDocument();
    await waitFor(() => {
      expect(within(el).queryByRole('treeitem', { name: 'Weekly sync notes' })).toBeNull();
    });
    await user.click(screen.getByRole('button', { name: 'Undo' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'POST', path: '/api/v1/notes/N-6:restore' });
    });
    expect(await within(el).findByRole('treeitem', { name: 'Weekly sync notes' })).toBeVisible();
  });

  it('lists the trash with the days left and restores a page', async () => {
    const user = userEvent.setup();
    const page = mockNotes.notes.get('N-6');
    if (!page) throw new Error('fixture missing');
    page.deletedAt = new Date(Date.now() - 3 * 86_400_000).toISOString();
    page.trashBatch = 'batch-6';
    await open('/notes/trash');
    const list = await screen.findByRole('list', { name: 'Trashed pages' });
    expect(within(list).getByText('Weekly sync notes')).toBeInTheDocument();
    expect(within(list).getByText('27 days left')).toBeInTheDocument();
    await user.click(within(list).getByRole('button', { name: 'Restore' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: '/api/v1/notes/N-6:restore' });
    });
    expect(await screen.findByText('The trash is empty.')).toBeInTheDocument();
    expect(page.deletedAt).toBeNull();
  });

  it('shows the trashed state on an open page, with Restore', async () => {
    const user = userEvent.setup();
    const page = mockNotes.notes.get('N-6');
    if (!page) throw new Error('fixture missing');
    await open('/notes/N-6');
    await screen.findByRole('textbox', { name: 'Page title' });
    // Someone trashes the page while it is open: the collaboration socket says so.
    page.deletedAt = new Date().toISOString();
    page.trashBatch = 'batch-6';
    act(() => {
      getCollabServer().close(page.id, 'trashed');
    });
    expect(await screen.findByText('This page is in the trash')).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Page title' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Restore' }));
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ path: '/api/v1/notes/N-6:restore' });
    });
    await waitFor(() => {
      expect(screen.queryByText('This page is in the trash')).toBeNull();
    });
    expect(screen.getByRole('textbox', { name: 'Page title' })).toBeEnabled();
  });

  it('offers the page commands in the palette registry when a page is open', async () => {
    await open('/notes/N-6');
    await screen.findByRole('textbox', { name: 'Page title' });
    const titles = registeredCommands().map((c) => c.title);
    expect(titles).toEqual(
      expect.arrayContaining(['Rename page', 'Move page…', 'Move page to trash']),
    );
    const command = (title: string) => registeredCommands().find((c) => c.title === title);
    // Move opens the dialog for this page.
    await act(async () => {
      await command('Move page…')?.run?.({} as never);
    });
    expect(
      await screen.findByRole('dialog', { name: 'Move Weekly sync notes' }),
    ).toBeInTheDocument();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    // Rename focuses the title field.
    await act(async () => {
      await command('Rename page')?.run?.({} as never);
    });
    expect(screen.getByRole('textbox', { name: 'Page title' })).toHaveFocus();
    await act(async () => {
      await command('Move page to trash')?.run?.({} as never);
    });
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({ method: 'DELETE', path: '/api/v1/notes/N-6' });
    });
  });
});

describe('new teamspace (WK2b D8)', () => {
  it('offers Workspace and Restricted to admins, and creates the space', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    const el = await loaded();
    await user.click(screen.getByRole('button', { name: 'New teamspace' }));
    const dialog = await screen.findByRole('dialog', { name: 'New teamspace' });
    expect(within(dialog).getByRole('radio', { name: /Workspace/ })).toBeChecked();
    expect(within(dialog).getByRole('radio', { name: /Restricted/ })).toBeInTheDocument();
    const create = within(dialog).getByRole('button', { name: 'Create teamspace' });
    expect(create).toBeDisabled();
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Design');
    await user.click(create);
    await waitFor(() => {
      expect(lastWrite()).toMatchObject({
        method: 'POST',
        path: '/api/v1/notes/spaces',
        body: { name: 'Design', kind: 'workspace' },
      });
    });
    expect(lastWrite()?.idempotencyKey).toMatch(ULID);
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(await within(el).findByRole('treeitem', { name: 'Design' })).toBeInTheDocument();
  });

  it('offers members Restricted only', async () => {
    const user = userEvent.setup();
    // The trash route, like the admin case: the tree's "New teamspace" is the same on every Notes
    // route, and `/notes` would also load a page and its editor (slow on a busy CI runner).
    await open('/notes/trash', { user: 1 });
    await loaded();
    await user.click(screen.getByRole('button', { name: 'New teamspace' }));
    const dialog = await screen.findByRole('dialog', { name: 'New teamspace' });
    expect(within(dialog).queryByRole('radio', { name: /Workspace/ })).toBeNull();
    expect(within(dialog).getByRole('radio', { name: /Restricted/ })).toBeChecked();
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Hiring');
    await user.click(within(dialog).getByRole('button', { name: 'Create teamspace' }));
    await waitFor(() => {
      expect(lastWrite()?.body).toEqual({ name: 'Hiring', kind: 'restricted' });
    });
  });

  it("shows the server's detail when the space is refused", async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    await user.click(screen.getByRole('button', { name: 'New teamspace' }));
    const dialog = await screen.findByRole('dialog', { name: 'New teamspace' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Design');
    mockNotes.failWrites = { status: 422, times: 1, detail: 'That name is taken.' };
    await user.click(within(dialog).getByRole('button', { name: 'Create teamspace' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('That name is taken.');
  });
});

describe('writes while offline or in maintenance (SDK write guard)', () => {
  it('disables the create and shows the reason', async () => {
    await open('/notes/trash');
    await loaded();
    onlineManager.setOnline(false);
    const button = await screen.findByRole('button', { name: 'New page in Product' });
    await waitFor(() => {
      expect(button).toBeDisabled();
    });
    expect(button).toHaveAttribute('title', 'Offline');
    onlineManager.setOnline(true);
    maintenanceStore.getState().setMaintenance({ read_only: true });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'New page in Product' })).toHaveAttribute(
        'title',
        'Read-only maintenance',
      );
    });
  });

  it('disables the actions on a read-only space', async () => {
    const user = userEvent.setup();
    await open('/notes/trash');
    await loaded();
    expect(screen.getByRole('button', { name: 'New page in Customers' })).toBeDisabled();
    expect(await menuItem(user, 'Customer interview template', 'Rename')).toHaveAttribute(
      'aria-disabled',
      'true',
    );
  });
});
