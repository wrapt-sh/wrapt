import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { mockBoards } from '@/mocks/boards';
import { runAxe } from '../axe';
import { open, queryClient, setupBoardsWorld } from './harness';

/** A toast is either still queued or already drained into the viewport by the bridge. */
async function sawToast(title: string): Promise<void> {
  const queued: string[] = [];
  await waitFor(() => {
    queued.push(...takeNotifications().map((n) => n.title));
    expect(queued.includes(title) || screen.queryByText(title) !== null).toBe(true);
  });
}

setupBoardsWorld();

const titles = (): string[] =>
  screen
    .queryAllByRole('article')
    .map((card) => within(card).getAllByRole('link')[0]?.textContent ?? '');
const card = (title: string): HTMLElement => {
  const found = screen
    .getAllByRole('article')
    .find((c) => within(c).queryByRole('link', { name: title }) !== null);
  if (!found) throw new Error(`no card for ${title}`);
  return found;
};
const bar = (): HTMLElement => screen.getByRole('group', { name: 'Folders' });
const chip = (name: string | RegExp): HTMLElement => within(bar()).getByRole('button', { name });
const loaded = async (): Promise<void> => {
  await screen.findByRole('link', { name: 'Sprint 41 retro' });
  await screen.findByRole('group', { name: 'Folders' });
};
const folderId = (name: string): string => {
  const found = [...mockBoards.folders.values()].find((f) => f.name === name);
  if (!found) throw new Error(`no folder ${name}`);
  return found.id;
};
const board = (key: string) => {
  const found = mockBoards.boards.get(key);
  if (!found) throw new Error(`no board ${key}`);
  return found;
};
const folderWrites = () =>
  mockBoards.writes.filter((w) => w.path.startsWith('/api/v1/board-folders'));

describe('the folder bar (BD7b C6)', () => {
  it('shows All boards, each folder with its count, No folder and New folder', async () => {
    await open('/boards');
    await loaded();
    expect(chip('All boards 6')).toHaveAttribute('aria-pressed', 'true');
    expect(chip('Planning 2')).toHaveAttribute('aria-pressed', 'false');
    expect(chip('Research 2')).toBeVisible();
    expect(chip('Retros 1')).toBeVisible();
    expect(chip('No folder 1')).toBeVisible();
    expect(within(bar()).getByRole('button', { name: 'New folder' })).toBeVisible();
    // Only the folders have a menu.
    expect(within(bar()).getAllByRole('button', { name: /^Folder menu: / })).toHaveLength(3);
  });

  it('names the folder on each card under All boards, and not under a folder', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    expect(within(card('Sprint 41 retro')).getByText('Retros')).toBeVisible();
    expect(within(card('Checkout flow')).queryByText('Retros')).toBeNull();
    await user.click(chip('Retros 1'));
    await waitFor(() => {
      expect(titles()).toEqual(['Sprint 41 retro']);
    });
    expect(chip(/^Retros/)).toHaveAttribute('aria-pressed', 'true');
    expect(within(card('Sprint 41 retro')).queryByText('Retros')).toBeNull();
  });

  it('narrows the list to the boards in no folder', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(chip(/^No folder/));
    await waitFor(() => {
      expect(titles()).toEqual(['Checkout flow']);
    });
  });

  it('says so when a folder has no boards', async () => {
    const user = userEvent.setup();
    mockBoards.folders.set('0198f0c0-3100-7000-8000-0000000000aa', {
      id: '0198f0c0-3100-7000-8000-0000000000aa',
      name: 'Empty',
      version: 1,
      createdAt: '2026-10-01T00:00:00Z',
      updatedAt: '2026-10-01T00:00:00Z',
    });
    await open('/boards');
    await loaded();
    await user.click(chip('Empty 0'));
    expect(await screen.findByText('No boards match.')).toBeVisible();
  });

  it('is hidden on the Templates filter', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(screen.getByRole('button', { name: 'Templates' }));
    await waitFor(() => {
      expect(screen.queryByRole('group', { name: 'Folders' })).toBeNull();
    });
    await user.click(screen.getByRole('button', { name: 'All' }));
    expect(await screen.findByRole('group', { name: 'Folders' })).toBeVisible();
  });

  it('has no critical or serious accessibility violations', async () => {
    await open('/boards');
    await loaded();
    expect(await runAxe(document.body)).toEqual([]);
  });
});

