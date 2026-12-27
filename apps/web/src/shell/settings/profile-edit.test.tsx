import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { createFakeLocation, setAppLocation } from '@/boot/location';
import { setDataLayer } from '@/data/current';
import { MOCK_AUTH_KEY } from '@/mocks/auth';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { endMockSession, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

/**
 * Local profile edit (plan D5, D6): while Wrapt has no account, the local owner edits their own
 * name and time zone in Settings > Profile and saves them with `PATCH /api/v1/me`. Anyone else
 * sees the read-only list.
 */

const server = setupServer(...handlers);
const requests: { method: string; url: string; body: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        requests.push({ method: request.method, url: new URL(request.url).pathname, body });
      });
  });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
beforeEach(() => {
  sessionStorage.clear();
  localStorage.setItem(MOCK_AUTH_KEY, 'local-owner');
  resetMockState();
  signed = signInMock(0);
  requests.length = 0;
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  localStorage.removeItem(MOCK_AUTH_KEY);
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
  setAppLocation(undefined);
});

const ME = '/api/v1/me';
const patches = () => requests.filter((r) => r.method === 'PATCH' && r.url === ME);

async function open(role: 'admin' | 'member' = 'admin') {
  const location = createFakeLocation('/settings/profile');
  setAppLocation(location);
  await renderShell('/settings/profile', { role, api: signed.api });
  const profile = await screen.findByRole('region', { name: 'Profile' });
  return { location, profile };
}

async function pickZone(user: ReturnType<typeof userEvent.setup>, zone: string) {
  await user.click(screen.getByRole('combobox', { name: 'Time zone' }));
  await user.click(await screen.findByRole('option', { name: zone }));
}

const refuse = (pointer: string, code: string) =>
  http.patch(ME, () =>
    HttpResponse.json(
      {
        type: 'https://wrapt.example/problems/validation_failed',
        title: 'Invalid profile',
        status: 422,
        code: 'validation_failed',
        errors: [{ pointer, code }],
      },
      { status: 422, headers: { 'Content-Type': 'application/problem+json' } },
    ),
  );

