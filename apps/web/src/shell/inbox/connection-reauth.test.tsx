import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { resetMockIntegrations } from '@/mocks/integrations';
import { raiseMockItem } from '@/mocks/inbox';
import { inboxUser, openInbox, seedInbox, setupInboxTests } from '@/test/inbox-app';

setupInboxTests();

const GRANOLA_ID = '0192f3a0-0000-7000-8000-0000000c0002';
const UNKNOWN_ID = '0192f3a0-0000-7000-8000-0000000cffff';

function reauth(connection: string, title: string) {
  return raiseMockItem(inboxUser.id, {
    type_id: 'harness.connection_reauth',
    class: 'alert',
    title,
    subject_ref: `integrations:connection:${connection}`,
    primary_action: 'open',
  });
}

describe('Inbox → connection reauth deep link (plan D8)', () => {
  it('opens Admin → Integrations for an organization connection', async () => {
    resetMockIntegrations();
    seedInbox(0);
    reauth(GRANOLA_ID, 'Granola needs to be reconnected');
    const { router } = await openInbox('/inbox', 'admin');
    await userEvent
      .setup()
      .click(await screen.findByRole('button', { name: 'Open Granola needs to be reconnected' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/integrations');
    });
    expect(router.state.location.search).not.toHaveProperty('peek');
  });

  it('opens Settings → My connections for a personal connection', async () => {
    resetMockIntegrations();
    seedInbox(0);
    const { router, services, queryClient } = await openInbox('/inbox', 'member');
    const made = await services.api.request<{ id: string }>(
      'POST',
      '/api/v1/integrations/connections:connect',
      { body: { provider: 'google', scope_kind: 'user' } },
    );
    reauth(made.data?.id ?? '', 'Google Calendar needs to be reconnected');
    await queryClient.invalidateQueries();
    await userEvent
      .setup()
      .click(
        await screen.findByRole('button', { name: 'Open Google Calendar needs to be reconnected' }),
      );
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/settings/connections');
    });
    expect(router.state.location.search).not.toHaveProperty('peek');
  });

  it.each([
    ['admin', '/admin/integrations'],
    ['member', '/settings/connections'],
  ] as const)('falls back by role (%s) when the connection is not found', async (role, path) => {
    resetMockIntegrations();
    seedInbox(0);
    reauth(UNKNOWN_ID, 'Gone needs to be reconnected');
    const { router } = await openInbox('/inbox', role);
    await userEvent
      .setup()
      .click(await screen.findByRole('button', { name: 'Open Gone needs to be reconnected' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(path);
    });
    expect(within(document.body).queryByRole('dialog', { name: /peek/i })).toBeNull();
  });
});

describe('Inbox → connection reauth subtitle', () => {
  it('shows the destination label, never the raw subject ref', async () => {
    resetMockIntegrations();
    seedInbox(0);
    reauth(GRANOLA_ID, 'Granola needs to be reconnected');
    await openInbox('/inbox', 'admin');
    await screen.findByText('Granola needs to be reconnected');
    expect(await screen.findAllByText(/Admin → Integrations/)).not.toHaveLength(0);
    expect(screen.queryByText(/integrations:connection:/)).toBeNull();
  });
});
