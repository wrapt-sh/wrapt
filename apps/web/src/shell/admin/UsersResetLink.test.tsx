import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';

const server = setupServer(...handlers);
const sent: { method: string; url: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    sent.push({ method: request.method, url: new URL(request.url).pathname });
  });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock(0);
  sent.length = 0;
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

const resets = () => sent.filter((r) => r.url.endsWith('/password-reset-link'));

async function open() {
  await renderShell('/admin/users', { role: 'admin', api: signed.api });
  const table = await screen.findByRole('table', { name: 'Users' });
  const tom = within(table).getByRole('row', { name: /Tom Becker/ });
  const button = within(tom).getByRole('button', { name: 'Create reset link for Tom Becker' });
  return { tom, button };
}

describe('Admin > Users: Create reset link', () => {
  it('is an action of a person row', async () => {
    const { button } = await open();
    expect(button).toHaveTextContent('Create reset link');
  });

  it('creates the link through the endpoint and shows it once with its lifetime', async () => {
    const user = userEvent.setup();
    const { button } = await open();
    await user.click(button);
    const dialog = await screen.findByRole('dialog', { name: 'Reset link for Tom Becker' });
    const tom = mockState.users.find((u) => u.display_name === 'Tom Becker');
    expect(resets()).toHaveLength(1);
    expect(resets()[0]?.method).toBe('POST');
    expect(resets()[0]?.url).toBe(`/api/v1/admin/users/${tom?.id ?? ''}/password-reset-link`);
    expect(within(dialog).getByText(/\/reset#token=mock-reset-token-example/)).toBeVisible();
    expect(within(dialog).getByText('Shown once. Valid for 24 hours.')).toBeVisible();
    expect(within(dialog).getByText(/tom@wrapt\.example/)).toBeVisible();
  });

  it('copies the link', async () => {
    const user = userEvent.setup();
    const { button } = await open();
    await user.click(button);
    const dialog = await screen.findByRole('dialog', { name: 'Reset link for Tom Becker' });
    await user.click(within(dialog).getByRole('button', { name: 'Copy link' }));
    expect(await navigator.clipboard.readText()).toMatch(/\/reset#token=mock-reset-token-example$/);
  });

  it('clears the link on close and makes a new one the next time', async () => {
    const user = userEvent.setup();
    const { button } = await open();
    await user.click(button);
    const dialog = await screen.findByRole('dialog', { name: 'Reset link for Tom Becker' });
    const footerClose = within(dialog)
      .getAllByRole('button', { name: 'Close' })
      .find((b) => b.textContent.trim() === 'Close');
    await user.click(footerClose as HTMLElement);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Reset link for Tom Becker' })).toBeNull();
    });
    expect(screen.queryByText(/mock-reset-token-example/)).toBeNull();
    await user.click(button);
    await screen.findByRole('dialog', { name: 'Reset link for Tom Becker' });
    expect(resets()).toHaveLength(2);
  });

  it('shows the step-up prompt and no link when a fresh sign-in is needed', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    const { button } = await open();
    await user.click(button);
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByText(/mock-reset-token-example/)).toBeNull();
  });

  it('says it is not available when the server answers 404 (password sign-in is off)', async () => {
    const user = userEvent.setup();
    mockState.account.passwordEnabled = false;
    const { button } = await open();
    await user.click(button);
    const note = await screen.findByRole('alert');
    expect(note).toHaveTextContent('Not available');
    expect(screen.queryByRole('dialog')).toBeNull();
  });
});
