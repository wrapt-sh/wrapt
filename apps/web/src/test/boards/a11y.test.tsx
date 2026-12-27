import { screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { runAxe } from '../axe';
import { open, setupBoardsWorld } from './harness';

setupBoardsWorld();

const listbox = () => screen.getByRole('listbox', { name: 'Board items' });

describe('the board screen semantics (BD7c1 C3)', () => {
  it('describes the canvas, lists the items and has no accessibility violations', async () => {
    const { container } = await open('/boards/B-7');
    await screen.findByText('Releases were calm');
    const canvas = screen.getByRole('application', { name: 'Board canvas' });
    const help = canvas.getAttribute('aria-describedby');
    expect(help).toBeTruthy();
    expect(document.getElementById(help ?? '')).toHaveTextContent(
      /Escape returns to the item list/,
    );
    await waitFor(() => {
      expect(listbox()).toBeInTheDocument();
    });
    expect(
      screen
        .getAllByRole('option')
        .some((o) => /^Sticky note: Releases were calm/.test(o.getAttribute('aria-label') ?? '')),
    ).toBe(true);
    // Names, never ids.
    expect(listbox().textContent).not.toMatch(/0198f0c0-/);
    expect(await runAxe(container)).toEqual([]);
  });
});
