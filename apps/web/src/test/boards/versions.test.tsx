import { getItems, readAllItems } from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { mockBoards } from '@/mocks/boards';
import { getBoardsCollabServer } from '@/mocks/boards-collab';
import { mockVersionCalls } from '@/mocks/boards-versions';
import { runAxe } from '../axe';
import { open, server, setupBoardsWorld } from './harness';

setupBoardsWorld();
afterEach(() => {
  vi.restoreAllMocks();
});

/** A recorder per canvas: the snapshot's own, apart from the minimap's. */
function stubCanvases() {
  const snapshot = new RecordingContext();
  const page = Object.assign(new RecordingContext(), { setTransform: () => undefined });
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (
    this: HTMLCanvasElement,
  ) {
    return (this.dataset['slot'] === 'version-snapshot'
      ? snapshot
      : page) as unknown as CanvasRenderingContext2D;
  } as never);
  return snapshot;
}

const doc = () => {
  const board = mockBoards.boards.get('B-7');
  if (!board) throw new Error('no board B-7');
  return getBoardsCollabServer().doc(board.id);
};

async function openHistory(url = '/boards/B-7', user?: number) {
  await open(url, user === undefined ? undefined : { user });
  // The first open in a file pays the board route's lazy chunks and the socket's first sync. On a
  // loaded CI shard that passed the 1 s default (job 141550851615, shell rendered, no board yet).
  // This still waits on the board's own first item, only with a budget for that cold load.
  await screen.findByText('Releases were calm', undefined, { timeout: 5000 });
  await userEvent.click(screen.getByRole('button', { name: 'Board menu' }));
  await userEvent.click(await screen.findByRole('menuitem', { name: 'Version history' }));
  return screen.findByRole('complementary', { name: 'Version history' });
}

async function saveVersion(panel: HTMLElement, name: string) {
  await userEvent.click(within(panel).getByRole('button', { name: 'Save version' }));
  const dialog = await screen.findByRole('dialog', { name: 'Save version' });
  await userEvent.type(within(dialog).getByRole('textbox', { name: 'Name' }), name);
  await userEvent.click(within(dialog).getByRole('button', { name: 'Save version' }));
  await waitFor(() => {
    expect(screen.queryByRole('dialog', { name: 'Save version' })).toBeNull();
  });
}

