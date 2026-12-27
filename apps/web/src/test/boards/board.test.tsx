import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockBoards } from '@/mocks/boards';
import { runAxe } from '../axe';
import { open, setupBoardsWorld } from './harness';

setupBoardsWorld();

const board = (key: string) => {
  const found = mockBoards.boards.get(key);
  if (!found) throw new Error(`no board ${key}`);
  return found;
};

describe('the board screen (BD3 T3)', () => {
  it('opens a board: page bar, the live items, the dock, zoom and minimap', async () => {
    await open('/boards/B-7');
    // The page bar names the board and who can open it; the document arrives from the socket.
    expect(await screen.findByRole('button', { name: 'Sprint 41 retro' })).toBeVisible();
    expect(screen.getByRole('button', { name: /Workspace · can edit/ })).toBeInTheDocument();
    expect(await screen.findByText('Releases were calm')).toBeVisible();
    expect(screen.getByText('Sprint retrospective')).toBeVisible();
    await waitFor(() => {
      expect(screen.getByText('Saved')).toBeVisible();
    });
    expect(screen.getByRole('toolbar', { name: 'Tools' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Zoom level' })).toHaveTextContent('100%');
    expect(screen.getByRole('group', { name: 'Minimap' })).toBeVisible();
    expect(screen.getByRole('application', { name: 'Board canvas' })).toBeVisible();
    // Names, never ids.
    expect(document.body.textContent).not.toMatch(/0198f0c0-/);
  });

  it('draws the connector of the document as its own SVG, in the item layer', async () => {
    await open('/boards/B-7');
    await screen.findByText('Releases were calm');
    const canvas = screen.getByRole('application', { name: 'Board canvas' });
    expect(canvas.querySelectorAll('[data-bi]').length).toBeGreaterThan(0);
    const connector = canvas.querySelector('svg[data-slot="connector"] [data-type="connector"]');
    expect(connector).not.toBeNull();
    expect(connector?.querySelector('.bc-line')).not.toBeNull();
    // Frames are drawn (BD4 T2), as boxes with a title bar, behind the other items.
    const frame = canvas.querySelector<HTMLElement>('[data-type="frame"]');
    expect(frame).not.toBeNull();
    expect(frame?.querySelector('.bi-ftn')?.textContent).toBeTruthy();
    expect(frame?.querySelector('.bi-fc')).not.toBeNull();
  });

  it('shows the keys of the tools and takes N, then a click, to a new sticky', async () => {
    await open('/boards/B-7');
    await screen.findByText('Releases were calm');
    const canvas = screen.getByRole('application', { name: 'Board canvas' });
    const before = canvas.querySelectorAll('.bi-sticky').length;
    await userEvent.click(screen.getByRole('button', { name: 'Sticky note' }));
    expect(screen.getByRole('button', { name: 'Sticky note' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    fireEvent.pointerDown(canvas, { clientX: 700, clientY: 500, button: 0, pointerId: 1 });
    fireEvent.pointerUp(canvas, { clientX: 700, clientY: 500, button: 0, pointerId: 1 });
    await waitFor(() => {
      expect(canvas.querySelectorAll('.bi-sticky').length).toBe(before + 1);
    });
    expect(screen.getByRole('button', { name: 'Select' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('renames the board from the page bar', async () => {
    await open('/boards/B-7');
    await userEvent.click(await screen.findByRole('button', { name: 'Sprint 41 retro' }));
    const field = screen.getByRole('textbox', { name: 'Board title' });
    await userEvent.clear(field);
    await userEvent.type(field, 'Sprint 42 retro{Enter}');
    await waitFor(() => {
      expect(board('B-7').title).toBe('Sprint 42 retro');
    });
    expect(await screen.findByRole('button', { name: 'Sprint 42 retro' })).toBeVisible();
  });

  it('stars the board from the page bar', async () => {
    await open('/boards/B-3');
    await userEvent.click(await screen.findByRole('button', { name: 'Star board' }));
    await waitFor(() => {
      expect(board('B-3').stars.size).toBe(1);
    });
  });

  it('opens a read-only board for a viewer: no rename, tools off, zoom works', async () => {
    board('B-7').orgRole = 'viewer';
    await open('/boards/B-7', { user: 1 });
    expect(await screen.findByText('Releases were calm')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Sprint 41 retro' })).toBeNull();
    expect(screen.getByText('Sprint 41 retro')).toHaveAttribute('aria-current', 'page');
    expect(screen.getByRole('button', { name: 'Sticky note' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Undo' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Zoom in' }));
    expect(screen.getByRole('button', { name: 'Zoom level' })).toHaveTextContent('125%');
  });

  it('says so when the board cannot be loaded', async () => {
    await open('/boards/B-999');
    expect(await screen.findByRole('alert')).toHaveTextContent('B-999 could not be loaded');
    expect(screen.getByRole('link', { name: 'Back to boards' })).toBeVisible();
  });

  it('offers templates on an empty board', async () => {
    board('B-7').itemCount = 0;
    await open('/boards/B-7');
    const group = await screen.findByRole('group', { name: 'Templates' });
    expect(within(group).getAllByRole('button').length).toBeGreaterThan(0);
    expect(screen.getByText('Start with')).toBeVisible();
  });

  it('has no accessibility violations', async () => {
    const { container } = await open('/boards/B-7');
    await screen.findByText('Releases were calm');
    expect(await runAxe(container)).toEqual([]);
  });
});
