import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import { setMockEmailEnabled, setMockStepPolicy } from '@/mocks/onboarding';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

const server = setupServer(...handlers);
const requests: { method: string; url: string; body: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        requests.push({ method: request.method, url: request.url, body });
      });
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
  requests.length = 0;
  takeNotifications();
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

type User = ReturnType<typeof userEvent.setup>;

async function openDialog(user: User) {
  await renderShell('/admin/users', { role: 'admin', api: signed.api });
  await user.click(await screen.findByRole('button', { name: 'Invite people' }));
  return await screen.findByRole('dialog');
}

async function choose(user: User, role: string) {
  await user.click(screen.getByRole('combobox', { name: 'Role' }));
  await user.click(await screen.findByRole('option', { name: role }));
}

const created = () => requests.find((r) => r.method === 'POST' && r.url.endsWith('/admin/invites'));

describe('Invite people dialog (plan T5)', () => {
  it('opens from Invite people, with the member note, the email switch on and Cancel closing it', async () => {
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    expect(
      within(dialog).getByText('Each person gets a single-use link that expires in 24 hours.'),
    ).toBeVisible();
    expect(within(dialog).getByRole('combobox', { name: 'Role' })).toHaveTextContent('Member');
    expect(
      await within(dialog).findByText(
        'Members must use a Workspace account and connect Google and Acme after signing in.',
      ),
    ).toBeVisible();
    expect(within(dialog).getByRole('switch', { name: 'Send the invite by email' })).toBeChecked();
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it('names no provider in the member note when no provider step is required', async () => {
    setMockStepPolicy('google', 'optional');
    setMockStepPolicy('acme', 'optional');
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    expect(
      await within(dialog).findByText(
        'Members must use a Workspace account and finish the required setup steps after signing in.',
      ),
    ).toBeVisible();
  });

  it('shows the role note for each role', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    await choose(user, 'Guest');
    expect(
      await screen.findByText(
        'Guests can sign in with any Google account and are not asked to connect anything.',
      ),
    ).toBeVisible();
    await choose(user, 'Admin');
    expect(
      await screen.findByText(
        'Inviting an admin needs step-up: you will be asked to confirm your sign-in first.',
      ),
    ).toBeVisible();
  });

  it('asks for at least one address and sends nothing', async () => {
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByLabelText('Email addresses'), ' , ;');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(await within(dialog).findByText('Enter at least one email address.')).toBeVisible();
    expect(created()).toBeUndefined();
  });

  it('refuses more than 50 addresses with the count', async () => {
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    const many = Array.from({ length: 51 }, (_, i) => `p${String(i)}@wrapt.example`).join(' ');
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste(many);
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(
      await within(dialog).findByText('51 addresses is too many: invite up to 50 at a time.'),
    ).toBeVisible();
    expect(created()).toBeUndefined();
  });

  it('splits on commas, spaces, semicolons and new lines, lower-cases and de-duplicates', async () => {
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste('Ada@wrapt.example, bob@wrapt.example;\nada@wrapt.example cy@wrapt.example');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    await within(dialog).findByText('3 of 3 invited');
    expect(JSON.parse(created()?.body ?? '{}')).toEqual({
      emails: ['ada@wrapt.example', 'bob@wrapt.example', 'cy@wrapt.example'],
      role: 'member',
      send_email: true,
    });
  });

  it('sends send_email false when the switch is off', async () => {
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    await user.click(within(dialog).getByRole('switch', { name: 'Send the invite by email' }));
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    await within(dialog).findByText('1 of 1 invited');
    expect(JSON.parse(created()?.body ?? '{}')).toMatchObject({ send_email: false });
    expect(
      within(dialog).getByText(
        'Copy each link and send it yourself. Each link works once, for 24 hours.',
      ),
    ).toBeVisible();
  });

  it('shows the result: a pill per outcome, a link and Copy link per invited row, and Done closes', async () => {
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste(
      'new.person@wrapt.example tom@wrapt.example lena.brandt@wrapt.example x@other.example not-an-email',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(await within(dialog).findByText('1 of 5 invited')).toBeVisible();
    expect(
      within(dialog).getByText('The emails are on their way. Each link works once, for 24 hours.'),
    ).toBeVisible();
    for (const label of [
      'Invited',
      'Already a user',
      'Invite pending',
      'Not in a Workspace domain',
      'Invalid email',
    ]) {
      expect(within(dialog).getByText(label)).toBeVisible();
    }
    const link = within(dialog).getByText(/^https:\/\/wrapt\.example\/invite#hrn_inv_/);
    expect(within(dialog).getAllByRole('button', { name: 'Copy link' })).toHaveLength(1);
    await user.click(within(dialog).getByRole('button', { name: 'Copy link' }));
    expect(await navigator.clipboard.readText()).toBe(link.textContent);
    expect(await screen.findByText('Invite link copied')).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Done' }));
    // The result step is gone (the dialog may still be playing its exit animation in jsdom).
    await waitFor(() => {
      expect(screen.queryByText(/of \d+ invited/)).toBeNull();
    });
    // The table behind shows the new row.
    expect(await screen.findByText('new.person@wrapt.example')).toBeVisible();
  });

  it('keeps the links out of the query cache', async () => {
    const user = userEvent.setup();
    const { queryClient } = await renderShell('/admin/users', { role: 'admin', api: signed.api });
    await user.click(await screen.findByRole('button', { name: 'Invite people' }));
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    await within(dialog).findByText('1 of 1 invited');
    expect(within(dialog).getByText(/hrn_inv_/)).toBeVisible();
    const cached = [
      ...queryClient
        .getQueryCache()
        .getAll()
        .map((q) => q.state.data),
      ...queryClient
        .getMutationCache()
        .getAll()
        .map((m) => m.state.data),
    ];
    expect(JSON.stringify(cached)).not.toContain('hrn_inv_');
  });

  it('says email is not configured when the server answers email_enabled false', async () => {
    setMockEmailEnabled(false);
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(
      await within(dialog).findByText(
        'Email is not configured: copy each link and send it yourself. Each link works once, for 24 hours.',
      ),
    ).toBeVisible();
  });

  it('says the email could not be sent when an outcome has email_status failed', async () => {
    server.use(
      http.post('/api/v1/admin/invites', () =>
        HttpResponse.json({
          email_enabled: true,
          results: [
            {
              email: 'ada@wrapt.example',
              outcome: 'invited',
              link: 'https://wrapt.example/invite#hrn_inv_x',
              email_status: 'failed',
            },
          ],
        }),
      ),
    );
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(
      await within(dialog).findByText(
        'The email could not be sent: copy each link and send it yourself. Each link works once, for 24 hours.',
      ),
    ).toBeVisible();
  });

  it('shows the not-configured note instead of the switch when the invites list says so', async () => {
    server.use(
      http.get('/api/v1/admin/invites', () =>
        HttpResponse.json({ items: [], next_cursor: null, email_enabled: false }),
      ),
    );
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    expect(
      await within(dialog).findByText(
        'Email is not configured, so Wrapt cannot send invites. You get a link for each person: copy it and send it yourself.',
      ),
    ).toBeVisible();
    expect(within(dialog).queryByRole('switch')).toBeNull();
  });

  it('an admin invite answered step_up_required shows the shared prompt and keeps the form', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    await choose(user, 'Admin');
    await user.click(within(dialog).getByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
    expect(within(dialog).getByLabelText('Email addresses')).toHaveValue('ada@wrapt.example');
    // After the sign-in the same button sends it again.
    mockState.stepUpRequired = false;
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(await within(dialog).findByText('1 of 1 invited')).toBeVisible();
    expect(JSON.parse(created()?.body ?? '{}')).toMatchObject({ role: 'admin' });
  });

  it('offline: Send invites is disabled and nothing is sent', async () => {
    const user = userEvent.setup();
    const dialog = await openDialog(user);
    onlineManager.setOnline(false);
    await waitFor(() => {
      expect(within(dialog).getByRole('button', { name: 'Send invites' })).toBeDisabled();
    });
    expect(created()).toBeUndefined();
  });
});
