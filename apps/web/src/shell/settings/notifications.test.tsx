import { onlineManager } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { mockState, resetMockState } from '@/mocks/state';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { renderShell, signInMock } from '@/shell/states/test-harness';
import { runAxe } from '@/test/axe';

const server = setupServer(...handlers);
const patches: { body: unknown; ifMatch: string | null }[] = [];
const scroll = vi.fn();
const originalScroll = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollIntoView');
let signed: ReturnType<typeof signInMock>;
const labels = [
  'Assignments',
  'Mentions',
  'Review requests',
  'Action items',
  'Decisions due',
  'Alerts',
];

beforeAll(() => {
  HTMLElement.prototype.scrollIntoView = scroll;
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', async ({ request }) => {
    if (request.method === 'PATCH' && new URL(request.url).pathname === '/api/v1/me/preferences') {
      patches.push({
        body: await request.clone().json(),
        ifMatch: request.headers.get('If-Match'),
      });
    }
  });
});
afterAll(() => {
  if (originalScroll)
    Object.defineProperty(HTMLElement.prototype, 'scrollIntoView', originalScroll);
  else Reflect.deleteProperty(HTMLElement.prototype, 'scrollIntoView');
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  localStorage.clear();
  resetMockState();
  signed = signInMock();
  patches.length = 0;
  scroll.mockClear();
  mockState.preferences = {
    ...mockState.preferences,
    version: 7,
    notifications: {
      assignment: { email_immediate: true, email_digest: true },
      mention: { email_immediate: false, email_digest: false },
    },
  };
});
afterEach(() => {
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  server.resetHandlers();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
});
const open = (search = '') => renderShell(`/settings/notifications${search}`, { api: signed.api });
async function choose(label: string, choice: string, channel = 'Email') {
  const user = userEvent.setup();
  await user.click(await screen.findByRole('combobox', { name: `${channel} for ${label}` }));
  await user.click(await screen.findByRole('option', { name: choice }));
}