describe('creating a folder', () => {
  it('creates it, selects it and says so', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(within(bar()).getByRole('button', { name: 'New folder' }));
    const dialog = await screen.findByRole('dialog', { name: 'New folder' });
    expect(
      within(dialog).getByText('Folders are shared by everyone in the workspace.'),
    ).toBeVisible();
    expect(await runAxe(dialog)).toEqual([]);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), '  Customers ');
    await user.click(within(dialog).getByRole('button', { name: 'Create folder' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(await screen.findByRole('button', { name: 'Customers 0' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(folderWrites()).toHaveLength(1);
    expect(folderWrites()[0]).toMatchObject({ method: 'POST', body: { name: 'Customers' } });
    expect(folderWrites()[0]?.idempotencyKey).toBeTruthy();
    await sawToast('Folder Customers created');
  });

  it('refuses an empty name and a name that exists, without asking the server', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(within(bar()).getByRole('button', { name: 'New folder' }));
    const dialog = await screen.findByRole('dialog', { name: 'New folder' });
    await user.click(within(dialog).getByRole('button', { name: 'Create folder' }));
    expect(await within(dialog).findByText('Use 1 to 80 characters.')).toBeVisible();
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'planning');
    await user.click(within(dialog).getByRole('button', { name: 'Create folder' }));
    expect(
      await within(dialog).findByText('A folder with this name already exists.'),
    ).toBeVisible();
    expect(within(dialog).getByRole('textbox', { name: 'Name' })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
    expect(folderWrites()).toHaveLength(0);
  });

  it('shows the server refusal of a name the list had not seen', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    mockBoards.folders.set('0198f0c0-3100-7000-8000-0000000000bb', {
      id: '0198f0c0-3100-7000-8000-0000000000bb',
      name: 'Fresh',
      version: 1,
      createdAt: '2026-10-01T00:00:00Z',
      updatedAt: '2026-10-01T00:00:00Z',
    });
    await user.click(within(bar()).getByRole('button', { name: 'New folder' }));
    const dialog = await screen.findByRole('dialog', { name: 'New folder' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'FRESH');
    await user.click(within(dialog).getByRole('button', { name: 'Create folder' }));
    expect(
      await within(dialog).findByText('A folder with this name already exists.'),
    ).toBeVisible();
    expect(folderWrites()).toHaveLength(1);
  });

  it('closes on Cancel and sends nothing', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(within(bar()).getByRole('button', { name: 'New folder' }));
    const dialog = await screen.findByRole('dialog', { name: 'New folder' });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(folderWrites()).toHaveLength(0);
  });
});

describe('renaming and deleting a folder', () => {
  it('renames from the chip menu with the version it read', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(within(bar()).getByRole('button', { name: 'Folder menu: Retros' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Rename' }));
    const dialog = await screen.findByRole('dialog', { name: 'Rename folder' });
    const name = within(dialog).getByRole('textbox', { name: 'Name' });
    expect(name).toHaveValue('Retros');
    await user.clear(name);
    await user.type(name, 'Retrospectives');
    await user.click(within(dialog).getByRole('button', { name: 'Rename' }));
    expect(await screen.findByRole('button', { name: 'Retrospectives 1' })).toBeVisible();
    expect(folderWrites()[0]).toMatchObject({
      method: 'PATCH',
      ifMatch: '"1"',
      body: { name: 'Retrospectives' },
    });
    await sawToast('Folder renamed to Retrospectives');
  });

  it('refuses a rename to another folder name', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(within(bar()).getByRole('button', { name: 'Folder menu: Retros' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Rename' }));
    const dialog = await screen.findByRole('dialog', { name: 'Rename folder' });
    const name = within(dialog).getByRole('textbox', { name: 'Name' });
    await user.clear(name);
    await user.type(name, 'RESEARCH');
    await user.click(within(dialog).getByRole('button', { name: 'Rename' }));
    expect(
      await within(dialog).findByText('A folder with this name already exists.'),
    ).toBeVisible();
  });

  it('asks before deleting, keeps the folder on Cancel and says where the boards went', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    await user.click(chip('Retros 1'));
    await user.click(within(bar()).getByRole('button', { name: 'Folder menu: Retros' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Delete folder' }));
    let dialog = await screen.findByRole('dialog', { name: 'Delete folder “Retros”?' });
    expect(within(dialog).getByText(/1 board moves to No folder/)).toBeVisible();
    expect(await runAxe(dialog)).toEqual([]);
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(folderWrites()).toHaveLength(0);
    await user.click(within(bar()).getByRole('button', { name: 'Folder menu: Retros' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Delete folder' }));
    dialog = await screen.findByRole('dialog', { name: 'Delete folder “Retros”?' });
    await user.click(within(dialog).getByRole('button', { name: 'Delete folder' }));
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: /^Retros/ })).toBeNull();
    });
    // The deleted folder was the one shown: the list goes back to All boards.
    expect(within(bar()).getByRole('button', { name: /^All boards/ })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(folderWrites()[0]).toMatchObject({ method: 'DELETE', ifMatch: '"1"' });
    expect(board('B-7').folderId).toBeNull();
    await sawToast('Folder Retros deleted. 1 board is now in No folder');
  });
});

describe('moving a board', () => {
  const openMenu = async (
    user: ReturnType<typeof userEvent.setup>,
    title: string,
  ): Promise<HTMLElement> => {
    await user.click(within(card(title)).getByRole('button', { name: `Board menu: ${title}` }));
    return screen.findByRole('menu', { name: 'Move to folder' });
  };

  it('lists the folders with a check on the current one and No folder last', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    const menu = await openMenu(user, 'Sprint 41 retro');
    const items = within(menu).getAllByRole('menuitem');
    expect(items.map((i) => i.textContent)).toEqual([
      'Planning',
      'Research',
      'Retros',
      'No folder',
    ]);
    expect(within(menu).getByRole('menuitem', { name: 'Retros' })).toHaveAttribute(
      'aria-current',
      'true',
    );
    expect(within(menu).getByRole('menuitem', { name: 'Planning' })).not.toHaveAttribute(
      'aria-current',
    );
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('files a board in a folder with its version as If-Match', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    const menu = await openMenu(user, 'Checkout flow');
    await user.click(within(menu).getByRole('menuitem', { name: 'Research' }));
    await waitFor(() => {
      expect(within(card('Checkout flow')).getByText('Research')).toBeVisible();
    });
    expect(board('B-9').folderId).toBe(folderId('Research'));
    const [write] = mockBoards.writes.filter((w) => w.path === '/api/v1/boards/B-9');
    expect(write).toMatchObject({
      method: 'PATCH',
      ifMatch: '"1"',
      body: { folder_id: folderId('Research') },
    });
    await sawToast('Checkout flow moved to Research');
    // The counts follow the move.
    expect(await screen.findByRole('button', { name: 'Research 3' })).toBeVisible();
  });

  it('takes a board out of its folder with No folder', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    const menu = await openMenu(user, 'Sprint 41 retro');
    await user.click(within(menu).getByRole('menuitem', { name: 'No folder' }));
    await waitFor(() => {
      expect(board('B-7').folderId).toBeNull();
    });
    const [write] = mockBoards.writes.filter((w) => w.path === '/api/v1/boards/B-7');
    expect(write?.body).toEqual({ folder_id: null });
    await sawToast('Sprint 41 retro is now in No folder');
  });

  it('sends nothing for the folder the board is already in', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    const menu = await openMenu(user, 'Sprint 41 retro');
    await user.click(within(menu).getByRole('menuitem', { name: 'Retros' }));
    expect(mockBoards.writes).toHaveLength(0);
  });

  it('turns the entries off for a board the caller can only read', async () => {
    const user = userEvent.setup();
    board('B-11').orgRole = 'viewer';
    await open('/boards');
    await loaded();
    const menu = await openMenu(user, 'Story map: Agents API');
    for (const item of within(menu).getAllByRole('menuitem')) {
      expect(item).toHaveAttribute('aria-disabled', 'true');
    }
  });

  it('tells the person when the board changed meanwhile and reads it again', async () => {
    const user = userEvent.setup();
    await open('/boards');
    await loaded();
    const menu = await openMenu(user, 'Checkout flow');
    // Someone else changes the board after the list was read.
    board('B-9').version = 5;
    await user.click(within(menu).getByRole('menuitem', { name: 'Research' }));
    await sawToast('Could not move the board');
    expect(board('B-9').folderId).toBeNull();
  });

  it('refreshes the folder counts when the list is read again', async () => {
    await open('/boards');
    await loaded();
    expect(chip('Research 2')).toBeVisible();
    // Another client files a board; the list read after its change brings the new count.
    board('B-9').folderId = folderId('Research');
    board('B-9').version += 1;
    await queryClient.invalidateQueries({ queryKey: ['boards', 'list'] });
    expect(await screen.findByRole('button', { name: 'Research 3' })).toBeVisible();
  });
});
