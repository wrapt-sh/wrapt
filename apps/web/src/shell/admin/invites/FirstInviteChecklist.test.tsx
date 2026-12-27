import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { setModuleApi } from '@/data/module-api';
import { takeNotifications } from '@/data/notify';
import { setMockFirstInvite } from '@/mocks/first-invite';
import { handlers } from '@/mocks/handlers';
import { setMockEmailEnabled } from '@/mocks/onboarding';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { mockThreads, resetMockThreads } from '@/mocks/threads';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

/*
 * The first-invite checklist in the Invite people dialog (OV5d, ADR-0125 section 7; mockup
 * `fiChecklist`): shown while the first invite is ahead, Send invites off until every required
 * item is done, the rows' links, who pays chosen in its row, and the 409 that brings it back.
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
  resetMockThreads();
  mockThreads.acceptances = [];
  signed = signInMock(0);
  setModuleApi(signed.api);
  requests.length = 0;
  takeNotifications();
  setMockFirstInvite({ phase: 'pending' });
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
  setModuleApi(undefined);
});

type User = ReturnType<typeof userEvent.setup>;

async function openDialog(user: User) {
  const shell = await renderShell('/admin/users', { role: 'admin', api: signed.api });
  await user.click(await screen.findByRole('button', { name: 'Invite people' }));
  return { dialog: await screen.findByRole('dialog'), ...shell };
}

/** The row of one checklist item. */
function row(dialog: HTMLElement, id: string) {
  const found = dialog.querySelector<HTMLElement>(`[data-item="${id}"]`);
  if (!found) throw new Error(`no row ${id}`);
  return within(found);
}

const ready = () => {
  setMockFirstInvite({
    address: true,
    signin: true,
    runners: true,
    payer: { choice: 'company_account', chosenBy: 'Maya Lind', chosenAt: '2026-12-02T10:42:00Z' },
  });
};
const sent = (method: string, suffix: string) =>
  requests.find((r) => r.method === method && r.url.endsWith(suffix));