describe('Settings > Profile: the local owner edits name and time zone', () => {
  it('W1 shows the saved name and time zone in fields and Save is disabled', async () => {
    const { profile } = await open();
    expect(await within(profile).findByLabelText('Name')).toHaveValue('Maya Lind');
    expect(within(profile).getByRole('combobox', { name: 'Time zone' })).toHaveTextContent(
      'Europe/Berlin',
    );
    expect(within(profile).getByRole('button', { name: 'Save' })).toBeDisabled();
    expect(within(profile).getByText('@maya')).toBeVisible();
    expect(within(profile).getByText('maya@wrapt.example')).toBeVisible();
  });

  it('W2 saves exactly the changed members, then reloads once; W2b a fresh read has them', async () => {
    const user = userEvent.setup();
    const { location, profile } = await open();
    const name = await within(profile).findByLabelText('Name');
    await user.clear(name);
    await user.type(name, 'Maya L.');
    await pickZone(user, 'Asia/Tokyo');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(location.navigations.map((n) => n.kind)).toEqual(['reload']);
    });
    expect(patches()).toHaveLength(1);
    expect(JSON.parse(patches()[0]?.body ?? '{}')).toEqual({
      display_name: 'Maya L.',
      timezone: 'Asia/Tokyo',
    });
    const me = await signed.api.request<{ user: { display_name: string; timezone: string } }>(
      'GET',
      ME,
    );
    expect(me.data?.user).toMatchObject({ display_name: 'Maya L.', timezone: 'Asia/Tokyo' });
    const boot = await signed.api.getBootstrap();
    expect(boot.user).toMatchObject({ display_name: 'Maya L.', timezone: 'Asia/Tokyo' });
  });

  it('W2 sends only the member that changed', async () => {
    const user = userEvent.setup();
    const { profile } = await open();
    const name = await within(profile).findByLabelText('Name');
    await user.clear(name);
    await user.type(name, 'Maya Q');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    expect(JSON.parse(patches()[0]?.body ?? '{}')).toEqual({ display_name: 'Maya Q' });
  });

  it('W3 an empty name is refused before any request', async () => {
    const user = userEvent.setup();
    const { location, profile } = await open();
    const name = await within(profile).findByLabelText('Name');
    await user.clear(name);
    await user.type(name, '   ');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    expect(await within(profile).findByText('Enter a name of up to 100 characters.')).toBeVisible();
    expect(patches()).toHaveLength(0);
    expect(location.navigations).toEqual([]);
  });

  it('W3 a 422 on the name shows its message and does not reload', async () => {
    server.use(refuse('/display_name', 'invalid_name'));
    const user = userEvent.setup();
    const { location, profile } = await open();
    const name = await within(profile).findByLabelText('Name');
    await user.type(name, 'x');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    expect(await within(profile).findByText('Enter a name of up to 100 characters.')).toBeVisible();
    expect(location.navigations).toEqual([]);
  });

  it('W3 a 422 on the time zone shows its message and does not reload', async () => {
    server.use(refuse('/timezone', 'invalid_timezone'));
    const user = userEvent.setup();
    const { location, profile } = await open();
    await within(profile).findByLabelText('Name');
    await pickZone(user, 'Asia/Tokyo');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    expect(await within(profile).findByText('Choose a time zone from the list.')).toBeVisible();
    expect(location.navigations).toEqual([]);
  });

  it('W3 another failure shows a general message', async () => {
    server.use(http.patch(ME, () => new HttpResponse(null, { status: 500 })));
    const user = userEvent.setup();
    const { location, profile } = await open();
    await user.type(await within(profile).findByLabelText('Name'), 'x');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    expect(
      await within(profile).findByText("Couldn't save your profile. Try again."),
    ).toBeVisible();
    expect(location.navigations).toEqual([]);
  });

  it('W4 a 409 profile_managed brings the read-only list back', async () => {
    server.use(
      http.patch(ME, () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/conflict',
            title: 'Managed',
            status: 409,
            code: 'conflict',
            reason: 'profile_managed',
          },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    const { profile } = await open();
    await user.type(await within(profile).findByLabelText('Name'), 'x');
    // Local mode ended meanwhile: the instance view is read again after the refusal.
    localStorage.setItem(MOCK_AUTH_KEY, 'all');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(screen.queryByRole('textbox')).toBeNull();
    });
    expect(within(profile).getByText('Maya Lind')).toBeVisible();
  });
});

describe('Settings > Profile: leaving while the save is in flight', () => {
  it('still reloads once when the answer arrives after the person left the page', async () => {
    let release: () => void = () => undefined;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.patch(ME, async ({ request }) => {
        await held;
        const body = (await request.json()) as { display_name?: string };
        return HttpResponse.json({
          user: { ...MOCK_USERS[0]?.user, display_name: body.display_name },
          role: 'admin',
          data_classes: [],
          onboarding: { state: 'done' },
        });
      }),
    );
    const user = userEvent.setup();
    const { location, profile } = await open();
    await user.type(await within(profile).findByLabelText('Name'), 'x');
    await user.click(within(profile).getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(patches()).toHaveLength(1);
    });
    await user.click(screen.getByRole('link', { name: 'Appearance' }));
    await screen.findByRole('region', { name: 'Appearance' });
    release();
    await waitFor(() => {
      expect(location.navigations.map((n) => n.kind)).toEqual(['reload']);
    });
  });
});

describe('Settings > Profile: everyone else stays read only', () => {
  it('W5 a member sees no fields and sends no PATCH', async () => {
    const { profile } = await open('member');
    expect(await within(profile).findByText('Maya Lind')).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(screen.queryByRole('combobox')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
    expect(patches()).toHaveLength(0);
  });

  it('W5 an admin outside local mode sees no fields and sends no PATCH', async () => {
    localStorage.setItem(MOCK_AUTH_KEY, 'all');
    const { profile } = await open('admin');
    expect(await within(profile).findByText('Maya Lind')).toBeVisible();
    expect(within(profile).getByText(/Google Workspace/)).toBeVisible();
    expect(screen.queryByRole('textbox')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
    expect(patches()).toHaveLength(0);
  });
});
