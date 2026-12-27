import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { isColdOpenActive } from './cold-open';
import { resetPaletteLoader } from './preload';
import { usePaletteStore } from './store';

const chunk = vi.hoisted(() => ({ broken: true }));
vi.mock('./Palette', async (importOriginal) => {
  if (chunk.broken) throw new Error('Failed to fetch dynamically imported module');
  return importOriginal();
});

beforeEach(() => {
  chunk.broken = true;
  resetPaletteLoader();
});
afterEach(() => {
  vi.restoreAllMocks();
  usePaletteStore.setState({ open: false, invoker: null });
});

describe('a cold open whose chunk fails to load', () => {
  it('stops capturing keys once the failure notice shows', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const user = userEvent.setup();
    await renderLinks(() => <input aria-label="Quick note" />, {
      services: createFixtureServices({ role: 'admin' }),
    });
    const field = screen.getByRole('textbox', { name: 'Quick note' });
    await user.click(field);
    await user.keyboard('{Control>}k{/Control}');
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load this part');
    expect(isColdOpenActive()).toBe(false);
    await user.click(field);
    await user.keyboard('hello');
    expect((field as HTMLInputElement).value).toBe('hello');
  });
});
