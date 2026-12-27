import { act, configure, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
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

// Testing Library wraps every render in <StrictMode>: effects run, clean up and run again.
beforeAll(() => {
  configure({ reactStrictMode: true });
});
afterAll(() => {
  configure({ reactStrictMode: false });
});
beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});

describe('a cold open under StrictMode', () => {
  it('resolves a ref typed while the chunk loaded, and settles (not busy)', async () => {
    const user = userEvent.setup();
    const services = createFixtureServices({ role: 'admin' });
    await renderLinks(() => <input aria-label="Quick note" />, { services });
    await user.click(screen.getByRole('textbox', { name: 'Quick note' }));
    await user.keyboard('{Control>}k{/Control}');
    await user.keyboard('T-205');
    await act(async () => {
      gate.release();
      await gate.promise;
    });
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    await waitFor(() => {
      expect(box).toHaveValue('T-205');
    });
    const expected = (await services.refs.resolve('T-205')).title;
    expect(expected).toBeTruthy();
    const group = await screen.findByRole('group', { name: 'Reference' });
    await waitFor(() => {
      expect(group).toHaveTextContent(expected ?? '');
    });
    await waitFor(() => {
      expect(box).not.toHaveAttribute('aria-busy', 'true');
    });
  });
});
