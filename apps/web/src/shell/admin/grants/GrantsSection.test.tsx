import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

const server = setupServer(...handlers);
const requests: { method: string; url: string; headers: Headers; body: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        requests.push({ method: request.method, url: request.url, headers: request.headers, body });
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
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

const writes = () => requests.filter((r) => r.method !== 'GET');
const GRANTED = 'Revenue for Maya Lind: granted. Details and revoke';

async function open() {
  await renderShell('/admin/grants', { role: 'admin', userId: signed.userId, api: signed.api });
  return screen.findByRole('button', { name: GRANTED });
}

/** Holds every write to `path` until `release` is called, then lets the mock answer it. */
function holdWrites(method: 'post' | 'patch', path: string): () => void {
  let release: () => void = () => undefined;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  server.use(
    http[method](path, async () => {
      await gate;
      // No answer of its own: the mock handler answers.
      return undefined;
    }),
  );
  return () => {
    release();
  };
}

describe('Admin > Grants table', () => {
  it('shows a Granted or Grant cell per person and class, with the class counts', async () => {
    await open();
    const table = screen.getByRole('table');
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual([
      'Person',
      'Role',
      'Revenue 1',
      'CRM personal data 1',
      'Private recordings 0',
      'Analytics personal data 1',
      'Secrets 0',
    ]);
    expect(screen.getByRole('button', { name: GRANTED })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Grant Revenue to Tom Becker' })).toBeVisible();
    expect(screen.getByText('(you)')).toBeVisible();
    expect(screen.getByText('3 grants', { exact: false })).toBeVisible();
    expect(
      screen.getByText('Stored secrets and credentials. Agents never get this class.'),
    ).toBeVisible();
  });

  it('draws Granted as one 22px rounded control with a green dot, as the mockup does', async () => {
    const cell = await open();
    // Mockup `.ag-cell.on`: the control itself is the chip, in the foreground colour; there is no
    // status pill nested inside it.
    expect(cell.querySelector('[data-slot="pill"]')).toBeNull();
    expect(cell).toHaveTextContent(/^Granted$/);
    expect(cell).toHaveClass('h-[22px]', 'rounded-full', 'bg-sunken', 'text-fg');
    expect(cell).not.toHaveClass('text-fg-3');
    const dots = cell.querySelectorAll('[aria-hidden="true"]');
    expect(dots).toHaveLength(1);
    expect(dots[0]).toHaveClass('size-1.5', 'rounded-full', 'bg-good');
  });
});

describe('Grant dialog', () => {
  it('asks for a reason and sends nothing while it is empty', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Grant Revenue to Tom Becker' }));
    const dialog = await screen.findByRole('dialog', { name: 'Grant Revenue to Tom Becker' });
    await user.click(within(dialog).getByRole('button', { name: 'Grant' }));
    expect(await within(dialog).findByText('Enter a reason.')).toBeVisible();
    expect(writes()).toHaveLength(0);
  });

  it('sends one POST with an Idempotency-Key, then the cell reads Granted', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Grant Revenue to Tom Becker' }));
    const dialog = await screen.findByRole('dialog', { name: 'Grant Revenue to Tom Becker' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Reason' }), 'Reviews renewals');
    await user.click(within(dialog).getByRole('button', { name: 'Grant' }));
    expect(
      await screen.findByRole('button', {
        name: 'Revenue for Tom Becker: granted. Details and revoke',
      }),
    ).toBeVisible();
    const posts = writes();
    expect(posts).toHaveLength(1);
    expect(posts[0]?.method).toBe('POST');
    expect(new URL(posts[0]?.url ?? '').pathname).toBe('/api/v1/admin/grants');
    expect(posts[0]?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(JSON.parse(posts[0]?.body ?? '')).toEqual({
      user_id: mockState.users[1]?.id,
      data_class: 'revenue',
      reason: 'Reviews renewals',
    });
  });

  it('says so on your own row and names the grant to yourself', async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole('button', { name: 'Grant Private recordings to Maya Lind' }));
    const dialog = await screen.findByRole('dialog', {
      name: 'Grant Private recordings to yourself',
    });
    expect(
      within(dialog).getByText(
        'Admins see a data class only through a grant, like everyone else. The grant is recorded in Audit under your name.',
      ),
    ).toBeVisible();
  });

  it('shows the Confirm it’s you prompt and changes nothing when the sign-in is too old', async () => {
    const user = userEvent.setup();
    await open();
    mockState.stepUpRequired = true;
    await user.click(screen.getByRole('button', { name: 'Grant Revenue to Tom Becker' }));
    const dialog = await screen.findByRole('dialog', { name: 'Grant Revenue to Tom Becker' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Reason' }), 'Reviews renewals');
    await user.click(within(dialog).getByRole('button', { name: 'Grant' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(screen.getByRole('button', { name: 'Grant Revenue to Tom Becker' })).toBeVisible();
    expect(mockState.grants.some((g) => g.user_id === mockState.users[1]?.id)).toBe(false);
  });

  it('still updates the table when the dialog is closed before the grant answers', async () => {
    const user = userEvent.setup();
    const release = holdWrites('post', '/api/v1/admin/grants');
    await open();
    await user.click(screen.getByRole('button', { name: 'Grant Revenue to Tom Becker' }));
    const dialog = await screen.findByRole('dialog', { name: 'Grant Revenue to Tom Becker' });
    await user.type(within(dialog).getByRole('textbox', { name: 'Reason' }), 'Reviews renewals');
    await user.click(within(dialog).getByRole('button', { name: 'Grant' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    release();
    expect(
      await screen.findByRole('button', {
        name: 'Revenue for Tom Becker: granted. Details and revoke',
      }),
    ).toBeVisible();
  });
});

describe('Granted dialog', () => {
  it('shows who granted it and why, and Revoke sends PATCH revoked true', async () => {
    const user = userEvent.setup();
    const cell = await open();
    await user.click(cell);
    const dialog = await screen.findByRole('dialog', { name: 'Revenue for you' });
    expect(within(dialog).getByText(/Maya Lind/)).toBeVisible();
    expect(within(dialog).getByText('Monthly revenue review')).toBeVisible();
    expect(within(dialog).getByText('Never')).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Revoke' }));
    expect(await screen.findByRole('button', { name: 'Grant Revenue to Maya Lind' })).toBeVisible();
    const patches = writes();
    expect(patches).toHaveLength(1);
    expect(patches[0]?.method).toBe('PATCH');
    expect(new URL(patches[0]?.url ?? '').pathname).toMatch(/^\/api\/v1\/admin\/grants\/[^/]+$/);
    expect(patches[0]?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(JSON.parse(patches[0]?.body ?? '')).toEqual({ revoked: true });
  });

  it('still updates the table when the dialog is closed before the revoke answers', async () => {
    const user = userEvent.setup();
    const release = holdWrites('patch', '/api/v1/admin/grants/:id');
    const cell = await open();
    await user.click(cell);
    const dialog = await screen.findByRole('dialog', { name: 'Revenue for you' });
    await user.click(within(dialog).getByRole('button', { name: 'Revoke' }));
    await waitFor(() => {
      expect(writes()).toHaveLength(1);
    });
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    release();
    expect(await screen.findByRole('button', { name: 'Grant Revenue to Maya Lind' })).toBeVisible();
  });
});
