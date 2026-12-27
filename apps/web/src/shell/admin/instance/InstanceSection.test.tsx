import { onlineManager } from '@tanstack/react-query';
import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { problem } from '@/mocks/http';
import { mockInstanceName } from '@/mocks/setup';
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

const writes = () => sent.filter((r) => r.method !== 'GET');

async function open() {
  const view = await renderShell('/admin/instance', { api: signed.api, role: 'admin' });
  await screen.findByRole('region', { name: 'Checklist' });
  await screen.findByRole('region', { name: 'Demo dataset' });
  return view;
}

const checklist = () => screen.getByRole('region', { name: 'Checklist' });
const demo = () => screen.getByRole('region', { name: 'Demo dataset' });
const rowOf = (title: string) => {
  const row = within(checklist()).getByText(title, { selector: 'b' }).closest('[data-step]');
  if (!(row instanceof HTMLElement)) throw new Error(`no checklist row for ${title}`);
  return row;
};

describe('Admin > Instance: setup status', () => {
  it('names the instance and says setup is pending, with the open count', async () => {
    await open();
    expect(await screen.findByRole('heading', { level: 2, name: 'Instance' })).toBeVisible();
    const status = screen.getByRole('region', { name: 'Setup status' });
    expect(within(status).getByText(mockInstanceName())).toBeVisible();
    expect(within(status).getByText('Setup pending')).toBeVisible();
    expect(within(status).getByText(/4 to do/)).toBeVisible();
  });

  it('says setup is complete once the server does', async () => {
    mockState.setup.setupState = 'complete';
    await open();
    const status = screen.getByRole('region', { name: 'Setup status' });
    expect(await within(status).findByText('Setup complete')).toBeVisible();
  });
});

describe('Admin > Instance: who finished setup', () => {
  const status = () => screen.getByRole('region', { name: 'Setup status' });

  it('says when setup finished and by whom', async () => {
    mockState.setup.setupState = 'complete';
    mockState.setup.completedAt = '2026-10-14T09:00:00Z';
    mockState.setup.completedBy = 'Maya Lind';
    await open();
    expect(await within(status()).findByText(/Set up on 14 Oct 2026 by Maya Lind\./)).toBeVisible();
  });

  it('says who finished setup was not recorded when only the date is known', async () => {
    mockState.setup.setupState = 'complete';
    mockState.setup.completedAt = '2026-10-14T09:00:00Z';
    mockState.setup.completedBy = null;
    await open();
    expect(
      await within(status()).findByText(
        /Set up on 14 Oct 2026\. Who finished setup was not recorded\./,
      ),
    ).toBeVisible();
  });

  it('does not invent a name or a date while setup is pending', async () => {
    mockState.setup.completedBy = 'Maya Lind';
    await open();
    expect(await within(status()).findByText('Setup pending')).toBeVisible();
    expect(within(status()).queryByText(/Set up on/)).toBeNull();
  });
});

describe('Admin > Instance: the checklist', () => {
  it('lists the steps with the administrator step left out', async () => {
    await open();
    const titles = within(checklist())
      .getAllByText(/./, { selector: 'b' })
      .map((b) => b.textContent);
    expect(titles).toEqual([
      'Instance',
      'Sign-in and people',
      'Plugins',
      'Where agents work',
      'AI accounts',
    ]);
  });

  it('opens each to do step at its Admin screen', async () => {
    await open();
    const openLink = (title: string) => within(rowOf(title)).getByRole('link', { name: 'Open' });
    expect(openLink('Instance')).toHaveAttribute('href', '/admin/instance');
    expect(openLink('Sign-in and people')).toHaveAttribute('href', '/admin/signin');
    expect(openLink('Plugins')).toHaveAttribute('href', '/admin/plugins');
    expect(openLink('Where agents work')).toHaveAttribute('href', '/admin/runners');
  });

  it('opens the AI accounts step at the seat pool', async () => {
    mockState.setup.aiScenario = 'none';
    await open();
    expect(within(rowOf('AI accounts')).getByRole('link', { name: 'Open' })).toHaveAttribute(
      'href',
      '/admin/threads.pool',
    );
  });

  it('offers Dismiss only for optional steps', async () => {
    await open();
    expect(within(rowOf('Instance')).queryByRole('button', { name: 'Dismiss' })).toBeNull();
    expect(
      within(rowOf('Sign-in and people')).queryByRole('button', { name: 'Dismiss' }),
    ).toBeNull();
    expect(within(rowOf('Plugins')).getByRole('button', { name: 'Dismiss' })).toBeVisible();
  });

  it('shows a finished step as Done with nothing to press', async () => {
    mockState.setup.steps = mockState.setup.steps.map((s) =>
      s.id === 'instance' ? { ...s, state: 'done' as const } : s,
    );
    await open();
    const row = rowOf('Instance');
    expect(within(row).getByText('Done')).toBeVisible();
    expect(within(row).queryByRole('link', { name: 'Open' })).toBeNull();
    expect(within(row).queryByRole('button')).toBeNull();
  });

  it('dismisses a step, then reopens it', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(within(rowOf('Plugins')).getByRole('button', { name: 'Dismiss' }));
    expect(await within(rowOf('Plugins')).findByRole('button', { name: 'Reopen' })).toBeVisible();
    expect(within(rowOf('Plugins')).getByText('Dismissed')).toBeVisible();
    expect(within(rowOf('Plugins')).queryByRole('link', { name: 'Open' })).toBeNull();
    expect(writes().map((w) => w.url)).toEqual(['/api/v1/admin/instance/steps/plugins:dismiss']);
    const status = screen.getByRole('region', { name: 'Setup status' });
    expect(within(status).getByText(/1 dismissed/)).toBeVisible();

    await user.click(within(rowOf('Plugins')).getByRole('button', { name: 'Reopen' }));
    expect(await within(rowOf('Plugins')).findByRole('link', { name: 'Open' })).toBeVisible();
    expect(writes().map((w) => w.url)).toEqual([
      '/api/v1/admin/instance/steps/plugins:dismiss',
      '/api/v1/admin/instance/steps/plugins:reopen',
    ]);
  });

  it('says so when a step cannot be dismissed', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/admin/instance/steps/:id\\:dismiss', () =>
        problem(409, 'conflict', 'Required'),
      ),
    );
    await open();
    await user.click(within(rowOf('Plugins')).getByRole('button', { name: 'Dismiss' }));
    expect(await within(checklist()).findByRole('alert')).toHaveTextContent(
      "Couldn't dismiss Plugins",
    );
    expect(within(rowOf('Plugins')).getByRole('link', { name: 'Open' })).toBeVisible();
  });

  it('shows the step-up prompt when a change needs a fresh sign-in', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/admin/instance/steps/:id\\:dismiss', () =>
        problem(403, 'step_up_required'),
      ),
    );
    await open();
    await user.click(within(rowOf('Plugins')).getByRole('button', { name: 'Dismiss' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
  });
});

