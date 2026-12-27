import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createFakeLocation } from '@/boot/location';
import { runAxe } from '@/test/axe';
import { fakeAssertion, installWebAuthn, notAllowed } from '@/shell/account/passkeys/fake-webauthn';
import { fakePublicApi, type FakeRoutes } from './fixtures';
import { localPath, PasskeyConfirmPage } from './PasskeyConfirmPage';

const START = 'POST /auth/passkey/step-up/start';
const FINISH = 'POST /auth/passkey/step-up/finish';
const started = { data: { challenge_id: 'c-2', options: { publicKey: { challenge: 'BAUG' } } } };
const CLI = '/auth/cli/authorize?port=4000';
const CLI_QUERY = `?return=${encodeURIComponent(CLI)}`;

const get = vi.fn<() => Promise<Credential | null>>();
let undo: () => void = () => undefined;
afterEach(() => {
  undo();
  get.mockReset();
});

function setup(search: string, routes: FakeRoutes) {
  undo = installWebAuthn({ create: vi.fn(), get });
  get.mockResolvedValue(fakeAssertion());
  const { api, calls } = fakePublicApi(routes);
  const location = createFakeLocation(`/login/confirm${search}`);
  const view = render(<PasskeyConfirmPage api={api} location={location} />);
  return { calls, location, ...view };
}

describe('localPath', () => {
  it.each([
    ['/inbox?x=1', '/inbox?x=1'],
    ['/', '/'],
    ['//evil.example', '/'],
    ['/\\evil.example', '/'],
    ['https://evil.example', '/'],
    ['inbox', '/'],
    ['', '/'],
  ])('reads %s as %s', (input, expected) => {
    expect(localPath(input)).toBe(expected);
  });
});

describe('/login/confirm (OS6h, plan P16)', () => {
  it('asks to confirm with a passkey and offers another way, return kept', () => {
    setup(CLI_QUERY, {});
    expect(screen.getByRole('heading', { name: 'Confirm it is you' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Use a passkey' })).toBeEnabled();
    expect(screen.getByRole('link', { name: 'Use another way' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&method=other&return=${encodeURIComponent(CLI)}`,
    );
  });

  it('runs start, get and finish, then follows the redirect (the CLI route carries on)', async () => {
    const { calls, location } = setup(CLI_QUERY, {
      [START]: started,
      [FINISH]: { data: { redirect: CLI } },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Use a passkey' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: CLI }]);
    });
    expect(calls.map((c) => c.key)).toEqual([START, FINISH]);
    expect(calls[1]?.body).toMatchObject({
      challenge_id: 'c-2',
      return: CLI,
      credential: { rawId: 'BAUG' },
    });
  });

  it('goes to the home page when the server names a path off this origin', async () => {
    const { location } = setup(CLI_QUERY, {
      [START]: started,
      [FINISH]: { data: { redirect: '//evil.example/x' } },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Use a passkey' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/' }]);
    });
  });

  it('ignores a return that is not a same-origin path', async () => {
    const { calls } = setup('?return=https%3A%2F%2Fevil.example', {
      [START]: started,
      [FINISH]: { data: { redirect: '/' } },
    });
    expect(screen.getByRole('link', { name: 'Use another way' })).toHaveAttribute(
      'href',
      '/auth/login?step_up=1&method=other&return=%2F',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Use a passkey' }));
    await waitFor(() => {
      expect(calls).toHaveLength(2);
    });
    expect(calls[1]?.body).not.toHaveProperty('return');
  });

  it('shows the waiting state with the button off while the device prompt is open', async () => {
    setup(CLI_QUERY, { [START]: started });
    get.mockReturnValue(new Promise(() => undefined));
    await userEvent.click(screen.getByRole('button', { name: 'Use a passkey' }));
    expect(await screen.findByText('Waiting for your device...')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Use a passkey' })).toBeDisabled();
  });

  it('shows the failure, offers Try again and another way, and can succeed on the retry', async () => {
    const { location } = setup(CLI_QUERY, {
      [START]: started,
      [FINISH]: { data: { redirect: '/inbox' } },
    });
    get.mockRejectedValueOnce(notAllowed());
    await userEvent.click(screen.getByRole('button', { name: 'Use a passkey' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'That passkey did not work. Try again or use another way.',
    );
    expect(screen.getByRole('link', { name: 'Use another way' })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([{ kind: 'assign', url: '/inbox' }]);
    });
  });

  it('fails without a passkey on record (409 no_passkey) and points at the other way', async () => {
    const { location } = setup(CLI_QUERY, {
      [START]: { status: 409, body: { error: 'no_passkey' } },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Use a passkey' }));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(location.navigations).toEqual([]);
    expect(screen.getByRole('link', { name: 'Use another way' })).toBeVisible();
  });

  it('has no axe violations', async () => {
    const { container } = setup(CLI_QUERY, {});
    expect(await runAxe(container)).toEqual([]);
  });
});
