import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { getDataLayer, setDataLayer } from '@/data/current';
import { setPushBrowser, type DeviceSubscription, type PushBrowser } from '@/data/push-browser';
import { handlers } from '@/mocks/handlers';
import { problem } from '@/mocks/http';
import { MOCK_VAPID_KEY, mockState, resetMockState } from '@/mocks/state';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { renderShell, signInMock } from '@/shell/states/test-harness';

const server = setupServer(...handlers);
let signed: ReturnType<typeof signInMock>;
const posts: unknown[] = [];
const removes: unknown[] = [];
const patches: unknown[] = [];

interface Fake extends PushBrowser {
  calls: string[];
  device: DeviceSubscription | null;
  perm: NotificationPermission;
  ios: boolean;
  standalone: boolean;
  isSupported: boolean;
  grant: NotificationPermission;
  failUnsubscribe: boolean;
}

function fake(over: Partial<Fake> = {}): Fake {
  const f: Fake = {
    calls: [],
    device: null,
    perm: 'default',
    ios: false,
    standalone: false,
    isSupported: true,
    grant: 'granted',
    failUnsubscribe: false,
    supported: () => f.isSupported,
    isIos: () => f.ios,
    isStandalone: () => f.standalone,
    permission: () => f.perm,
    requestPermission: () => {
      f.calls.push('permission');
      f.perm = f.grant;
      return Promise.resolve(f.grant);
    },
    current: () => Promise.resolve(f.device),
    subscribe: (key) => {
      f.calls.push(`subscribe ${key}`);
      f.device = {
        endpoint: 'https://push.example/send/device-1',
        p256dh: 'p256dh-key',
        auth: 'auth-secret',
        applicationServerKey: key,
      };
      return Promise.resolve(f.device);
    },
    unsubscribe: () => {
      f.calls.push('unsubscribe');
      if (f.failUnsubscribe) return Promise.reject(new Error('boom'));
      f.device = null;
      return Promise.resolve();
    },
    userAgent: () => 'Mozilla/5.0 (X11; Linux x86_64; rv:130.0) Gecko/20100101 Firefox/130.0',
    ...over,
  };
  return f;
}

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', async ({ request }) => {
    const path = new URL(request.url).pathname;
    if (request.method === 'POST' && path === '/api/v1/me/push-subscriptions')
      posts.push(await request.clone().json());
    if (request.method === 'POST' && path === '/api/v1/me/push-subscriptions:remove')
      removes.push(await request.clone().json());
    if (request.method === 'PATCH' && path === '/api/v1/me/push-config')
      patches.push(await request.clone().json());
  });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  localStorage.clear();
  resetMockState();
  signed = signInMock();
  posts.length = 0;
  removes.length = 0;
  patches.length = 0;
});
afterEach(() => {
  setPushBrowser();
  getDataLayer().dispose();
  getDataLayer().queryClient.clear();
  setDataLayer(undefined);
  server.resetHandlers();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
});
const open = () => renderShell('/settings/notifications', { api: signed.api });

