import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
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

async function rowOf(name: RegExp) {
  const table = await screen.findByRole('table', { name: 'Users' });
  return await waitFor(() => within(table).getByRole('row', { name }));
}

describe('Admin › Users › onboarding (ADR-0109, plan T5)', () => {
  it('shows the Invite people action and the count line', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    expect(await screen.findByRole('button', { name: 'Invite people' })).toBeVisible();
    expect(await screen.findByText(/people · 2 invites open/)).toBeVisible();
  });

  it('shows an open invite as a row with the address, a Member tag and "expires in N hours"', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const lena = await rowOf(/Lena Brandt/);
    expect(within(lena).getByText('lena.brandt@wrapt.example')).toBeVisible();
    expect(within(lena).getByText('Member')).toBeVisible();
    expect(within(lena).getByText('Not signed in yet')).toBeVisible();
    expect(within(lena).getByText('Invited')).toBeVisible();
    expect(within(lena).getByText(/expires in \d+ hours/)).toBeVisible();
    expect(within(lena).queryByRole('combobox')).toBeNull();
  });

  it('shows an expired invite as "Link expired"', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const omar = await rowOf(/Omar Said/);
    expect(within(omar).getByText('Link expired')).toBeVisible();
  });

  it('shows Done, the onboarding step, guests, and Needs attention for a completed person (SHL-FR-121)', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    expect(within(await rowOf(/Tom Becker/)).getByText('Done')).toBeVisible();
    expect(within(await rowOf(/Priya Rao/)).getByText('Onboarding: step 1 of 2')).toBeVisible();
    expect(within(await rowOf(/Gwen Hart/)).getByText('Not required for guests')).toBeVisible();
    const ines = await rowOf(/Ines Moreau/);
    expect(within(ines).getByText('Needs attention')).toBeVisible();
    expect(within(ines).getByText('A required connection needs reconnect')).toBeVisible();
  });

  it('gives a person only Create reset link, a pending invite two and an expired one only Copy new link', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const priya = await rowOf(/Priya Rao/);
    expect(
      within(priya)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Create reset link']);
    const lena = await rowOf(/Lena Brandt/);
    expect(
      within(lena)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Copy new link', 'Revoke']);
    const omar = await rowOf(/Omar Said/);
    expect(
      within(omar)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['Copy new link']);
    const table = screen.getByRole('table', { name: 'Users' });
    for (const text of ['Skip', 'Waive', 'waived']) {
      expect(within(table).queryByText(new RegExp(text, 'i'))).toBeNull();
    }
  });

  it('Copy new link resends, copies the new link, toasts, and reads the lists again', async () => {
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const lena = await rowOf(/Lena Brandt/);
    await user.click(within(lena).getByRole('button', { name: 'Copy new link' }));
    expect(await screen.findByText('New link copied. The old link no longer works')).toBeVisible();
    expect(await navigator.clipboard.readText()).toMatch(
      /^https:\/\/wrapt\.example\/invite#hrn_inv_/,
    );
    const resend = requests.find((r) => r.url.includes(':resend'));
    expect(resend?.method).toBe('POST');
    expect(JSON.parse(resend?.body ?? '{}')).toEqual({ send_email: false });
    await waitFor(() => {
      expect(
        requests.filter(
          (r) =>
            r.method === 'GET' &&
            r.url.includes('/admin/invites') &&
            new URL(r.url).searchParams.get('state') === 'pending',
        ),
      ).toHaveLength(2);
    });
  });

  it('Revoke revokes the invite, toasts with the address and drops the row', async () => {
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const lena = await rowOf(/Lena Brandt/);
    await user.click(within(lena).getByRole('button', { name: 'Revoke' }));
    expect(await screen.findByText('Invite for lena.brandt@wrapt.example revoked')).toBeVisible();
    expect(requests.some((r) => r.method === 'POST' && r.url.includes(':revoke'))).toBe(true);
    await waitFor(() => {
      expect(screen.queryByRole('row', { name: /Lena Brandt/ })).toBeNull();
    });
  });

  it('an expired invite can get a new link, which makes it pending again', async () => {
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const omar = await rowOf(/Omar Said/);
    await user.click(within(omar).getByRole('button', { name: 'Copy new link' }));
    await waitFor(() => {
      const row = screen.getByRole('row', { name: /Omar Said/ });
      expect(within(row).getByText('Invited')).toBeVisible();
    });
  });

  it('step_up_required on a new link shows the shared prompt and no toast', async () => {
    const [first] = mockState.onboarding.invites;
    if (!first) throw new Error('no invite');
    first.role = 'admin';
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const lena = await rowOf(/Lena Brandt/);
    await user.click(within(lena).getByRole('button', { name: 'Copy new link' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(takeNotifications()).toEqual([]);
  });

  it('a failed revoke says why in a toast', async () => {
    server.use(
      http.post(
        '/api/v1/admin/invites/:id\\:revoke',
        () => new HttpResponse(null, { status: 403 }),
      ),
    );
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const lena = await rowOf(/Lena Brandt/);
    await user.click(within(lena).getByRole('button', { name: 'Revoke' }));
    expect(await screen.findByText("You can't revoke the invite.")).toBeVisible();
  });

  it('keeps no link in the query cache', async () => {
    const user = userEvent.setup();
    const { queryClient } = await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const lena = await rowOf(/Lena Brandt/);
    await user.click(within(lena).getByRole('button', { name: 'Copy new link' }));
    await screen.findByText('New link copied. The old link no longer works');
    const cached = queryClient
      .getQueryCache()
      .getAll()
      .map((q) => q.state.data);
    expect(JSON.stringify(cached)).not.toContain('hrn_inv_');
  });

  it('shows an open invite that lies beyond the first page of the list', async () => {
    // 101 newer pending invites push the seeded ones (the oldest) to the second page of 100.
    const newer = Date.now() + 60_000;
    for (let n = 0; n < 101; n += 1) {
      mockState.onboarding.invites.push({
        id: `0192f3a0-0000-7000-8000-${(0xf000 + n).toString(16).padStart(12, '0')}`,
        token: `hrn_inv_bulk${String(n)}`,
        email: `bulk${String(n)}@wrapt.example`,
        role: 'member',
        state: 'pending',
        revoke_reason: null,
        created_at: new Date(newer + n * 1000).toISOString(),
        expires_at: new Date(newer + 86_400_000).toISOString(),
        redeemed_at: null,
        revoked_at: null,
        invited_by: { id: 'u-maya', name: 'Maya Lind' },
        redeemed_user: null,
        delivery: 'link',
      });
    }
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    expect(within(await rowOf(/Lena Brandt/)).getByText('Invited')).toBeVisible();
    expect(within(await rowOf(/Omar Said/)).getByText('Link expired')).toBeVisible();
    const lists = requests.filter((r) => r.method === 'GET' && r.url.includes('/admin/invites'));
    expect(lists.map((r) => new URL(r.url).searchParams.get('state')).sort()).toEqual([
      'expired',
      'pending',
      'pending',
    ]);
    expect(lists.some((r) => new URL(r.url).searchParams.has('cursor'))).toBe(true);
  });

  it('offline: Invite people and the invite actions are disabled', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const lena = await rowOf(/Lena Brandt/);
    onlineManager.setOnline(false);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Invite people' })).toBeDisabled();
    });
    for (const button of within(lena).getAllByRole('button')) expect(button).toBeDisabled();
  });
});
