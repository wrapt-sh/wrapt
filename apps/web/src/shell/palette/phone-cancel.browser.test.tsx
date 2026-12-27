import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { mockPhone } from '@/test/phone';
import { renderApp } from '@/test/render-app';
import { usePaletteStore } from './store';

let restore: (() => void) | undefined;

beforeEach(() => {
  localStorage.clear();
  usePaletteStore.setState({ open: false, invoker: null });
});
afterEach(() => {
  restore?.();
  restore = undefined;
});

describe('the command palette on a phone (OS3e)', () => {
  it('shows a Cancel button that closes it and returns focus to where it was', async () => {
    restore = mockPhone();
    const user = userEvent.setup();
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    const tabs = await screen.findByRole('navigation', { name: 'Primary' });
    const first = within(tabs).getAllByRole('link')[0];
    if (!first) throw new Error('no tab');
    first.focus();
    await user.keyboard('{Control>}k{/Control}');
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    const cancel = within(box.closest('[data-slot="command-dialog"]') as HTMLElement).getByRole(
      'button',
      { name: 'Cancel' },
    );
    await user.click(cancel);
    await waitFor(() => {
      expect(screen.queryByRole('combobox', { name: 'Search or run a command' })).toBeNull();
    });
    await waitFor(() => {
      expect(first).toHaveFocus();
    });
  });

  it('has no Cancel button on desktop', async () => {
    const user = userEvent.setup();
    await renderApp('/', { services: createFixtureServices({ role: 'admin' }) });
    await user.keyboard('{Control>}k{/Control}');
    await screen.findByRole('combobox', { name: 'Search or run a command' });
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  });
});