describe('Settings › Notifications › Push (OS3f)', () => {
  it('Enable asks permission, subscribes with the instance key and registers the device', async () => {
    const browser = fake();
    setPushBrowser(browser);
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Enable' }));
    await screen.findByRole('button', { name: 'Disable' });
    expect(browser.calls).toEqual(['permission', `subscribe ${MOCK_VAPID_KEY}`]);
    expect(posts).toEqual([
      {
        endpoint: 'https://push.example/send/device-1',
        p256dh: 'p256dh-key',
        auth: 'auth-secret',
        user_agent: 'Firefox on Linux',
        vapid_public_key: MOCK_VAPID_KEY,
      },
    ]);
    expect(mockState.push.subscriptions).toHaveLength(1);
    expect(screen.getByText('On')).toBeVisible();
  });

  it('Disable removes the device on the server and unsubscribes the browser', async () => {
    const browser = fake({
      perm: 'granted',
      device: {
        endpoint: 'https://push.example/send/device-1',
        p256dh: 'p',
        auth: 'a',
        applicationServerKey: MOCK_VAPID_KEY,
      },
    });
    setPushBrowser(browser);
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Disable' }));
    await screen.findByRole('button', { name: 'Enable' });
    expect(removes).toEqual([{ endpoint: 'https://push.example/send/device-1' }]);
    expect(browser.calls).toEqual(['unsubscribe']);
  });

  it('a denied permission shows the blocked state and no button', async () => {
    setPushBrowser(fake({ perm: 'denied' }));
    await open();
    expect(await screen.findByText(/Blocked in browser settings/)).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Enable' })).toBeNull();
  });

  it('declining the permission prompt leaves push off and registers nothing', async () => {
    const browser = fake({ grant: 'denied' });
    setPushBrowser(browser);
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Enable' }));
    expect(await screen.findByText(/Blocked in browser settings/)).toBeVisible();
    expect(posts).toEqual([]);
  });

  it('an unsupported browser explains it and offers no button', async () => {
    setPushBrowser(fake({ isSupported: false }));
    await open();
    expect(await screen.findByText('This browser cannot show push notifications.')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Enable' })).toBeNull();
  });

  it('on iOS outside the installed app it asks for the Home Screen first', async () => {
    setPushBrowser(fake({ ios: true, standalone: false, isSupported: false }));
    await open();
    expect(
      await screen.findByText(
        'Add Wrapt to your Home Screen first, then open it from there to turn on notifications.',
      ),
    ).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Enable' })).toBeNull();
  });

  it('on iOS in the installed app Enable works', async () => {
    setPushBrowser(fake({ ios: true, standalone: true }));
    await open();
    expect(await screen.findByRole('button', { name: 'Enable' })).toBeVisible();
  });

  it('subscribes again when the server answers 409 push.key_changed', async () => {
    const browser = fake();
    setPushBrowser(browser);
    mockState.push.failNextWithKeyChanged = true;
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Enable' }));
    await screen.findByRole('button', { name: 'Disable' });
    expect(browser.calls).toEqual([
      'permission',
      `subscribe ${MOCK_VAPID_KEY}`,
      'unsubscribe',
      `subscribe ${MOCK_VAPID_KEY}`,
    ]);
    expect(mockState.push.subscriptions).toHaveLength(1);
  });

  it('replaces a subscription made with another key when settings open', async () => {
    const browser = fake({
      perm: 'granted',
      device: {
        endpoint: 'https://push.example/send/old',
        p256dh: 'p',
        auth: 'a',
        applicationServerKey: 'OLDKEY',
      },
    });
    setPushBrowser(browser);
    await open();
    await waitFor(() => {
      expect(browser.calls).toEqual(['unsubscribe', `subscribe ${MOCK_VAPID_KEY}`]);
    });
    await waitFor(() => {
      expect(posts).toHaveLength(1);
    });
    expect(posts[0]).toMatchObject({ vapid_public_key: MOCK_VAPID_KEY });
  });

  it('shows the failure and stays off when subscribing throws', async () => {
    setPushBrowser(
      fake({
        subscribe: () => Promise.reject(new Error('push service unreachable')),
      }),
    );
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Enable' }));
    expect(await screen.findByRole('alert')).toHaveTextContent("Couldn't turn on push.");
    expect(screen.getByRole('button', { name: 'Enable' })).toBeVisible();
  });

  it('rolls back the new browser subscription when the registration fails', async () => {
    const browser = fake();
    setPushBrowser(browser);
    server.use(
      http.post('/api/v1/me/push-subscriptions', () =>
        problem(422, 'validation_failed', 'The device was refused'),
      ),
    );
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Enable' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/Couldn't turn on push/);
    expect(browser.calls).toEqual(['permission', `subscribe ${MOCK_VAPID_KEY}`, 'unsubscribe']);
    expect(browser.device).toBeNull();
    expect(await screen.findByRole('button', { name: 'Enable' })).toBeVisible();
    expect(screen.getByText('Off')).toBeVisible();
  });

  it('rolls back when the registration after a 409 retry fails too', async () => {
    const browser = fake();
    setPushBrowser(browser);
    let posted = 0;
    server.use(
      http.post('/api/v1/me/push-subscriptions', () => {
        posted += 1;
        return posted === 1
          ? problem(409, 'push.key_changed', 'The push key changed')
          : problem(422, 'validation_failed', 'The device was refused');
      }),
    );
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Enable' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/Couldn't turn on push/);
    expect(posted).toBe(2);
    expect(browser.device).toBeNull();
    expect(browser.calls.at(-1)).toBe('unsubscribe');
    expect(screen.getByText('Off')).toBeVisible();
  });

  it('keeps a subscription it did not create when the registration fails', async () => {
    const existing: DeviceSubscription = {
      endpoint: 'https://push.example/send/device-1',
      p256dh: 'p',
      auth: 'a',
      applicationServerKey: MOCK_VAPID_KEY,
    };
    // Permission is not granted yet, so the row offers Enable; the browser already holds this
    // subscription and hands it back.
    const browser = fake({ device: existing });
    browser.subscribe = (key) => {
      browser.calls.push(`subscribe ${key}`);
      return Promise.resolve(existing);
    };
    setPushBrowser(browser);
    server.use(
      http.post('/api/v1/me/push-subscriptions', () =>
        problem(422, 'validation_failed', 'The device was refused'),
      ),
    );
    await open();
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Enable' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/Couldn't turn on push/);
    expect(browser.calls).toEqual(['permission', `subscribe ${MOCK_VAPID_KEY}`]);
    expect(browser.device).toBe(existing);
  });

  it('the title setting patches generic or item and shows the saved value', async () => {
    setPushBrowser(fake());
    await open();
    const user = userEvent.setup();
    const select = await screen.findByRole('combobox', { name: 'Push title' });
    await waitFor(() => {
      expect(select).toHaveTextContent('Generic (Wrapt)');
    });
    await user.click(select);
    await user.click(await screen.findByRole('option', { name: 'Item title' }));
    await waitFor(() => {
      expect(patches).toEqual([{ title: 'item' }]);
    });
    await waitFor(() => {
      expect(screen.getByRole('combobox', { name: 'Push title' })).toHaveTextContent('Item title');
    });
    expect(mockState.push.title).toBe('item');
  });

  it('never shows the endpoint, keys or an id', async () => {
    setPushBrowser(fake());
    await open();
    await screen.findByRole('button', { name: 'Enable' });
    await userEvent.setup().click(screen.getByRole('button', { name: 'Enable' }));
    await screen.findByRole('button', { name: 'Disable' });
    expect(document.body.textContent).not.toMatch(/push\.example|auth-secret|p256dh-key|0192f3a0/);
  });

  it('keeps the other settings working (route handler is still served)', async () => {
    server.use(http.get('/api/v1/me/push-config', () => new HttpResponse(null, { status: 403 })));
    setPushBrowser(fake());
    await open();
    expect(await screen.findByRole('table', { name: 'Notification preferences' })).toBeVisible();
  });
});
