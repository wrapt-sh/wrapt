import { fireEvent, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';

// fireEvent, not userEvent: hovering would start a second import that this mock never settles.
vi.mock('./AccountMenuPopup', () => {
  throw new Error('Failed to fetch dynamically imported module');
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe('an account menu chunk that fails to load', () => {
  it('shows an inline alert in the module rail; the frame stays', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    await renderApp('/tasks', { services: createFixtureServices({ role: 'admin' }) });
    fireEvent.click(screen.getByRole('button', { name: /^Account menu/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load this part');
    expect(screen.getByRole('link', { name: /Tasks/ })).toBeVisible();
    expect(screen.queryByText(/Something broke/)).toBeNull();
  });
});
