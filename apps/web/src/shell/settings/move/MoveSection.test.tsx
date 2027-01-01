import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { createFakeLocation, setAppLocation } from '@/boot/location';
import { setDataLayer } from '@/data/current';
import { MOCK_AUTH_KEY } from '@/mocks/auth';
import { handlers } from '@/mocks/handlers';
import { MOCK_MOVE_KEY, resetMockMove } from '@/mocks/move';
import { endMockSession, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { moveStore } from '@/shell/system/move-store';

/**
 * Settings > Move Wrapt (OV4f, ADR-0125): each state of the page against the move mock
 * (`src/mocks/move.ts`), with the writes it sends. The scenario is the storage key
 * `wrapt.mock.move`.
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
  localStorage.clear();
  resetMockState();
  resetMockMove();
  signed = signInMock(0);
  requests.length = 0;
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  moveStore.getState().setMove({ state: 'normal' });
  setAppLocation(undefined);
  vi.restoreAllMocks();
  setDataLayer(undefined);
  localStorage.clear();
  resetMockMove();
});

const BASE = '/api/v1/admin/move';
const writes = () => requests.filter((r) => r.method !== 'GET');
const writeUrls = () => writes().map((r) => r.url);
const lastBody = () => JSON.parse(writes().at(-1)?.body ?? '{}') as Record<string, unknown>;
const TARGET = 'https://wrapt.northwind.example';

async function open(scenario: string, role: 'admin' | 'member' = 'admin') {
  localStorage.setItem(MOCK_MOVE_KEY, scenario);
  resetMockMove();
  const view = await renderShell('/settings/move', { role, api: signed.api });
  await screen.findByRole('heading', { level: 2, name: 'Move Wrapt' });
  return view;
}

/** The first state is "Where should Wrapt go?": the setup-link form is behind its last card. */
async function openPaste(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole('radio', { name: 'A server you already set up' }));
  await user.click(screen.getByRole('button', { name: 'Continue' }));
  await screen.findByLabelText('Setup link from the server');
}

