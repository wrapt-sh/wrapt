import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

const server = setupServer(...handlers);
let signed: MockSignedIn;
const seen: { method: string; path: string; body: string }[] = [];
const calls = (method: string) =>
  seen.filter((r) => r.method === method && r.path.startsWith('/api/v1/admin/onboarding'));
const reads = (path: string) => seen.filter((r) => r.method === 'GET' && r.path === path).length;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock(0);
  seen.length = 0;
  maintenanceStore.getState().setMaintenance({ read_only: false });
  onlineManager.setOnline(true);
  server.events.on('request:start', ({ request }) => {
    const { pathname } = new URL(request.url);
    if (!pathname.startsWith('/api/v1/')) return;
    void request
      .clone()
      .text()
      .then((body) => {
        seen.push({ method: request.method, path: pathname, body });
      });
  });
});
afterEach(() => {
  server.resetHandlers();
  server.events.removeAllListeners();
  endMockSession();
  setDataLayer(undefined);
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
});

const mount = () => renderShell('/admin/onboarding', { role: 'admin', api: signed.api });
const table = () => screen.findByRole('table', { name: 'Steps' });
const rowOf = async (title: string) => {
  const row = within(await table())
    .getByText(title)
    .closest('tr');
  if (!row) throw new Error(`no row ${title}`);
  return within(row);
};
const problem = (status: number, code: string) =>
  HttpResponse.json(
    { type: `https://wrapt.example/problems/${code}`, title: code, status, code },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

describe('Admin › Onboarding: the list', () => {
  it('lists the steps with titles and owner names, availability and the requirement', async () => {
    await mount();
    const google = await rowOf('Connect Google');
    expect(google.getByText('Core')).toBeVisible();
    expect(google.getByText('Available')).toBeVisible();
    expect(google.getByRole('button', { name: 'Required' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    const granola = await rowOf('Share your Granola notes with Wrapt');
    expect(granola.getByText('Meetings')).toBeVisible();
    expect(granola.getByRole('button', { name: 'Optional' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByText('2 required')).toBeVisible();
    // No raw step ids on screen.
    expect(screen.queryByText('granola')).toBeNull();
  });

  it('shows a step of an unavailable provider as Not available', async () => {
    server.use(
      http.get('/api/v1/admin/onboarding/steps', () =>
        HttpResponse.json({
          items: [
            {
              id: 'slack',
              title: 'Connect Slack',
              description: 'Post summaries.',
              owner: 'slack',
              available: false,
              policy: 'optional',
              default_policy: 'optional',
              kind: 'connection',
              provider: 'slack',
            },
          ],
        }),
      ),
    );
    await mount();
    const slack = await rowOf('Connect Slack');
    expect(slack.getByText('Not available')).toBeVisible();
    expect(slack.getByText('Slack')).toBeVisible();
  });

  it('says so when the list cannot be read, and retries', async () => {
    let fail = true;
    server.use(
      http.get('/api/v1/admin/onboarding/steps', () =>
        fail ? problem(500, 'internal') : HttpResponse.json({ items: [] }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    expect(await screen.findByText("Couldn't load onboarding steps")).toBeVisible();
    fail = false;
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByText('No onboarding steps')).toBeVisible();
  });
});

describe('Admin › Onboarding: changing a requirement', () => {
  it('sends one PATCH with the policy, moves the control and reads both lists again', async () => {
    const user = userEvent.setup();
    await mount();
    const granola = await rowOf('Share your Granola notes with Wrapt');
    await user.click(granola.getByRole('button', { name: 'Required' }));
    await waitFor(() => {
      expect(granola.getByRole('button', { name: 'Required' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
    await waitFor(() => {
      expect(calls('PATCH')).toHaveLength(1);
    });
    expect(calls('PATCH')[0]).toMatchObject({
      path: '/api/v1/admin/onboarding/steps/granola',
      body: JSON.stringify({ policy: 'required' }),
    });
    await waitFor(() => {
      expect(reads('/api/v1/admin/onboarding/steps')).toBeGreaterThanOrEqual(2);
    });
    expect(mockState.onboarding.policies['granola']).toBe('required');
    expect(await screen.findByText('3 required')).toBeVisible();
  });

  it('puts the control back and says why when the server refuses', async () => {
    server.use(http.patch('/api/v1/admin/onboarding/steps/:id', () => problem(500, 'internal')));
    const user = userEvent.setup();
    await mount();
    const google = await rowOf('Connect Google');
    await user.click(google.getByRole('button', { name: 'Off' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      "Couldn't change the requirement of Connect Google. Try again.",
    );
    await waitFor(() => {
      expect(google.getByRole('button', { name: 'Required' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
    expect(google.getByRole('button', { name: 'Off' })).toHaveAttribute('aria-pressed', 'false');
    expect(calls('PATCH')).toHaveLength(1);
  });

  it('asks for a fresh sign-in on step_up_required and rolls the control back', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await mount();
    const acme = await rowOf('Add your personal Acme key');
    await user.click(acme.getByRole('button', { name: 'Optional' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(screen.getByRole('link', { name: 'Sign in again' })).toBeVisible();
    await waitFor(() => {
      expect(acme.getByRole('button', { name: 'Required' })).toHaveAttribute(
        'aria-pressed',
        'true',
      );
    });
  });

  it('does not send anything when the current choice is clicked again', async () => {
    const user = userEvent.setup();
    await mount();
    const google = await rowOf('Connect Google');
    await user.click(google.getByRole('button', { name: 'Required' }));
    expect(calls('PATCH')).toHaveLength(0);
  });
});

describe('Admin › Onboarding: access', () => {
  it('gives a member the no-access state and reads nothing', async () => {
    await renderShell('/admin/onboarding', { role: 'member', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(screen.queryByRole('table', { name: 'Steps' })).toBeNull();
    expect(reads('/api/v1/admin/onboarding/steps')).toBe(0);
  });

  it('lists Onboarding last under Workspace, after Email delivery (admin-menu-groups D1)', async () => {
    await mount();
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    const workspace = within(nav).getByRole('list', { name: 'Workspace' });
    const names = within(workspace)
      .getAllByRole('link')
      .map((a) => a.textContent);
    expect(names.slice(names.indexOf('Email delivery'))).toEqual(['Email delivery', 'Onboarding']);
    expect(within(nav).getByRole('link', { name: 'Onboarding' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });
});