describe('Settings › Notifications @SHL-FR-73', () => {
  it('shows six ordered classes, their current email choice and static in-app text', async () => {
    await open();
    expect(await screen.findByRole('heading', { level: 2, name: 'Notifications' })).toBeVisible();
    const table = await screen.findByRole('table', { name: 'Notification preferences' });
    const rows = within(table).getAllByRole('row').slice(1);
    expect(rows.map((row) => within(row).getByRole('rowheader').textContent)).toEqual(labels);
    for (const [i, label] of labels.entries()) {
      const row = rows[i];
      if (!row) throw new Error('Missing notification row');
      expect(within(row).getByText('In-app: always on')).toBeVisible();
      expect(within(row).queryByRole('switch')).toBeNull();
      expect(within(row).queryByRole('checkbox')).toBeNull();
      expect(within(row).getByRole('combobox', { name: `Email for ${label}` })).toHaveTextContent(
        i === 0 ? 'On' : i === 1 ? 'Off' : 'Default',
      );
      expect(within(row).getByRole('combobox', { name: `Digest for ${label}` })).toHaveTextContent(
        i === 0 ? 'On' : i === 1 ? 'Off' : 'Default',
      );
    }
    expect(
      screen.getByText(
        'Default uses each notification’s usual delivery. In-app notifications are always on.',
      ),
    ).toBeVisible();
  });

  it('sends the merge patch with If-Match and replaces the cached document on success', async () => {
    const { queryClient } = await open();
    await choose('Review requests', 'On');
    await waitFor(() => {
      expect(mockState.preferences.version).toBe(8);
    });
    expect(patches).toEqual([
      { ifMatch: '"7"', body: { notifications: { review_request: { email_immediate: true } } } },
    ]);
    await waitFor(() => {
      expect(
        queryClient
          .getQueryCache()
          .getAll()
          .find((q) => q.queryKey[2] === 'preferences')?.state.data,
      ).toEqual(mockState.preferences);
    });
    expect(screen.getByRole('combobox', { name: 'Email for Review requests' })).toHaveTextContent(
      'On',
    );
    expect(screen.getByRole('combobox', { name: 'Email for Assignments' })).toHaveTextContent('On');
    await choose('Alerts', 'Off');
    await waitFor(() => {
      expect(patches).toHaveLength(2);
    });
    expect(patches[1]).toEqual({
      ifMatch: '"8"',
      body: { notifications: { alert: { email_immediate: false } } },
    });
  });

  it('sends null for Default, removing the explicit choice', async () => {
    await open();
    await choose('Assignments', 'Default');
    await waitFor(() => {
      expect(mockState.preferences.version).toBe(8);
    });
    expect(patches[0]).toEqual({
      ifMatch: '"7"',
      body: { notifications: { assignment: { email_immediate: null } } },
    });
    await waitFor(() =>
      expect(screen.getByRole('combobox', { name: 'Email for Assignments' })).toHaveTextContent(
        'Default',
      ),
    );
    expect(mockState.preferences.notifications.assignment?.email_immediate).toBeUndefined();
  });

  it('refetches on 412, shows the conflict message and uses the fresh version on retry', async () => {
    await open();
    await screen.findByRole('combobox', { name: 'Email for Assignments' });
    mockState.preferences = {
      ...mockState.preferences,
      version: 8,
      notifications: {
        ...mockState.preferences.notifications,
        assignment: { email_immediate: false },
      },
    };
    await choose('Assignments', 'Default');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Your preferences changed elsewhere. Try again.',
    );
    await waitFor(() =>
      expect(screen.getByRole('combobox', { name: 'Email for Assignments' })).toHaveTextContent(
        'Off',
      ),
    );
    await choose('Assignments', 'On');
    await waitFor(() => {
      expect(mockState.preferences.version).toBe(9);
    });
    expect(patches[1]?.ifMatch).toBe('"8"');
    await waitFor(() => {
      expect(screen.queryByText('Your preferences changed elsewhere. Try again.')).toBeNull();
    });
  });

  it('shows other write errors inline and keeps the saved choice', async () => {
    server.use(http.patch('/api/v1/me/preferences', () => new HttpResponse(null, { status: 403 })));
    await open();
    await choose('Assignments', 'Off');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      "You can't save your notification preferences.",
    );
    expect(screen.getByRole('combobox', { name: 'Email for Assignments' })).toHaveTextContent('On');
  });

  it('loads errors with Retry inside the section', async () => {
    server.use(http.get('/api/v1/me/preferences', () => new HttpResponse(null, { status: 403 })));
    await open();
    expect(await screen.findByText("Couldn't load your notification preferences")).toBeVisible();
    server.resetHandlers();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Retry' }));
    expect(
      await screen.findByRole('combobox', { name: 'Email for Assignments' }),
    ).toHaveTextContent('On');
  });

  it('updates the cached preferences after an account-menu theme change', async () => {
    const { queryClient } = await open();
    await screen.findByRole('combobox', { name: 'Email for Assignments' });
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Account menu ML' }));
    await user.click(await screen.findByRole('menuitemradio', { name: 'Dark' }));
    await waitFor(() => {
      expect(mockState.preferences.theme).toBe('dark');
    });
    await waitFor(() => {
      expect(
        queryClient
          .getQueryCache()
          .getAll()
          .find((q) => q.queryKey[2] === 'preferences')?.state.data,
      ).toEqual(mockState.preferences);
    });
    await choose('Alerts', 'On');
    await waitFor(() => {
      expect(patches).toHaveLength(2);
    });
    expect(patches[1]?.ifMatch).toBe('"8"');
  });

  it.each(['offline', 'maintenance'] as const)(
    'disables email controls with the reason during %s',
    async (mode) => {
      await open();
      await screen.findByRole('combobox', { name: 'Email for Assignments' });
      act(() => {
        if (mode === 'offline') onlineManager.setOnline(false);
        else maintenanceStore.getState().setMaintenance({ read_only: true });
      });
      await waitFor(() => {
        for (const select of screen.getAllByRole('combobox')) expect(select).toBeDisabled();
      });
      expect(
        screen.getByText(
          `${mode === 'offline' ? 'Offline' : 'Read-only maintenance'}: changes are disabled until it is over.`,
        ),
      ).toBeVisible();
      expect(patches).toEqual([]);
    },
  );

  it('has no serious accessibility violations', async () => {
    const { container } = await open();
    await screen.findByRole('combobox', { name: 'Email for Assignments' });
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Notification email links @SHL-FR-71', () => {
  const note = 'You followed a link from an email. Turn this notification off here.';
  const typeLabel = 'This notification: Comment mention';

  it.each([
    ['review.apply_failed', 'Review application failed', 'Alerts'],
    ['tasks.assigned', 'Task assigned', 'Assignments'],
    ['crm.no_next_action', 'Deal has no next action', 'Decisions due'],
    ['meetings.action', 'Meeting action item', 'Action items'],
  ])('labels %s with its registered class', async (type, label, className) => {
    await open(`?type=${type}`);
    const row = await screen.findByRole('row', { name: new RegExp(`This notification: ${label}`) });
    expect(within(row).getByText(className)).toBeVisible();
    expect(
      within(row).getByRole('combobox', { name: `Email for This notification: ${label}` }),
    ).toHaveTextContent('Default');
  });

  it.each([
    ['', 'Email', 'email_immediate'],
    ['&channel=email_immediate', 'Email', 'email_immediate'],
    ['&channel=email_digest', 'Digest', 'email_digest'],
  ])(
    'focuses the type control after loading and saves its override (%s)',
    async (search, label, channel) => {
      const { container } = await open(`?type=comments.mention${search}`);
      const row = await screen.findByRole('row', { name: /This notification: Comment mention/ });
      expect(row).toHaveAttribute('aria-current', 'true');
      expect(row).toHaveClass('bg-selected');
      expect(within(row).getByText('Mentions')).toBeVisible();
      expect(screen.getByText(note)).toBeVisible();
      await waitFor(() =>
        expect(
          within(row).getByRole('combobox', { name: `${label} for ${typeLabel}` }),
        ).toHaveFocus(),
      );
      expect(scroll.mock.contexts).toContain(row);
      expect(await runAxe(container)).toEqual([]);
      await choose(typeLabel, 'Off', label);
      await waitFor(() => {
        expect(mockState.preferences.version).toBe(8);
      });
      expect(patches).toEqual([
        { ifMatch: '"7"', body: { notifications: { 'comments.mention': { [channel]: false } } } },
      ]);
      expect(screen.getByRole('combobox', { name: `${label} for ${typeLabel}` })).toHaveTextContent(
        'Off',
      );
      expect(screen.getByRole('combobox', { name: 'Email for Assignments' })).toHaveTextContent(
        'On',
      );
      expect(screen.getByRole('combobox', { name: `${label} for ${typeLabel}` })).toHaveFocus();
    },
  );

  it('waits for preferences before focusing and does not steal focus on a refetch', async () => {
    let release: (() => void) | undefined;
    const loaded = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get('/api/v1/me/preferences', async () => {
        await loaded;
        return HttpResponse.json(mockState.preferences);
      }),
    );
    const { queryClient } = await open('?type=comments.mention&channel=email_digest');
    expect(await screen.findByText(/Loading notification preferences/)).toBeVisible();
    expect(screen.queryByRole('table')).toBeNull();
    act(() => {
      release?.();
    });
    await waitFor(() =>
      expect(screen.getByRole('combobox', { name: `Digest for ${typeLabel}` })).toHaveFocus(),
    );
    const other = screen.getByRole('combobox', { name: 'Email for Alerts' });
    act(() => {
      other.focus();
    });
    await act(async () => {
      await queryClient.refetchQueries();
    });
    expect(other).toHaveFocus();
  });

  it('highlights the digest header and focuses the first Digest choice for a digest email', async () => {
    await open('?channel=email_digest');
    const header = await screen.findByRole('columnheader', { name: 'Digest' });
    expect(header).toHaveClass('bg-selected');
    expect(screen.getByText(note)).toBeVisible();
    expect(screen.queryByText(/^This notification:/)).toBeNull();
    await waitFor(() =>
      expect(screen.getByRole('combobox', { name: 'Digest for Assignments' })).toHaveFocus(),
    );
    await choose('Assignments', 'Off', 'Digest');
    await waitFor(() => {
      expect(mockState.preferences.version).toBe(8);
    });
    expect(patches[0]).toEqual({
      ifMatch: '"7"',
      body: { notifications: { assignment: { email_digest: false } } },
    });
    expect(mockState.preferences.notifications.assignment?.email_immediate).toBe(true);
    await choose('Assignments', 'Default', 'Digest');
    await waitFor(() => {
      expect(mockState.preferences.version).toBe(9);
    });
    expect(patches[1]).toEqual({
      ifMatch: '"8"',
      body: { notifications: { assignment: { email_digest: null } } },
    });
    expect(mockState.preferences.notifications.assignment?.email_digest).toBeUndefined();
  });

  it.each(['?type=%3Cscript%3E&channel=sms', '?channel=email_immediate'])(
    'ignores invalid or untargeted search values (%s)',
    async (search) => {
      await open(search);
      const table = await screen.findByRole('table', { name: 'Notification preferences' });
      expect(within(table).getAllByRole('row')).toHaveLength(7);
      expect(table.querySelector('[aria-current]')).toBeNull();
      expect(table.querySelector('.bg-selected')).toBeNull();
      expect(screen.queryByText(note)).toBeNull();
      expect(screen.queryByRole('alert')).toBeNull();
    },
  );

  it('shows an unknown type id in monospace, then disables only its row when the type is gone', async () => {
    await open('?type=tasks.gone&channel=email_immediate');
    const row = await screen.findByRole('row', { name: /This notification: tasks.gone/ });
    expect(within(row).getByText('tasks.gone')).toHaveClass('font-mono');
    await choose('This notification: tasks.gone', 'Off');
    expect(
      await within(row).findByText(
        'This notification type no longer exists, so there is nothing to turn off',
      ),
    ).toBeVisible();
    for (const select of within(row).getAllByRole('combobox')) expect(select).toBeDisabled();
    expect(screen.queryByRole('button', { name: /retry/i })).toBeNull();
    expect(screen.queryByText(/check the details and try again/)).toBeNull();
    await choose('Alerts', 'On');
    await waitFor(() => {
      expect(mockState.preferences.notifications.alert?.email_immediate).toBe(true);
    });
    expect(patches).toHaveLength(2);
    expect(within(row).getByText(/This notification type no longer exists/)).toBeVisible();
  });

  it('keeps type controls usable for other validation failures', async () => {
    server.use(
      http.patch('/api/v1/me/preferences', () =>
        HttpResponse.json(
          {
            status: 422,
            code: 'validation_failed',
            errors: [{ pointer: '/notifications/other.type', code: 'unknown' }],
          },
          { status: 422 },
        ),
      ),
    );
    await open('?type=comments.mention');
    await choose(typeLabel, 'Off');
    expect(await screen.findByRole('alert')).toHaveTextContent(/check the details and try again/);
    expect(screen.getByRole('combobox', { name: `Email for ${typeLabel}` })).toBeEnabled();
    expect(screen.queryByText(/This notification type no longer exists/)).toBeNull();
  });

  it.each([
    ['profile', 'Profile'],
    ['tokens', 'Tokens'],
  ])('ignores notification parameters in %s', async (section, heading) => {
    await renderShell(`/settings/${section}?type=comments.mention&channel=email_digest`, {
      api: signed.api,
    });
    expect(await screen.findByRole('heading', { level: 2, name: heading })).toBeVisible();
    expect(screen.queryByText(note)).toBeNull();
    expect(screen.queryByText(/^This notification:/)).toBeNull();
  });
});