const problemJson = (status: number, code: string, extra: object = {}) =>
  HttpResponse.json(
    { type: `https://wrapt.example/problems/${code}`, title: code, status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

describe('Move Wrapt: who sees it', () => {
  it('tells a member that only an administrator can move Wrapt, and asks the server nothing', async () => {
    await open('connect', 'member');
    expect(screen.getByText('Only an administrator can move Wrapt.')).toBeVisible();
    expect(requests.filter((r) => r.url.startsWith(BASE))).toEqual([]);
  });

  it('is listed in the settings menu after My connections', async () => {
    await open('connect');
    const nav = screen.getByRole('navigation', { name: 'Settings sections' });
    const labels = within(nav)
      .getAllByRole('link')
      .map((a) => a.textContent);
    expect(labels.indexOf('Move Wrapt')).toBe(labels.indexOf('My connections') + 1);
  });
});

describe('Move Wrapt: local mode and connecting', () => {
  it('in local mode asks for an account first, with the create-account card', async () => {
    localStorage.setItem(MOCK_AUTH_KEY, 'local-owner');
    await open('connect');
    expect(await screen.findByText(/Create your account first/)).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Create your account' })).toBeVisible();
    expect(screen.queryByLabelText('Setup link from the server')).toBeNull();
  });

  it('connects with a setup link and shows the checks of the draft', async () => {
    const user = userEvent.setup();
    await open('connect');
    await openPaste(user);
    const connect = screen.getByRole('button', { name: 'Connect' });
    expect(connect).toBeDisabled();
    await user.type(
      screen.getByLabelText('Setup link from the server'),
      `${TARGET}/setup#token=wsetup_example`,
    );
    await user.click(connect);
    expect(await screen.findByText('Sign-in at the new address')).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}/target:connect`]);
    expect(lastBody()).toEqual({ setup_link: `${TARGET}/setup#token=wsetup_example` });
    expect(screen.getByText('Ready to receive')).toBeVisible();
    expect(screen.getByText('Wrapt 1.4.0 on the server · 1.4.0 here')).toBeVisible();
  });

  it.each([
    ['target_not_fresh', /That server is not new/],
    ['target_older', /runs an older Wrapt/],
    ['source_older', /Update this Wrapt and connect again/],
    ['target_unreachable', /could not reach the server/],
    ['bad_mac', /did not prove who it is/],
    ['bad_proof', /did not accept the proof of the setup link/],
  ])('shows the refusal %s as a sentence and stays on the form', async (reason, sentence) => {
    const user = userEvent.setup();
    await open('connect');
    await openPaste(user);
    await user.type(
      screen.getByLabelText('Setup link from the server'),
      `${TARGET}/setup#token=${reason}`,
    );
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(sentence);
    expect(screen.getByLabelText('Setup link from the server')).toBeVisible();
  });

  it('names the plugin that keeps Wrapt from moving, as the server says it', async () => {
    const user = userEvent.setup();
    const detail =
      'Counters is being installed, updated or deleted. Wait until that is done, then move.';
    server.use(
      http.post('/api/v1/admin/move/target\\:connect', () =>
        problemJson(409, 'conflict', { reason: 'plugins', detail }),
      ),
    );
    await open('connect');
    await openPaste(user);
    await user.type(screen.getByLabelText('Setup link from the server'), `${TARGET}/setup#token=x`);
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(detail);
  });

  it('says a malformed link is not valid (422)', async () => {
    const user = userEvent.setup();
    await open('connect');
    await openPaste(user);
    await user.type(screen.getByLabelText('Setup link from the server'), 'not a link');
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('That setup link is not valid');
  });

  it('asks for a recent sign-in when the server wants one (step-up), not an error sentence', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/admin/move/target\\:connect', () => problemJson(403, 'step_up_required')),
    );
    await open('connect');
    await openPaste(user);
    await user.type(screen.getByLabelText('Setup link from the server'), `${TARGET}/setup#token=x`);
    await user.click(screen.getByRole('button', { name: 'Connect' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(screen.getByRole('link', { name: 'Sign in again' })).toBeVisible();
  });
});

describe('Move Wrapt: the checks', () => {
  it('blocked: lists who has no way in, disables Move now and says why', async () => {
    await open('checks-blocked');
    const row = (await screen.findByText('Bruno Lind')).closest('tr');
    expect(row).not.toBeNull();
    expect(within(row as HTMLElement).getByText('No way in')).toBeVisible();
    expect(screen.getByText('Google, tested')).toBeVisible();
    expect(screen.getByText('Password keeps working')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Move now' })).toBeDisabled();
    expect(screen.getByText('Resolve 1 sign-in check and 1 thread first')).toBeVisible();
    expect(screen.getByText(/About 9 minutes of downtime/)).toBeVisible();
    expect(screen.getByText('Database 1.2 GB · Files 8.4 GB')).toBeVisible();
    expect(screen.getByText('3 running threads will be suspended')).toBeVisible();
    expect(screen.getByText('ClickHouse analytics')).toBeVisible();
  });

  it('says when nobody can check whether the copy fits', async () => {
    await open('checks-s3');
    const text = /Wrapt cannot see how much room is left in a file storage such as S3/;
    expect(await screen.findByText(text)).toBeVisible();
    expect(screen.getByText(/its database. It needs about 1.2 GB there as well/)).toBeVisible();
  });

  it('Deactivate asks first, then deactivates the person', async () => {
    const user = userEvent.setup();
    await open('checks-blocked');
    await user.click(await screen.findByRole('button', { name: 'Deactivate Bruno Lind' }));
    expect(screen.getByText('Deactivate Bruno Lind? They can no longer sign in.')).toBeVisible();
    expect(writes()).toEqual([]);
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(writes()).toEqual([]);
    await user.click(screen.getByRole('button', { name: 'Deactivate Bruno Lind' }));
    await user.click(screen.getByRole('button', { name: 'Deactivate' }));
    await waitFor(() => {
      expect(screen.queryByText('Bruno Lind')).toBeNull();
    });
    expect(writeUrls()).toEqual([`${BASE}/people/0198a1c4-0000-7000-8000-0000000000bb:deactivate`]);
  });

  it('End and Leave suspended record the decision of a thread', async () => {
    const user = userEvent.setup();
    await open('checks-blocked');
    const group = await screen.findByRole('group', {
      name: 'What happens to Northwind pilot: weekly digest draft',
    });
    await user.click(within(group).getByRole('button', { name: 'Leave suspended here' }));
    await waitFor(() => {
      expect(within(group).getByRole('button', { name: 'Leave suspended here' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
    expect(writeUrls()).toEqual([`${BASE}/threads/TH-2:decide`]);
    expect(lastBody()).toEqual({ decision: 'leave_suspended' });
    await user.click(within(group).getByRole('button', { name: 'End' }));
    await waitFor(() => {
      expect(lastBody()).toEqual({ decision: 'end' });
    });
  });

  it('Test at the new address starts the provider test and opens the address it returns', async () => {
    const user = userEvent.setup();
    const opened = vi.spyOn(window, 'open').mockReturnValue({} as Window);
    await open('checks-blocked');
    await user.click(
      await screen.findByRole('button', { name: 'Test Northwind SSO at the new address' }),
    );
    await waitFor(() => {
      expect(opened).toHaveBeenCalledWith(
        'https://sso.northwind.example/authorize?state=mock-Northwind SSO',
        '_blank',
      );
    });
    expect(writeUrls()).toEqual([`${BASE}/providers/0198a1c4-0000-7000-8000-0000000000e2:test`]);
    expect(await screen.findByText(/Finish the sign-in in the tab that opened/)).toBeVisible();
  });

  it('offers a link when the browser blocks the new tab', async () => {
    const user = userEvent.setup();
    vi.spyOn(window, 'open').mockReturnValue(null);
    await open('checks-blocked');
    await user.click(
      await screen.findByRole('button', { name: 'Test Northwind SSO at the new address' }),
    );
    expect(await screen.findByRole('link', { name: 'Open the provider sign-in' })).toHaveAttribute(
      'href',
      'https://sso.northwind.example/authorize?state=mock-Northwind SSO',
    );
  });

  it('clear: Move now is enabled and starts the move', async () => {
    const user = userEvent.setup();
    await open('checks-clear');
    const start = await screen.findByRole('button', { name: 'Move now' });
    expect(start).toBeEnabled();
    expect(screen.queryByText(/^Resolve /)).toBeNull();
    await user.click(start);
    expect(await screen.findByRole('heading', { name: `Moving to ${TARGET}` })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}:start`]);
  });

  it('resolving the last check enables Move now', async () => {
    const user = userEvent.setup();
    await open('checks-blocked');
    await user.click(await screen.findByRole('button', { name: 'Deactivate Bruno Lind' }));
    await user.click(screen.getByRole('button', { name: 'Deactivate' }));
    const group = await screen.findByRole('group', {
      name: 'What happens to Northwind pilot: weekly digest draft',
    });
    await waitFor(() => {
      expect(screen.getByText('Resolve 1 thread first')).toBeVisible();
    });
    await user.click(within(group).getByRole('button', { name: 'End' }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Move now' })).toBeEnabled();
    });
  });

  it('Release this server goes back to the connect form', async () => {
    const user = userEvent.setup();
    await open('checks-clear');
    await user.click(await screen.findByRole('button', { name: 'Release this server' }));
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}/target:release`]);
  });

  it('shows the step-up prompt when starting needs a recent sign-in', async () => {
    const user = userEvent.setup();
    server.use(http.post('/api/v1/admin/move\\:start', () => problemJson(403, 'step_up_required')));
    await open('checks-clear');
    await user.click(await screen.findByRole('button', { name: 'Move now' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
  });
});

describe('Move Wrapt: while moving', () => {
  it('shows the six steps with the running one and its progress, and keeps reading the move', async () => {
    await open('moving');
    expect(await screen.findByRole('heading', { name: `Moving to ${TARGET}` })).toBeVisible();
    const steps = screen.getAllByRole('listitem').filter((li) => li.hasAttribute('data-step'));
    expect(steps.map((li) => li.getAttribute('data-step'))).toEqual([
      'freeze',
      'export',
      'upload',
      'restore',
      'verify',
      'ready',
    ]);
    expect(steps.map((li) => li.getAttribute('data-status'))).toEqual([
      'done',
      'done',
      'running',
      'pending',
      'pending',
      'pending',
    ]);
    expect(within(steps[2] as HTMLElement).getByRole('progressbar')).toHaveAttribute(
      'aria-valuenow',
      '62',
    );
    const reads = () => requests.filter((r) => r.method === 'GET' && r.url === BASE).length;
    const first = reads();
    await waitFor(
      () => {
        expect(reads()).toBeGreaterThan(first);
      },
      { timeout: 4000 },
    );
  }, 10_000);

  it('Keep moving closes the dialog and sends nothing', async () => {
    const user = userEvent.setup();
    await open('moving');
    await user.click(await screen.findByRole('button', { name: 'Cancel the move' }));
    const dialog = await screen.findByRole('dialog', { name: 'Cancel the move?' });
    await user.click(within(dialog).getByRole('button', { name: 'Keep moving' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writes()).toEqual([]);
  });

  it('Cancel the move asks first, then cancels and returns to the connect form', async () => {
    const user = userEvent.setup();
    await open('moving');
    await user.click(await screen.findByRole('button', { name: 'Cancel the move' }));
    const dialog = await screen.findByRole('dialog', { name: 'Cancel the move?' });
    expect(within(dialog).getByText(/The server's partial copy is deleted/)).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Cancel the move' }));
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}:cancel`]);
  });

  it('stays usable while the moving banner state is set: the move actions are not write-guarded', async () => {
    moveStore.getState().setMove({ state: 'moving' });
    await open('moving');
    expect(await screen.findByRole('button', { name: 'Cancel the move' })).toBeEnabled();
  });
});

describe('Move Wrapt: failed', () => {
  it('shows what failed, nothing changed here, Retry and Cancel the move', async () => {
    const user = userEvent.setup();
    await open('failed');
    expect(await screen.findByRole('heading', { name: 'The move stopped' })).toBeVisible();
    expect(screen.getByRole('alert')).toHaveTextContent(
      'The server could not read the integration credentials',
    );
    expect(screen.getByRole('alert')).toHaveTextContent('Nothing changed on this computer.');
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('heading', { name: `Moving to ${TARGET}` })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}:retry`]);
  });

  it('Cancel the move confirms first', async () => {
    const user = userEvent.setup();
    await open('failed');
    await user.click(await screen.findByRole('button', { name: 'Cancel the move' }));
    const dialog = await screen.findByRole('dialog', { name: 'Cancel the move?' });
    expect(writes()).toEqual([]);
    await user.click(within(dialog).getByRole('button', { name: 'Cancel the move' }));
    expect(await screen.findByRole('radiogroup', { name: 'Where should Wrapt go?' })).toBeVisible();
    expect(writeUrls()).toEqual([`${BASE}:cancel`]);
  });

  it('when the server could not be told to release its copy, says to run move discard there', async () => {
    await open('failed-offline');
    expect(await screen.findByText(/still holds a fenced copy; it serves nothing/)).toBeVisible();
    expect(screen.getByText('wrapt-server move discard')).toBeVisible();
  });

  it('without that, says nothing about a fenced copy', async () => {
    await open('failed');
    await screen.findByRole('heading', { name: 'The move stopped' });
    expect(screen.queryByText(/fenced copy/)).toBeNull();
  });
});

describe('Move Wrapt: ready', () => {
  it('lists the one-time links with Copy and Refresh', async () => {
    const user = userEvent.setup();
    const writeText = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue();
    try {
      await open('ready');
      expect(
        await screen.findByText('The server has everything and checked every key.'),
      ).toBeVisible();
      expect(screen.getByText('Bruno Lind')).toBeVisible();
      const url = `${TARGET}/auth/password/reset#token=wpr_example_0_bruno`;
      expect(screen.getByText(url)).toBeVisible();
      await user.click(screen.getByRole('button', { name: 'Copy the link for Bruno Lind' }));
      await waitFor(() => {
        expect(writeText).toHaveBeenCalledWith(url);
      });
      await user.click(screen.getByRole('button', { name: 'Refresh links' }));
      expect(
        await screen.findByText(`${TARGET}/auth/password/reset#token=wpr_example_1_bruno`),
      ).toBeVisible();
      expect(writeUrls()).toEqual([`${BASE}/links:refresh`]);
    } finally {
      writeText.mockRestore();
    }
  });

  it('Switch confirms, sends keep_fallback and reloads to show where Wrapt moved', async () => {
    const user = userEvent.setup();
    const location = createFakeLocation('/settings/move');
    setAppLocation(location);
    await open('ready');
    const keep = await screen.findByRole('checkbox', { name: /Keep a copy on this computer/ });
    expect(keep).toBeChecked();
    await user.click(keep);
    await user.click(screen.getByRole('button', { name: 'Switch to the new address' }));
    const dialog = await screen.findByRole('dialog', { name: 'Switch to the new address?' });
    expect(
      within(dialog).getByText(new RegExp(`Everyone signs in again at ${TARGET}`)),
    ).toBeVisible();
    expect(writes()).toEqual([]);
    await user.click(within(dialog).getByRole('button', { name: 'Switch to the new address' }));
    await waitFor(() => {
      expect(location.navigations).toEqual([
        { kind: 'reload', url: 'http://app.example/settings/move' },
      ]);
    });
    expect(writeUrls()).toEqual([`${BASE}:switch`]);
    expect(lastBody()).toEqual({ keep_fallback: false });
  });

  it('Not yet closes the dialog and sends nothing', async () => {
    const user = userEvent.setup();
    await open('ready');
    await user.click(await screen.findByRole('button', { name: 'Switch to the new address' }));
    const dialog = await screen.findByRole('dialog', { name: 'Switch to the new address?' });
    await user.click(within(dialog).getByRole('button', { name: 'Not yet' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writes()).toEqual([]);
  });

  it('links_expiring: keeps the dialog open with the reason, and does not reload', async () => {
    const user = userEvent.setup();
    const location = createFakeLocation('/settings/move');
    setAppLocation(location);
    await open('ready-expiring');
    await user.click(await screen.findByRole('button', { name: 'Switch to the new address' }));
    const dialog = await screen.findByRole('dialog', { name: 'Switch to the new address?' });
    await user.click(within(dialog).getByRole('button', { name: 'Switch to the new address' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'A one-time link expires within 12 hours',
    );
    expect(location.navigations).toEqual([]);
  });
});

describe('Move Wrapt: other answers', () => {
  it('shows the reason in a sentence when a write is refused in another state (wrong_state)', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/admin/move\\:start', () =>
        problemJson(409, 'conflict', { reason: 'wrong_state' }),
      ),
    );
    await open('checks-clear');
    await user.click(await screen.findByRole('button', { name: 'Move now' }));
    expect(await screen.findByText(/in a different state than this page shows/)).toBeVisible();
  });
});
