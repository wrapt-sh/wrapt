import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockBoards } from '@/mocks/boards';
import { MOCK_USERS } from '@/mocks/fixtures';
import { open, setupBoardsWorld } from './harness';

setupBoardsWorld();

const board = (key: string) => {
  const found = mockBoards.boards.get(key);
  if (!found) throw new Error(`no board ${key}`);
  return found;
};
const id = (index: number): string => {
  const entry = MOCK_USERS[index];
  if (!entry) throw new Error('fixture user missing');
  return entry.user.id;
};

async function openShare(key: string, user: number) {
  await open(`/boards/${key}`, { user });
  await userEvent.click(await screen.findByRole('button', { name: 'Share' }));
  return screen.findByRole('dialog');
}

describe('the share dialog (BD3 T6)', () => {
  it('opens from Share and from the access chip, and lists the owner by name', async () => {
    await open('/boards/B-7');
    await userEvent.click(await screen.findByRole('button', { name: /Workspace · can edit/ }));
    const dialog = await screen.findByRole('dialog');
    expect(within(dialog).getByText(/Share “Sprint 41 retro”/)).toBeVisible();
    const people = within(dialog).getByRole('list', { name: 'People with access' });
    expect(await within(people).findByText('Maya Lind')).toBeVisible();
    expect(within(people).getByText('Owner')).toBeVisible();
    expect(dialog.textContent).not.toMatch(/0192f3a0-/);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it('restricts the board and shows it in the access chip', async () => {
    const dialog = await openShare('B-7', 0);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Restricted' }));
    await waitFor(() => {
      expect(board('B-7').visibility).toBe('restricted');
    });
    // The workspace role has no meaning once the board is restricted.
    expect(within(dialog).queryByRole('group', { name: 'Workspace role' })).toBeNull();
    await waitFor(() => {
      expect(document.querySelector('[data-slot="access-chip"]')).toHaveTextContent('Restricted');
    });
  });

  it('changes what the workspace can do', async () => {
    const dialog = await openShare('B-7', 0);
    await userEvent.click(within(dialog).getByRole('button', { name: 'Can view' }));
    await waitFor(() => {
      expect(board('B-7').orgRole).toBe('viewer');
    });
    expect(within(dialog).getByRole('button', { name: 'Can view' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('adds a person by name with the editor role', async () => {
    board('B-7').visibility = 'restricted';
    const dialog = await openShare('B-7', 0);
    await userEvent.click(within(dialog).getByRole('combobox', { name: 'Add people' }));
    await userEvent.click(await screen.findByRole('option', { name: /Tom Becker/ }));
    await waitFor(() => {
      expect(board('B-7').members.get(id(1))).toBe('editor');
    });
    const people = within(dialog).getByRole('list', { name: 'People with access' });
    expect(await within(people).findByText('Tom Becker')).toBeVisible();
    expect(within(people).getByRole('combobox', { name: 'Role of Tom Becker' })).toHaveValue(
      'editor',
    );
  });

  it('changes and removes a member', async () => {
    const dialog = await openShare('B-9', 1);
    const role = await within(dialog).findByRole('combobox', { name: 'Role of Maya Lind' });
    await userEvent.selectOptions(role, 'commenter');
    await waitFor(() => {
      expect(board('B-9').members.get(id(0))).toBe('commenter');
    });
    await userEvent.click(within(dialog).getByRole('button', { name: 'Remove Maya Lind' }));
    await waitFor(() => {
      expect(board('B-9').members.size).toBe(0);
    });
    await waitFor(() => {
      expect(within(dialog).queryByText('Maya Lind')).toBeNull();
    });
  });

  it('copies the link to the board', async () => {
    const user = userEvent.setup();
    await open('/boards/B-7');
    await user.click(await screen.findByRole('button', { name: 'Share' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Copy link' }));
    await waitFor(async () => {
      expect(await navigator.clipboard.readText()).toMatch(/\/boards\/B-7$/);
    });
  });

  it('gives a person who is not the owner the facts and the link, no controls', async () => {
    const dialog = await openShare('B-9', 0);
    expect(within(dialog).getByText('Only the owner can change who has access.')).toBeVisible();
    expect(within(dialog).getByRole('button', { name: 'Restricted' })).toBeDisabled();
    expect(within(dialog).getByRole('button', { name: 'Workspace' })).toBeDisabled();
    expect(within(dialog).queryByRole('combobox', { name: 'Add people' })).toBeNull();
    expect(within(dialog).queryByRole('button', { name: /^Remove / })).toBeNull();
    expect(within(dialog).getByRole('button', { name: 'Copy link' })).toBeEnabled();
    expect(await within(dialog).findByText('Tom Becker')).toBeVisible();
    expect(within(dialog).getByText('Owner')).toBeVisible();
  });
});