describe('Admin > Instance: the demo dataset', () => {
  it('shows what each module holds and offers Apply while nothing is applied', async () => {
    await open();
    expect(within(demo()).getByText('Not applied')).toBeVisible();
    const rows = within(demo()).getAllByRole('row');
    expect(rows[1]).toHaveTextContent('Tasks');
    expect(rows[1]).toHaveTextContent('0');
    expect(rows[2]).toHaveTextContent('Notes');
    expect(within(demo()).getByRole('button', { name: 'Apply demo data' })).toBeVisible();
    expect(within(demo()).queryByRole('button', { name: 'Remove demo data' })).toBeNull();
  });

  it('applies the dataset and shows the counts it created', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(within(demo()).getByRole('button', { name: 'Apply demo data' }));
    expect(await within(demo()).findByText('Applied')).toBeVisible();
    const rows = within(demo()).getAllByRole('row');
    expect(rows[1]).toHaveTextContent('12');
    expect(rows[2]).toHaveTextContent('5');
    expect(within(demo()).getByRole('status')).toHaveTextContent('Tasks 12, Notes 5');
    expect(writes().map((w) => w.url)).toEqual(['/api/v1/admin/demo:apply']);
    expect(within(demo()).getByRole('button', { name: 'Remove demo data' })).toBeVisible();
  });

  it('removes it and says nothing was kept', async () => {
    const user = userEvent.setup();
    mockState.setup.demo = { tasks: 12, notes: 5 };
    await open();
    await user.click(within(demo()).getByRole('button', { name: 'Remove demo data' }));
    expect(await within(demo()).findByText('Demo data removed.')).toBeVisible();
    expect(within(demo()).getByText('Nothing was kept.')).toBeVisible();
    expect(await within(demo()).findByText('Removed')).toBeVisible();
    expect(writes().map((w) => w.url)).toEqual(['/api/v1/admin/demo:remove']);
  });

  it('lists the items kept because people edited them', async () => {
    const user = userEvent.setup();
    mockState.setup.demo = { tasks: 12, notes: 5 };
    server.use(
      http.post('/api/v1/admin/demo\\:remove', () =>
        HttpResponse.json({
          modules: [
            { module: 'tasks', created: 0, removed: 10, kept: 2, error: null, skipped: null },
            { module: 'notes', created: 0, removed: 5, kept: 1, error: null, skipped: null },
          ],
        }),
      ),
    );
    await open();
    await user.click(within(demo()).getByRole('button', { name: 'Remove demo data' }));
    expect(await within(demo()).findByText('Demo data removed.')).toBeVisible();
    expect(within(demo()).getByText('2 tasks kept: edited by people')).toBeVisible();
    expect(within(demo()).getByText('1 note kept: edited by people')).toBeVisible();
    expect(within(demo()).queryByText('Nothing was kept.')).toBeNull();
  });

  it('shows the step-up prompt when applying needs a fresh sign-in', async () => {
    const user = userEvent.setup();
    server.use(http.post('/api/v1/admin/demo\\:apply', () => problem(403, 'step_up_required')));
    await open();
    await user.click(within(demo()).getByRole('button', { name: 'Apply demo data' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
  });

  it('says so when the dataset cannot be read', async () => {
    server.use(http.get('/api/v1/admin/demo', () => problem(403, 'forbidden')));
    await open();
    expect(await within(demo()).findByText("Couldn't load the demo dataset")).toBeVisible();
  });
});