describe('the checklist (OV5d)', () => {
  it('opens as the checklist while pending, with the mockup rows and Send invites off', async () => {
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    expect(await within(dialog).findByText('Before you invite anyone')).toBeVisible();
    expect(
      within(dialog).getByText('3 of 4 required items need attention. Mail is optional.'),
    ).toBeVisible();
    expect(within(dialog).queryByLabelText('Email addresses')).toBeNull();
    expect(within(dialog).getByRole('button', { name: 'Send invites' })).toBeDisabled();
    expect(row(dialog, 'account').getByText('Done')).toBeVisible();
    expect(
      row(dialog, 'account').getByText('You are signed in as Maya Lind (maya.lind@wrapt.example).'),
    ).toBeVisible();
    expect(row(dialog, 'address').getByText('Blocked')).toBeVisible();
    expect(row(dialog, 'address').getByText('Move Wrapt to a server first')).toBeVisible();
    expect(row(dialog, 'address').getByRole('button', { name: 'Move Wrapt' })).toBeEnabled();
    expect(
      row(dialog, 'address').getByText(
        'Wrapt answers only on this computer or your home network. Move it to a server with a public address; a free wrapt.sh name comes later.',
      ),
    ).toBeVisible();
    expect(row(dialog, 'address').queryByText(/Coming soon/)).toBeNull();
    expect(row(dialog, 'signin').getByText('Needs attention')).toBeVisible();
    expect(row(dialog, 'runners').getByText('Needs attention')).toBeVisible();
    expect(row(dialog, 'runners').getByText('shared-daemon-01')).toBeVisible();
    expect(
      row(dialog, 'runners').getByText(
        'Two runners are set up. Check what changes when a second person becomes active.',
      ),
    ).toBeVisible();
    const runnerRows = row(dialog, 'runners').getAllByRole('listitem');
    expect(runnerRows.map((li) => li.textContent)).toEqual([
      'managed-local Managed local runner: stops taking threads once a second person is active.',
      "shared-daemon-01 Shared daemon: needs your acknowledgement that every active person's threads run on it.",
    ]);
    expect(row(dialog, 'runners').queryByText('host')).toBeNull();
    expect(row(dialog, 'runners').queryByText('docker')).toBeNull();
    expect(row(dialog, 'ai').getByText('Needs attention')).toBeVisible();
    expect(row(dialog, 'mail').getByText('Done')).toBeVisible();
  });

  it('puts each status pill right after the item title, not at the card edge', async () => {
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await within(dialog).findByText('Before you invite anyone');
    const head = row(dialog, 'address').getByText('Public HTTPS address').parentElement;
    expect(head?.querySelector('.flex-1')).toBeNull();
    expect(head?.lastElementChild?.textContent).toBe('Blocked');
    expect(head?.children[head.children.length - 2]?.textContent).toBe('Public HTTPS address');
  });

  it('shows Optional for mail without a mail setup, and leaves it out of the count', async () => {
    setMockEmailEnabled(false);
    ready();
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    expect(await within(dialog).findByText(/Everything required is done\./)).toBeVisible();
    expect(row(dialog, 'mail').getByText('Optional')).toBeVisible();
    expect(within(dialog).getByRole('button', { name: 'Send invites' })).toBeEnabled();
  });

  it('does not show the checklist once the phase is done', async () => {
    setMockFirstInvite({ phase: 'done' });
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    expect(await within(dialog).findByLabelText('Email addresses')).toBeVisible();
    expect(within(dialog).queryByText('Before you invite anyone')).toBeNull();
  });

  it('continues to the form when everything required is done', async () => {
    ready();
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await within(dialog).findByText(/Everything required is done\./);
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    await user.click(await within(dialog).findByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(await within(dialog).findByText('1 of 1 invited')).toBeVisible();
  });

  it('opens Settings, Move Wrapt from the address row (ADR-0130 section 12)', async () => {
    const user = userEvent.setup();
    const { dialog, router } = await openDialog(user);
    await user.click(await row(dialog, 'address').findByRole('button', { name: 'Move Wrapt' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/settings/move');
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });

  it('opens the Admin section of a row: Sign-in, Runners and Mail', async () => {
    setMockEmailEnabled(false);
    const user = userEvent.setup();
    const { dialog, router } = await openDialog(user);
    await user.click(await row(dialog, 'signin').findByRole('button', { name: 'Open Sign-in' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/signin');
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await router.navigate({ to: '/admin/$section', params: { section: 'users' } });
    await user.click(await screen.findByRole('button', { name: 'Invite people' }));
    const again = await screen.findByRole('dialog');
    await user.click(await row(again, 'runners').findByRole('button', { name: 'Acknowledge' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/threads.runners');
    });
    await router.navigate({ to: '/admin/$section', params: { section: 'users' } });
    await user.click(await screen.findByRole('button', { name: 'Invite people' }));
    const third = await screen.findByRole('dialog');
    await user.click(await row(third, 'mail').findByRole('button', { name: 'Set up mail' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/email');
    });
  });

  it('shows the 409 refusal as the checklist again', async () => {
    // The checklist read says done, but the server still gates the first invite.
    setMockFirstInvite({ phase: 'done' });
    server.use(
      http.post('/api/v1/admin/invites', () =>
        HttpResponse.json(
          {
            type: 'about:blank',
            title: 'Finish the first-invite checklist first',
            status: 409,
            code: 'first_invite_checklist_incomplete',
            items: [],
          },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await within(dialog).findByLabelText('Email addresses'));
    await user.paste('ada@wrapt.example');
    // The server's phase is pending by the time of the refusal.
    setMockFirstInvite({ phase: 'pending' });
    await user.click(within(dialog).getByRole('button', { name: 'Send invites' }));
    expect(await within(dialog).findByText('Before you invite anyone')).toBeVisible();
  });
});

describe('who pays in its row (OV5d)', () => {
  it('lists the three options: bring-your-own is disabled as Coming later', async () => {
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Choose' }));
    const byo = await within(dialog).findByRole('radio', { name: /Everyone brings their own/ });
    expect(byo).toBeDisabled();
    expect(within(byo.closest('label') as HTMLElement).getByText('Coming later')).toBeVisible();
    expect(
      within(dialog).getByRole('radiogroup', { name: 'Who pays for AI accounts' }),
    ).toBeVisible();
    expect(within(dialog).getByRole('radio', { name: /Company account/ })).toBeEnabled();
    expect(
      within(dialog).getByText(
        'Your own personal AI seats stay personal; they are never pooled unless you choose to pool them.',
      ),
    ).toBeVisible();
    expect(within(dialog).getByRole('button', { name: 'Save choice' })).toBeDisabled();
  });

  it('disables Company account with its reason while no organization seat exists', async () => {
    setMockFirstInvite({ companySeat: false });
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Choose' }));
    const company = await within(dialog).findByRole('radio', { name: /Company account/ });
    expect(company).toBeDisabled();
    expect(company).toHaveAccessibleDescription(/Add an organization seat to the pool first/);
  });

  it('saves the company account without an acceptance', async () => {
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Choose' }));
    await user.click(await within(dialog).findByRole('radio', { name: /Company account/ }));
    await user.click(within(dialog).getByRole('button', { name: 'Save choice' }));
    expect(
      await row(dialog, 'ai').findByText('Company account, chosen by Maya Lind.'),
    ).toBeVisible();
    expect(JSON.parse(sent('PATCH', '/admin/ai-payer')?.body ?? '{}')).toEqual({
      choice: 'company_account',
    });
    expect(row(dialog, 'ai').getByText('Done')).toBeVisible();
  });

  it('needs the acceptance for pooled seats and sends it with the choice', async () => {
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Choose' }));
    await user.click(await within(dialog).findByRole('radio', { name: /Pooled seats/ }));
    expect(within(dialog).getByRole('button', { name: 'Save choice' })).toBeDisabled();
    expect(
      within(dialog).getByText('Your acceptance is recorded with your name and the date.'),
    ).toBeVisible();
    await user.click(
      within(dialog).getByText(
        "I accept that pooled accounts are shared by everyone on this Wrapt, under each provider's terms.",
      ),
    );
    await user.click(within(dialog).getByRole('button', { name: 'Save choice' }));
    expect(await row(dialog, 'ai').findByText('Pooled seats, chosen by Maya Lind.')).toBeVisible();
    expect(JSON.parse(sent('PATCH', '/admin/ai-payer')?.body ?? '{}')).toEqual({
      choice: 'pooled_seats',
      acceptance: {
        note: "I accept that pooled accounts are shared by everyone on this Wrapt, under each provider's terms.",
        reference: 'first-invite checklist',
      },
    });
  });

  it('puts the acceptance right after Pooled seats, before bring-your-own', async () => {
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Choose' }));
    const pooled = await within(dialog).findByRole('radio', { name: /Pooled seats/ });
    await user.click(pooled);
    expect(pooled).toBeChecked();
    const group = within(dialog).getByRole('radiogroup', { name: 'Who pays for AI accounts' });
    const box = within(group).getByRole('checkbox');
    const byo = within(group).getByRole('radio', { name: /Everyone brings their own/ });
    const before = (a: Node, b: Node) =>
      Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
    expect(before(pooled, box)).toBe(true);
    expect(before(box, byo)).toBe(true);
  });

  it('does not ask for a new tick after pooled -> company, as the server reuses the acceptance', async () => {
    // The real shape: the payer view joins the acceptance through the current choice, so it is
    // null while the choice is the company account, but the acceptance list still holds it.
    setMockFirstInvite({
      payer: {
        choice: 'company_account',
        chosenBy: 'Daniel Park',
        chosenAt: '2026-12-02T10:42:00Z',
      },
      acceptance: {
        id: '0192f3a0-0000-7000-8000-0000000000c2',
        accepted_by: signed.userId,
        accepted_at: '2026-12-01T12:00:00Z',
        note: 'Accepted',
        reference: 'first-invite checklist',
      },
    });
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Change' }));
    await user.click(await within(dialog).findByRole('radio', { name: /Pooled seats/ }));
    expect(
      await within(dialog).findByText(
        /Already recorded: Maya Lind, 1 Dec 2026, .*Switching back reuses it\./,
      ),
    ).toBeVisible();
    expect(
      within(dialog).queryByText('Your acceptance is recorded with your name and the date.'),
    ).toBeNull();
    const save = within(dialog).getByRole('button', { name: 'Save choice' });
    expect(save).toBeEnabled();
    await user.click(save);
    expect(await row(dialog, 'ai').findByText('Pooled seats, chosen by Maya Lind.')).toBeVisible();
    expect(JSON.parse(sent('PATCH', '/admin/ai-payer')?.body ?? '{}')).toEqual({
      choice: 'pooled_seats',
    });
  });

  it('leaves the name out of the recorded line when who accepted cannot be resolved', async () => {
    setMockFirstInvite({
      payer: { choice: 'company_account', chosenBy: 'Maya Lind', chosenAt: '2026-12-02T10:42:00Z' },
      acceptance: {
        id: '0192f3a0-0000-7000-8000-0000000000c2',
        accepted_by: '0192f3a0-0000-7000-8000-00000000dead',
        accepted_at: '2026-12-01T12:00:00Z',
        note: 'Accepted',
        reference: 'first-invite checklist',
      },
    });
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Change' }));
    await user.click(await within(dialog).findByRole('radio', { name: /Pooled seats/ }));
    const line = await within(dialog).findByText(/^Already recorded: /);
    expect(line.textContent).toMatch(
      /^Already recorded: 1 Dec 2026, .*Switching back reuses it\.$/,
    );
    expect(dialog.textContent).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}-/);
  });

  it('shows the step-up prompt when recording the first acceptance needs a recent sign-in', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await user.click(await row(dialog, 'ai').findByRole('button', { name: 'Choose' }));
    await user.click(await within(dialog).findByRole('radio', { name: /Pooled seats/ }));
    await user.click(
      within(dialog).getByText(
        "I accept that pooled accounts are shared by everyone on this Wrapt, under each provider's terms.",
      ),
    );
    await user.click(within(dialog).getByRole('button', { name: 'Save choice' }));
    expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
  });

  it('shows no raw ids anywhere in the checklist', async () => {
    ready();
    const user = userEvent.setup();
    const { dialog } = await openDialog(user);
    await within(dialog).findByText(/Everything required is done\./);
    expect(dialog.textContent).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}-/);
  });
});
