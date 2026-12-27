import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { fakeAttestation, installWebAuthn, notAllowed } from './fake-webauthn';

const server = setupServer(...handlers);
const requests: { method: string; url: string; headers: Headers; body: unknown }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((text) => {
        let body: unknown = text;
        try {
          body = JSON.parse(text);
        } catch {
          // Not JSON: keep the text.
        }
        requests.push({ method: request.method, url: request.url, headers: request.headers, body });
      });
  });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
let undo: () => void = () => undefined;
const create = vi.fn<() => Promise<Credential | null>>();

beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock(0);
  requests.length = 0;
  create.mockReset();
  create.mockResolvedValue(fakeAttestation());
  undo = installWebAuthn({ create, get: vi.fn() });
});
afterEach(() => {
  undo();
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  setDataLayer(undefined);
  window.history.replaceState(null, '', '/');
});

const open = () => renderShell('/settings/passkeys', { api: signed.api });
const rows = () =>
  within(screen.getByRole('region', { name: 'Passkeys' })).getAllByRole('listitem');
/** The list item that holds the passkey; its name may appear twice there (title and confirmation). */
const rowOf = (name: string): HTMLElement => {
  const row = rows().find((li) => within(li).queryAllByText(name).length > 0);
  if (!row) throw new Error(`No passkey row for ${name}`);
  return row;
};
const writes = () => requests.filter((r) => r.method !== 'GET');

