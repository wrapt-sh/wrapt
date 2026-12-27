import { afterEach, describe, expect, it, vi } from 'vitest';
import { RECENT_KEY } from '@/shell/prefs';
import { createSessionStore, registerClearHook } from '@/data/session';
import { createFakeLocation } from './location';
import type { DeviceSubscription, PushBrowser } from '@/data/push-browser';
import { signOut } from './sign-out';

afterEach(() => {
  vi.useRealTimers();
  document.body.replaceChildren();
  localStorage.clear();
});

function signedInSession() {
  const session = createSessionStore();
  session.getState().setSession({ csrfToken: 'csrf-abc', userId: 'u1', role: 'member' });
  return session;
}

describe('signOut (D6)', () => {
  it('clears client state, then submits a POST form to /auth/logout with the csrf field', async () => {
    localStorage.setItem(RECENT_KEY, '{"user":"u1","refs":["T-1"]}');
    const session = signedInSession();
    const hook = vi.fn();
    const off = registerClearHook(hook);
    const submitted: HTMLFormElement[] = [];
    const location = createFakeLocation('/');
    await signOut({
      session,
      location,
      mock: false,
      submitForm: (form) => {
        // State is already cleared when the form goes out.
        expect(localStorage.getItem(RECENT_KEY)).toBeNull();
        expect(hook).toHaveBeenCalled();
        submitted.push(form);
      },
    });
    off();
    expect(submitted).toHaveLength(1);
    const form = submitted[0];
    expect(form?.method).toBe('post');
    expect(form?.getAttribute('action')).toBe('/auth/logout');
    expect(form?.querySelector<HTMLInputElement>('input[name="csrf"]')?.value).toBe('csrf-abc');
    expect(session.getState().csrfToken).toBeUndefined();
    expect(location.navigations).toEqual([]);
  });

  it('in mock mode posts with fetch and the CSRF header, then goes to /auth/login', async () => {
    const session = signedInSession();
    const fetchMock = vi.fn(() => Promise.resolve(new Response(null, { status: 204 })));
    const location = createFakeLocation('/settings');
    const submitForm = vi.fn();
    await signOut({ session, location, mock: true, fetch: fetchMock, submitForm });
    expect(fetchMock).toHaveBeenCalledWith(
      '/auth/logout',
      expect.objectContaining({ method: 'POST', headers: { 'X-CSRF-Token': 'csrf-abc' } }),
    );
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/login' }]);
    expect(submitForm).not.toHaveBeenCalled();
  });

  it('in mock mode still goes to the sign-in page when the request fails', async () => {
    const location = createFakeLocation('/');
    await signOut({
      session: signedInSession(),
      location,
      mock: true,
      fetch: () => Promise.reject(new TypeError('x')),
    });
    expect(location.navigations).toEqual([{ kind: 'assign', url: '/auth/login' }]);
  });

  describe('push (OS3f)', () => {
    const device: DeviceSubscription = {
      endpoint: 'https://push.example/send/abc',
      p256dh: 'p',
      auth: 'a',
      applicationServerKey: null,
    };
    function fakePush(over: Partial<PushBrowser> = {}, calls: string[] = []): PushBrowser {
      return {
        supported: () => true,
        isIos: () => false,
        isStandalone: () => false,
        permission: () => 'granted',
        requestPermission: () => Promise.resolve('granted'),
        current: () => Promise.resolve(device),
        subscribe: () => Promise.resolve(device),
        unsubscribe: () => {
          calls.push('unsubscribe');
          return Promise.resolve();
        },
        userAgent: () => 'test',
        ...over,
      };
    }

    it('removes this device on the server with the CSRF token, unsubscribes, then logs out', async () => {
      const calls: string[] = [];
      const fetchMock = vi.fn((input: string | URL | Request) => {
        const url =
          typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        calls.push(`fetch ${url}`);
        return Promise.resolve(new Response(null, { status: 204 }));
      });
      await signOut({
        session: signedInSession(),
        location: createFakeLocation('/'),
        mock: false,
        fetch: fetchMock as unknown as typeof fetch,
        push: fakePush({}, calls),
        submitForm: () => calls.push('logout'),
      });
      expect(calls).toEqual([
        'fetch /api/v1/me/push-subscriptions:remove',
        'unsubscribe',
        'logout',
      ]);
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/v1/me/push-subscriptions:remove',
        expect.objectContaining({
          method: 'POST',
          headers: expect.objectContaining({ 'X-CSRF-Token': 'csrf-abc' }) as unknown,
          body: JSON.stringify({ endpoint: device.endpoint }),
        }),
      );
    });

    it('unsubscribes the browser and logs out even when the server removal never answers', async () => {
      vi.useFakeTimers();
      const calls: string[] = [];
      const done = signOut({
        session: signedInSession(),
        location: createFakeLocation('/'),
        mock: false,
        fetch: (() => new Promise<Response>(() => undefined)) as unknown as typeof fetch,
        push: fakePush({}, calls),
        submitForm: () => calls.push('logout'),
      });
      await vi.advanceTimersByTimeAsync(5000);
      await done;
      expect(calls).toContain('unsubscribe');
      expect(calls.at(-1)).toBe('logout');
    });

    it('still logs out when the server call or the unsubscribe throws', async () => {
      const calls: string[] = [];
      await signOut({
        session: signedInSession(),
        location: createFakeLocation('/'),
        mock: false,
        fetch: () => Promise.reject(new TypeError('offline')),
        push: fakePush({
          unsubscribe: () => Promise.reject(new Error('boom')),
        }),
        submitForm: () => calls.push('logout'),
      });
      expect(calls).toEqual(['logout']);
    });

    it('still logs out when reading the subscription throws', async () => {
      const calls: string[] = [];
      await signOut({
        session: signedInSession(),
        location: createFakeLocation('/'),
        mock: false,
        push: fakePush({ current: () => Promise.reject(new Error('boom')) }),
        submitForm: () => calls.push('logout'),
      });
      expect(calls).toEqual(['logout']);
    });

    it('does nothing about push when unsupported or not subscribed', async () => {
      const fetchMock = vi.fn(() => Promise.resolve(new Response(null, { status: 204 })));
      const submitForm = vi.fn();
      await signOut({
        session: signedInSession(),
        mock: false,
        fetch: fetchMock,
        push: fakePush({ supported: () => false }),
        submitForm,
      });
      await signOut({
        session: signedInSession(),
        mock: false,
        fetch: fetchMock,
        push: fakePush({ current: () => Promise.resolve(null) }),
        submitForm,
      });
      expect(fetchMock).not.toHaveBeenCalled();
      expect(submitForm).toHaveBeenCalledTimes(2);
    });
  });
});
