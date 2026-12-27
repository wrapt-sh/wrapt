import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { MAIL_COPY, TEST_FAILURE } from '@/shell/mail-delivery/copy';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

const server = setupServer(...handlers);
let signed: MockSignedIn;
const seen: { method: string; path: string; body: string }[] = [];
const calls = (method: string, path: string) =>
  seen.filter((r) => r.method === method && r.path === path);
const SECRET = 'correct horse battery staple';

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

const mount = (role: 'admin' | 'member' = 'admin') =>
  renderShell('/admin/email', { role, api: signed.api });
const mail = () => mockState.setup.mail;

describe('Admin › Email delivery', () => {
  it('lists the section after Plugins and shows the form, off by default', async () => {
    await mount();
    expect(await screen.findByRole('heading', { level: 2, name: 'Email delivery' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Email delivery' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(await screen.findByText(MAIL_COPY.offNote)).toBeVisible();
    expect(screen.getByRole('group', { name: 'Send mail with' })).toBeVisible();
  });

  it('shows a member no section and asks the API for nothing', async () => {
    await mount('member');
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(calls('GET', '/api/v1/admin/mail')).toHaveLength(0);
  });

  it('saves SMTP and a password, then shows Saved, never a value', async () => {
    await mount();
    await userEvent.click(await screen.findByRole('button', { name: 'SMTP' }));
    await userEvent.type(screen.getByLabelText('SMTP host'), 'smtp.wrapt.example');
    await userEvent.type(screen.getByLabelText('From address'), 'mailer@wrapt.example');
    await userEvent.type(screen.getByLabelText('Username'), 'mailer@wrapt.example');
    await userEvent.type(screen.getByLabelText('Password'), SECRET);
    await userEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('button', { name: 'Replace' })).toBeVisible();
    const patches = calls('PATCH', '/api/v1/admin/mail');
    expect(patches).toHaveLength(1);
    expect(JSON.parse(patches[0]?.body ?? '{}')).toMatchObject({
      expected_version: 1,
      transport: 'smtp',
      smtp_password: SECRET,
    });
    expect(document.body.innerHTML).not.toContain(SECRET);
    expect(mail()).toMatchObject({ source: 'settings', version: 2 });
    // A second save of another field sends no password.
    await userEvent.type(screen.getByLabelText('From name'), 'Wrapt');
    await userEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(calls('PATCH', '/api/v1/admin/mail')).toHaveLength(2);
    });
    expect(calls('PATCH', '/api/v1/admin/mail')[1]?.body).not.toContain('smtp_password');
  });

  it('clearing the username removes the authentication: the password is cleared in the same save', async () => {
    Object.assign(mail(), {
      source: 'settings',
      transport: 'smtp',
      from_address: 'mailer@wrapt.example',
      vault: true,
      smtp: {
        host: 'smtp.wrapt.example',
        port: 587,
        tls: 'starttls',
        username: 'mailer@wrapt.example',
        passwordSet: true,
      },
    });
    await mount();
    await userEvent.clear(await screen.findByLabelText('Username'));
    await userEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(calls('PATCH', '/api/v1/admin/mail')).toHaveLength(1);
    });
    const body = JSON.parse(calls('PATCH', '/api/v1/admin/mail')[0]?.body ?? '{}') as Record<
      string,
      unknown
    >;
    expect(body).toMatchObject({ clear_smtp_password: true });
    expect(body).not.toHaveProperty('smtp_password');
    await waitFor(() => {
      expect(mail().smtp).toMatchObject({ username: null, passwordSet: false });
    });
    expect(mail().version).toBe(2);
  });

  it('sends a test message to the administrator and shows Sent', async () => {
    Object.assign(mail(), {
      source: 'settings',
      transport: 'smtp',
      from_address: 'mailer@wrapt.example',
      smtp: {
        host: 'smtp.wrapt.example',
        port: 587,
        tls: 'starttls',
        username: null,
        passwordSet: false,
      },
    });
    await mount();
    await userEvent.click(await screen.findByRole('button', { name: 'Send me a test message' }));
    expect(await screen.findByText('Sent')).toBeVisible();
    expect(calls('POST', '/api/v1/admin/mail:test')[0]?.body).toBe('');
  });

  it('says in words why a test message failed', async () => {
    Object.assign(mail(), {
      source: 'settings',
      transport: 'smtp',
      from_address: 'mailer@wrapt.example',
      testCode: 'auth_failed',
      smtp: {
        host: 'smtp.wrapt.example',
        port: 587,
        tls: 'starttls',
        username: null,
        passwordSet: false,
      },
    });
    await mount();
    await userEvent.click(await screen.findByRole('button', { name: 'Send me a test message' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(TEST_FAILURE.auth_failed);
  });

  it('shows mail set in the server configuration read-only', async () => {
    Object.assign(mail(), { source: 'config', transport: 'smtp' });
    Object.assign(mail().smtp, {
      host: 'smtp.wrapt.example',
      username: 'mailer@wrapt.example',
    });
    await mount();
    expect(await screen.findByText(MAIL_COPY.configTitle)).toBeVisible();
    expect(screen.queryAllByRole('textbox')).toEqual([]);
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
  });

  it('names the vault variable and hides the password field when the server has no key', async () => {
    Object.assign(mail(), { vault: false, source: 'settings', transport: 'smtp' });
    await mount();
    expect(await screen.findByText(/WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY=/)).toBeVisible();
    expect(screen.queryByLabelText('Password')).toBeNull();
  });

  it('asks for a recent sign-in when saving needs one', async () => {
    mockState.stepUpRequired = true;
    await mount();
    await userEvent.click(await screen.findByRole('button', { name: 'Amazon SES' }));
    await userEvent.type(screen.getByLabelText('Region'), 'eu-west-1');
    await userEvent.type(screen.getByLabelText('From address'), 'mailer@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByText("Confirm it's you")).toBeVisible();
    expect(mail().version).toBe(1);
  });

  it('a stale save loads the latest and says so', async () => {
    await mount();
    await userEvent.click(await screen.findByRole('button', { name: 'Amazon SES' }));
    await userEvent.type(screen.getByLabelText('Region'), 'eu-west-1');
    await userEvent.type(screen.getByLabelText('From address'), 'mailer@wrapt.example');
    // Someone else saved first.
    mail().version = 5;
    await userEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByText(MAIL_COPY.stale)).toBeVisible();
    expect(mail().version).toBe(5);
  });
});
