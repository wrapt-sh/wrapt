import { screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import { mockPhone } from '@/test/phone';
import { open, setupBoardsWorld } from './harness';

/* A board on a phone (OS3e): the existing read-only state, no tools, a "View only" note. */
setupBoardsWorld();

let restore: (() => void) | undefined;
afterEach(() => {
  restore?.();
  restore = undefined;
});

describe('a board on a phone', () => {
  it('is view only: the note, no dock, no minimap, the canvas stays', async () => {
    restore = mockPhone();
    await open('/boards/B-7');
    expect(await screen.findByText('Releases were calm')).toBeVisible();
    expect(screen.getByText('View only on phone')).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('toolbar', { name: 'Tools' })).toBeNull();
    });
    expect(screen.queryByRole('group', { name: 'Minimap' })).toBeNull();
    expect(screen.getByRole('application', { name: 'Board canvas' })).toBeVisible();
  });

  it('leaves the Frames panel out and compacts the bar: back, title, nothing else', async () => {
    restore = mockPhone();
    await open('/boards/B-7');
    expect(await screen.findByText('Releases were calm')).toBeVisible();
    expect(screen.queryByRole('complementary', { name: 'Frames' })).toBeNull();
    const bar = document.querySelector('[data-slot="board-bar"]');
    if (!(bar instanceof HTMLElement)) throw new Error('The board bar is missing');
    expect(within(bar).getByRole('link', { name: 'Boards' })).toBeVisible();
    expect(within(bar).queryByRole('button', { name: 'Share' })).toBeNull();
    expect(within(bar).queryByRole('button', { name: /Star board/ })).toBeNull();
    expect(within(bar).queryByRole('button', { name: 'Frames panel' })).toBeNull();
  });

  it('keeps the tools and no note on desktop', async () => {
    await open('/boards/B-7');
    await screen.findByText('Releases were calm');
    expect(screen.getByRole('toolbar', { name: 'Tools' })).toBeVisible();
    expect(screen.queryByText('View only on phone')).toBeNull();
  });
});