describe('the version history (BD4 T9)', () => {
  it('opens from the board menu and lists the versions with author, time and item count', async () => {
    const panel = await openHistory();
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    const rows = within(list).getAllByRole('listitem');
    expect(rows).toHaveLength(1);
    expect(within(rows[0] as HTMLElement).getByText('Automatic')).toBeVisible();
    expect(rows[0]?.textContent).toMatch(/\d+ items?/);
    expect(rows[0]?.querySelector('time')).not.toBeNull();
    // Names, never ids.
    expect(panel.textContent).not.toMatch(/0198f0c0-/);
  });

  it('saves a named version, which then heads the list', async () => {
    const panel = await openHistory();
    await within(panel).findByRole('list', { name: 'Versions' });
    await userEvent.click(within(panel).getByRole('button', { name: 'Save version' }));
    const dialog = await screen.findByRole('dialog', { name: 'Save version' });
    // A name is required.
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save version' }));
    expect(within(dialog).getByText('Enter a name.')).toBeVisible();
    expect(mockVersionCalls).toEqual([]);
    await userEvent.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Before launch');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Save version' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Save version' })).toBeNull();
    });
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    await waitFor(() => {
      expect(within(list).getAllByRole('listitem')).toHaveLength(2);
    });
    expect(within(list).getAllByRole('listitem')[0]).toHaveTextContent('Before launch');
    expect(mockVersionCalls).toEqual([{ op: 'save', board: 'B-7', label: 'Before launch' }]);
  });

  it('previews the snapshot on select: metadata and a read-only canvas of the saved items', async () => {
    const snapshot = stubCanvases();
    const panel = await openHistory();
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    await userEvent.click(within(list).getByRole('button', { name: /Automatic/ }));
    const preview = within(panel).getByRole('group', { name: 'Preview of Automatic' });
    expect(preview).toHaveTextContent(/Taken by/);
    expect(
      await within(preview).findByRole('img', { name: 'Snapshot of Automatic' }),
    ).toBeVisible();
    expect(preview.querySelector('canvas[data-slot="version-snapshot"]')).not.toBeNull();
    await waitFor(() => {
      expect(JSON.stringify(snapshot.calls)).toContain('Releases were calm');
    });
  });

  it('shows the saved content after a later edit, not the live items', async () => {
    const snapshot = stubCanvases();
    const panel = await openHistory();
    await within(panel).findByRole('list', { name: 'Versions' });
    await saveVersion(panel, 'Known good');
    const sticky = readAllItems(doc()).find((i) => i.text === 'Pairing helped onboarding');
    if (!sticky) throw new Error('fixture sticky missing');
    getItems(doc()).delete(sticky.id);
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    await userEvent.click(await within(list).findByRole('button', { name: /Known good/ }));
    await waitFor(() => {
      // The sticky's text wraps at the recorder's 7 px per character, so match its first word.
      expect(JSON.stringify(snapshot.calls)).toContain('Pairing');
    });
  });

  it('shows loading, then an error in place when the snapshot cannot be read', async () => {
    server.use(
      http.get('/api/v1/boards/:key/versions/:id', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/not-found',
            title: 'Not found',
            status: 404,
            code: 'not_found',
            detail: 'The snapshot is gone.',
          },
          { status: 404, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const panel = await openHistory();
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    await userEvent.click(within(list).getByRole('button', { name: /Automatic/ }));
    const preview = within(panel).getByRole('group', { name: 'Preview of Automatic' });
    expect(await within(preview).findByRole('alert')).toBeVisible();
    expect(preview.querySelector('canvas')).toBeNull();
    // Restore stays available.
    expect(within(preview).getByRole('button', { name: 'Restore' })).toBeVisible();
  });

  it('restores after a confirmation: the safety version first, then the restore, and the open board converges', async () => {
    const panel = await openHistory();
    await within(panel).findByRole('list', { name: 'Versions' });
    await saveVersion(panel, 'Known good');
    // Someone removes a sticky; the open board follows the socket.
    const sticky = readAllItems(doc()).find((i) => i.text === 'Releases were calm');
    if (!sticky) throw new Error('fixture sticky missing');
    getItems(doc()).delete(sticky.id);
    await waitFor(() => {
      expect(screen.queryByText('Releases were calm')).toBeNull();
    });

    const list = await within(panel).findByRole('list', { name: 'Versions' });
    await userEvent.click(await within(list).findByRole('button', { name: /Known good/ }));
    await userEvent.click(within(panel).getByRole('button', { name: 'Restore' }));
    const dialog = await screen.findByRole('dialog', { name: /^Restore/ });
    expect(dialog).toHaveTextContent(
      'Restore applies as a change; everyone stays connected. A “Before restore” version is saved first; restore that version to go back.',
    );
    // Nothing happens before the person confirms.
    expect(mockVersionCalls.map((c) => c.op)).toEqual(['save']);
    takeNotifications();
    await userEvent.click(within(dialog).getByRole('button', { name: 'Restore' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Restore/ })).toBeNull();
    });
    expect(mockVersionCalls.map((c) => `${c.op}:${c.label ?? ''}`)).toEqual([
      'save:Known good',
      'save:Before restore',
      'restore:',
    ]);
    // The board was not reloaded: the document came back through the collaboration socket.
    expect(await screen.findByText('Releases were calm')).toBeVisible();
    // The toast is either still queued or already drained into the viewport by the bridge.
    const summary = /“Known good”: 1 restored, 0 changed, 0 removed/;
    const queued: string[] = [];
    await waitFor(() => {
      queued.push(...takeNotifications().map((n) => n.description ?? ''));
      const shown = queued.some((text) => summary.test(text));
      expect(shown || screen.queryByText(summary) !== null).toBe(true);
    });
    const after = await within(panel).findByRole('list', { name: 'Versions' });
    await waitFor(() => {
      expect(within(after).getAllByRole('listitem')[0]).toHaveTextContent('Before restore');
    });
  });

  it('deletes a named version, never an automatic one', async () => {
    const panel = await openHistory();
    await within(panel).findByRole('list', { name: 'Versions' });
    await saveVersion(panel, 'Throwaway');
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    await userEvent.click(await within(list).findByRole('button', { name: /Automatic/ }));
    expect(within(panel).queryByRole('button', { name: /Delete version/ })).toBeNull();
    await userEvent.click(within(list).getByRole('button', { name: /Throwaway/ }));
    await userEvent.click(within(panel).getByRole('button', { name: 'Delete version Throwaway' }));
    await waitFor(() => {
      expect(within(panel).queryByText('Throwaway')).toBeNull();
    });
    expect(mockVersionCalls.map((c) => c.op)).toEqual(['save', 'delete']);
  });

  it('lets an editor delete a named version, as the backend does', async () => {
    const board = mockBoards.boards.get('B-7');
    if (board) board.orgRole = 'editor';
    const panel = await openHistory('/boards/B-7', 1);
    await within(panel).findByRole('list', { name: 'Versions' });
    await saveVersion(panel, 'Editors may delete');
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    await userEvent.click(await within(list).findByRole('button', { name: /Editors may delete/ }));
    await userEvent.click(
      within(panel).getByRole('button', { name: 'Delete version Editors may delete' }),
    );
    await waitFor(() => {
      expect(within(panel).queryByText('Editors may delete')).toBeNull();
    });
    expect(mockVersionCalls.map((c) => c.op)).toEqual(['save', 'delete']);
  });

  it('shows a viewer the list and the snapshots only', async () => {
    const board = mockBoards.boards.get('B-7');
    if (board) board.orgRole = 'viewer';
    const panel = await openHistory('/boards/B-7', 1);
    const list = await within(panel).findByRole('list', { name: 'Versions' });
    expect(within(panel).queryByRole('button', { name: 'Save version' })).toBeNull();
    await userEvent.click(within(list).getByRole('button', { name: /Automatic/ }));
    expect(within(panel).getByRole('group', { name: 'Preview of Automatic' })).toBeVisible();
    expect(within(panel).queryByRole('button', { name: 'Restore' })).toBeNull();
    expect(within(panel).queryByRole('button', { name: /Delete version/ })).toBeNull();
  });

  it('has no axe violations, with the panel open', async () => {
    const panel = await openHistory();
    await within(panel).findByRole('list', { name: 'Versions' });
    expect(await runAxe(panel)).toEqual([]);
  });

  it('closes with its button', async () => {
    const panel = await openHistory();
    await userEvent.click(within(panel).getByRole('button', { name: 'Close version history' }));
    expect(screen.queryByRole('complementary', { name: 'Version history' })).toBeNull();
  });
});