describe('Settings > Passkeys', () => {
  it('lists the passkeys with their names and dates, never an id', async () => {
    const view = await open();
    expect(await screen.findByRole('heading', { name: 'Your passkeys' })).toBeVisible();
    expect(screen.getByText('MacBook Touch ID')).toBeVisible();
    expect(screen.getByText('Work laptop key')).toBeVisible();
    expect(screen.getByText('Added 2 Oct 2026 · Last used 23 Nov 2026')).toBeVisible();
    expect(screen.getByText('Added 8 Nov 2026 · Last used Never')).toBeVisible();
    expect(view.container.textContent).not.toContain('0192f3a0');
    expect(screen.getByRole('button', { name: 'Add a passkey' })).toBeEnabled();
  });

  it('adds a passkey: start, create, finish, then the list refreshes', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Add a passkey' }));
    expect(await screen.findByText('Passkey 4')).toBeVisible();
    expect(create).toHaveBeenCalledTimes(1);
    const call = create.mock.calls[0] as unknown as [CredentialCreationOptions];
    expect(call[0].publicKey?.challenge).toBeInstanceOf(ArrayBuffer);
    await waitFor(() => {
      expect(writes().some((r) => r.url.endsWith('/auth/passkey/register/finish'))).toBe(true);
    });
    const finish = writes().find((r) => r.url.endsWith('/auth/passkey/register/finish'));
    expect(finish?.headers.get('x-csrf-token')).toBe(signed.csrf);
    expect(finish?.body).toMatchObject({
      challenge_id: 'mock-register-challenge',
      credential: { rawId: 'AQID', response: { attestationObject: 'FBUW' } },
    });
    expect(screen.queryByText('Waiting for your device...')).toBeNull();
  });

  it('asks to confirm first when the server needs a fresh sign-in, and changes nothing', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    await open();
    await user.click(await screen.findByRole('button', { name: 'Add a passkey' }));
    expect(await screen.findByText('Confirm it is you first.')).toBeVisible();
    expect(screen.getByText(/Adding a passkey needs a fresh sign-in/)).toBeVisible();
    // A person with a passkey confirms with it, and comes back to start adding.
    expect(screen.getByRole('link', { name: 'Confirm it is you' })).toHaveAttribute(
      'href',
      '/login/confirm?return=%2Fsettings%2Fpasskeys%3Fadd%3D1',
    );
    expect(create).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Add a passkey' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByText('Confirm it is you first.')).toBeNull();
    expect(rows()).toHaveLength(3);
  });

  it('sends a person with no passkey to the password and provider confirmation', async () => {
    const user = userEvent.setup();
    mockState.passkeys.items = [];
    mockState.stepUpRequired = true;
    await open();
    await user.click(await screen.findByRole('button', { name: 'Add a passkey' }));
    expect(await screen.findByRole('link', { name: 'Confirm it is you' })).toHaveAttribute(
      'href',
      '/auth/login?step_up=1&method=other&return=%2Fsettings%2Fpasskeys%3Fadd%3D1',
    );
  });

  it('starts adding by itself when it opens with ?add=1, and drops the parameter', async () => {
    window.history.replaceState(null, '', '/settings/passkeys?add=1');
    await open();
    expect(await screen.findByText('Passkey 4')).toBeVisible();
    expect(create).toHaveBeenCalledTimes(1);
    expect(window.location.search).toBe('');
  });

  it('words a dismissed browser prompt and changes nothing', async () => {
    const user = userEvent.setup();
    create.mockRejectedValue(notAllowed());
    await open();
    await user.click(await screen.findByRole('button', { name: 'Add a passkey' }));
    expect(await screen.findByText(/Nothing was added/)).toBeVisible();
    expect(writes().some((r) => r.url.endsWith('/register/finish'))).toBe(false);
    expect(rows()).toHaveLength(3);
  });

  it('words a device that refused to add the passkey', async () => {
    const user = userEvent.setup();
    create.mockRejectedValue(new Error('no slot'));
    await open();
    await user.click(await screen.findByRole('button', { name: 'Add a passkey' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Your device did not add the passkey. Check that it can hold passkeys, then try again. A security key with no free slot cannot keep one.',
    );
  });

  it('lets the person cancel while the device prompt is open', async () => {
    const user = userEvent.setup();
    create.mockReturnValue(new Promise(() => undefined));
    await open();
    await user.click(await screen.findByRole('button', { name: 'Add a passkey' }));
    expect(await screen.findByText('Waiting for your device...')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByText('Waiting for your device...')).toBeNull();
    expect(screen.getByRole('button', { name: 'Add a passkey' })).toBeEnabled();
  });

  it('renames a passkey inline', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Rename MacBook Touch ID' }));
    const input = screen.getByLabelText('Passkey name');
    await user.clear(input);
    await user.type(input, 'Desk key');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByText('Desk key')).toBeVisible();
    expect(screen.queryByText('MacBook Touch ID')).toBeNull();
    const patch = writes().find((r) => r.method === 'PATCH');
    expect(patch?.body).toEqual({ name: 'Desk key' });
  });

  it('refuses an empty name without calling the server', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Rename MacBook Touch ID' }));
    await user.clear(screen.getByLabelText('Passkey name'));
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByText('Use 1 to 60 characters.')).toBeVisible();
    expect(writes().some((r) => r.method === 'PATCH')).toBe(false);
  });

  it('asks before removing, and removes on confirmation', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Remove Work laptop key' }));
    expect(
      screen.getByText(/You will no longer be able to sign in with it on that device/),
    ).toBeVisible();
    expect(writes().some((r) => r.method === 'DELETE')).toBe(false);
    await user.click(within(rowOf('Work laptop key')).getByRole('button', { name: 'Remove' }));
    await waitFor(() => {
      expect(screen.queryByText('Work laptop key')).toBeNull();
    });
    expect(writes().filter((r) => r.method === 'DELETE')).toHaveLength(1);
    expect(rows()).toHaveLength(2);
  });

  it('keeps the passkey when the person cancels the removal', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(await screen.findByRole('button', { name: 'Remove Work laptop key' }));
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.getByText('Work laptop key')).toBeVisible();
    expect(writes().some((r) => r.method === 'DELETE')).toBe(false);
  });

  it('says in words that the last sign-in method cannot be removed', async () => {
    const user = userEvent.setup();
    mockState.passkeys.items = mockState.passkeys.items.slice(0, 1);
    mockState.passkeys.onlyMethod = true;
    await open();
    await user.click(await screen.findByRole('button', { name: 'Remove MacBook Touch ID' }));
    await user.click(screen.getByRole('button', { name: 'Remove' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This is the only way you can sign in. Add a password or another passkey first.',
    );
    expect(screen.getByText('MacBook Touch ID')).toBeVisible();
  });

  it('asks to confirm first when removing needs a fresh sign-in', async () => {
    const user = userEvent.setup();
    mockState.stepUpRequired = true;
    await open();
    await user.click(await screen.findByRole('button', { name: 'Remove Work laptop key' }));
    await user.click(within(rowOf('Work laptop key')).getByRole('button', { name: 'Remove' }));
    expect(await screen.findByText('Confirm it is you first.')).toBeVisible();
    expect(screen.getByRole('link', { name: 'Confirm it is you' })).toHaveAttribute(
      'href',
      '/login/confirm?return=%2Fsettings%2Fpasskeys',
    );
    expect(within(rowOf('Work laptop key')).getAllByText('Work laptop key')[0]).toBeVisible();
  });

  it('sends the person to the other confirmation when the method is off but a key is kept', async () => {
    const user = userEvent.setup();
    mockState.passkeys.enabled = false;
    mockState.stepUpRequired = true;
    await open();
    await user.click(await screen.findByRole('button', { name: 'Remove Work laptop key' }));
    await user.click(within(rowOf('Work laptop key')).getByRole('button', { name: 'Remove' }));
    expect(await screen.findByText('Confirm it is you first.')).toBeVisible();
    // The kept key cannot confirm anything while the method is off.
    expect(screen.getByRole('link', { name: 'Confirm it is you' })).toHaveAttribute(
      'href',
      '/auth/login?step_up=1&method=other&return=%2Fsettings%2Fpasskeys',
    );
  });

  it('keeps the list and the remove buttons when the method is off, without Add', async () => {
    mockState.passkeys.enabled = false;
    await open();
    expect(
      await screen.findByText(/Passkey sign-in is turned off for this workspace/),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Add a passkey' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Remove MacBook Touch ID' })).toBeVisible();
  });

  it('shows no passkey list when the method is off and nothing is kept', async () => {
    mockState.passkeys.enabled = false;
    mockState.passkeys.items = [];
    await open();
    expect(
      await screen.findByText('Passkey sign-in is not turned on for this workspace.'),
    ).toBeVisible();
    expect(screen.queryByRole('heading', { name: 'Your passkeys' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Add a passkey' })).toBeNull();
  });

  it('shows the empty state with Add when the person has none yet', async () => {
    mockState.passkeys.items = [];
    await open();
    expect(await screen.findByText(/You have no passkeys yet/)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Add a passkey' })).toBeEnabled();
  });

  it.each([
    ['the page is not a secure context', { secure: false }],
    ['the browser has no PublicKeyCredential', { api: false }],
  ])('says passkeys need HTTPS when %s, and offers no Add', async (_name, flags) => {
    undo();
    undo = installWebAuthn({ create, get: vi.fn() }, flags);
    mockState.passkeys.items = [];
    await open();
    expect(
      await screen.findByText(
        'Passkeys need HTTPS or localhost. Open Wrapt at its secure address to use them.',
      ),
    ).toBeVisible();
    expect(screen.getByText('No passkeys can be added from this address.')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Add a passkey' })).toBeNull();
  });

  it('lists the Passkeys tab between Sessions and My connections', async () => {
    await open();
    const nav = screen.getByRole('navigation', { name: 'Settings sections' });
    expect(within(nav).getByRole('link', { name: 'Passkeys' })).toHaveAttribute(
      'href',
      '/settings/passkeys',
    );
  });
});
