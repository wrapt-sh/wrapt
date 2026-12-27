import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { usePaletteStore } from './store';

// The palette chunk is held back until the test lets it go: a cold open.
const gate = vi.hoisted(() => {
  let release: () => void = () => undefined;
  const promise = new Promise<void>((resolve) => {
    release = resolve;
  });
  return {
    promise,
    release: () => {
      release();
    },
  };
});
vi.mock('./Palette', async (importOriginal) => {
  await gate.promise;
  return importOriginal();
});

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

const chord = '{Control>}k{/Control}';
const Page = () => <input aria-label="Quick note" className="m-4 border p-1" />;
const admin = () => createFixtureServices({ role: 'admin' });

describe('a cold open (chunk still loading)', () => {
  it('Esc cancels the pending open and types nothing anywhere', async () => {
    const user = userEvent.setup();
    await renderLinks(Page, { services: admin() });
    const field = screen.getByRole('textbox', { name: 'Quick note' });
    await user.click(field);
    await user.keyboard(chord);
    expect(usePaletteStore.getState().open).toBe(true);
    await user.keyboard('ab{Escape}');
    expect(usePaletteStore.getState().open).toBe(false);
    expect(field).toHaveValue('');
    // The listener is gone: typing now reaches the field again.
    await user.keyboard('x');
    expect(field).toHaveValue('x');
  });

  it('buffers printable keys and Backspace into the initial query and types nothing into the focused field', async () => {
    const user = userEvent.setup();
    await renderLinks(Page, { services: admin() });
    const field = screen.getByRole('textbox', { name: 'Quick note' });
    await user.click(field);
    await user.keyboard(chord);
    await user.keyboard('ab-1{Backspace}4');
    expect(field).toHaveValue('');
    expect(screen.queryByRole('dialog')).toBeNull();

    await act(async () => {
      gate.release();
      await gate.promise;
    });
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    await waitFor(() => {
      expect(box).toHaveValue('ab-4');
    });
    expect(field).toHaveValue('');
    await waitFor(() => {
      expect(box).toHaveFocus();
    });
    // The caret sits after the buffered text, so typing continues it.
    await user.keyboard('2');
    expect(box).toHaveValue('ab-42');
  });

  it('a warm open buffers nothing and starts with an empty query', async () => {
    const user = userEvent.setup();
    await renderLinks(Page, { services: admin() });
    await user.keyboard(chord);
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    expect(box).toHaveValue('');
  });
});
