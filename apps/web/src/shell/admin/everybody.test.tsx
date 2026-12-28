import { screen, waitFor, within } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock(0);
  const [someone] = mockState.users;
  if (someone === undefined) throw new Error('fixture');
  // More people than two pages of the server's default size hold.
  const more = Array.from({ length: 110 }, (_, i) => ({
    ...someone,
    id: `01900000-0000-7000-8000-${String(i).padStart(12, '0')}`,
    display_name: `Person ${String(i).padStart(3, '0')}`,
    email: `person-${String(i)}@wrapt.example`,
    role: 'member' as const,
  }));
  mockState.users = [...mockState.users, ...more];
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  setDataLayer(undefined);
});

describe('Admin with more people than one page', () => {
  it('lists everybody in Users', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const table = await screen.findByRole('table', { name: 'Users' });
    expect(await within(table).findByText('person-109@wrapt.example')).toBeVisible();
  });

  it('can grant a class to everybody in Grants', async () => {
    await renderShell('/admin/grants', { role: 'admin', userId: signed.userId, api: signed.api });
    const table = await screen.findByRole('table');
    await waitFor(() => {
      expect(within(table).getByText('Person 109')).toBeVisible();
    });
  });

  it('names whoever decided a sign-in request', async () => {
    const last = mockState.users.at(-1);
    mockState.account.signupRequests = mockState.account.signupRequests.map((r) =>
      r.status === 'pending' ? r : { ...r, decided_by: last?.id ?? null },
    );
    await renderShell('/admin/signin', { role: 'admin', userId: signed.userId, api: signed.api });
    expect((await screen.findAllByText('Person 109'))[0]).toBeVisible();
  });
});
