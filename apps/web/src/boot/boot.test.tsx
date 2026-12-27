import type { Bootstrap } from '@wrapt/api-client/platform';
import { ApiError } from '@wrapt/api-client/query';
import { THEME_STORAGE_KEY } from '@wrapt/ui';
import { createMemoryHistory } from '@tanstack/react-router';
import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { deferred } from '@/test/data-layer';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createStubApi } from '@/data/api';
import { getDataLayer } from '@/data/current';
import { createMemoryStore, PERSIST_KEY } from '@/data/persistence';
import { sessionStore } from '@/data/session';
import { clearMoveRefusal } from '@/shell/move/refusal';
import { RECENT_KEY } from '@/shell/prefs';
import { mockBootstrap } from '@/shell/mocks/user';
import { createStatusStore } from '@/shell/system/status-store';
import { createVersionStore } from '@/shell/system/version-store';
import { boot, type BootHandle } from './boot';
import { createFakeLocation } from './location';

// The sign-in pages load through `import()`. A getter that throws makes that import reject, the
// way a chunk that left the server does; the flag is reset after each test.
const chunk = vi.hoisted(() => ({ failPublicApp: false, failConfirmPage: false }));
vi.mock('@/shell/onboarding/public/PublicApp', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return {
    ...actual,
    get PublicApp() {
      if (chunk.failPublicApp) throw new Error('Failed to fetch dynamically imported module');
      return actual.PublicApp;
    },
  };
});
vi.mock('@/shell/onboarding/public/PasskeyConfirmPage', async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return {
    ...actual,
    get PasskeyConfirmPage() {
      if (chunk.failConfirmPage) throw new Error('Failed to fetch dynamically imported module');
      return actual.PasskeyConfirmPage;
    },
  };
});

const bootstrap: Bootstrap = {
  ...mockBootstrap,
  csrf_token: 'csrf-from-bootstrap',
  environment: { name: 'staging', data_mode: 'sample' },
  release: { version: '2026.10.23', min_client_version: '2026.10.01' },
};

let handle: BootHandle | undefined;
let container: HTMLElement;

beforeEach(() => {
  localStorage.clear();
  document.documentElement.removeAttribute('data-theme');
  container = document.createElement('div');
  document.body.append(container);
});
afterEach(() => {
  chunk.failPublicApp = false;
  chunk.failConfirmPage = false;
  clearMoveRefusal();
  handle?.unmount();
  handle = undefined;
  container.remove();
  sessionStore.getState().reset();
});

function start(
  getBootstrap: () => Promise<Bootstrap>,
  url = '/',
  extra: Partial<Parameters<typeof boot>[0]> = {},
) {
  const location = createFakeLocation(url);
  const version = createVersionStore('2026.10.23');
  const status = createStatusStore();
  const promise = boot({
    container,
    location,
    api: createStubApi({ getBootstrap }),
    history: createMemoryHistory({ initialEntries: [url] }),
    version,
    status,
    ...extra,
  });
  return { location, version, status, promise };
}

describe('boot: a moved or receiving Wrapt (OV4f)', () => {
  const problem = (status: number, code: string, extra: object) => ({
    type: `https://wrapt.example/problems/${code}`,
    title: code,
    status,
    code,
    ...extra,
  });

  it('a 410 moved bootstrap renders the moved page with the new address, and no app', async () => {
    const { promise } = start(() =>
      Promise.reject(
        new ApiError({
          kind: 'validation',
          status: 410,
          code: 'moved',
          problem: problem(410, 'moved', { moved_to: 'https://wrapt.northwind.example' }),
        }),
      ),
    );
    handle = await promise;
    expect(await screen.findByRole('heading', { name: 'Wrapt has moved' })).toBeVisible();
    expect(screen.getByText(/now runs at https:\/\/wrapt\.northwind\.example/)).toBeVisible();
    expect(
      screen.getByRole('link', { name: 'Open https://wrapt.northwind.example' }),
    ).toHaveAttribute('href', 'https://wrapt.northwind.example');
    expect(handle.app).toBeUndefined();
  });

  it('passes the deletion date and the confirmation from the 410 to the page', async () => {
    const { promise } = start(() =>
      Promise.reject(
        new ApiError({
          kind: 'validation',
          status: 410,
          code: 'moved',
          problem: problem(410, 'moved', {
            moved_to: 'https://wrapt.northwind.example',
            fallback_delete_at: '2026-11-19T08:10:00Z',
            commit_acked: false,
          }),
        }),
      ),
    );
    handle = await promise;
    expect(await screen.findByText('The new server has not confirmed the move yet.')).toBeVisible();
    expect(screen.getByText(/deleted on 19 Nov 2026/, { selector: 'span' })).toBeVisible();
  });

  it('never links to an address that is not http or https', async () => {
    const { promise } = start(() =>
      Promise.reject(
        new ApiError({
          kind: 'validation',
          status: 410,
          code: 'moved',
          problem: problem(410, 'moved', { moved_to: 'javascript:alert(1)' }),
        }),
      ),
    );
    handle = await promise;
    expect(await screen.findByRole('heading', { name: 'Wrapt has moved' })).toBeVisible();
    expect(screen.queryByRole('link')).not.toBeInTheDocument();
  });

  it('a 503 receiving bootstrap renders the receiving page, which polls the anonymous status', async () => {
    const status = vi.fn(() =>
      Promise.resolve(new Response(JSON.stringify({ state: 'restoring' }), { status: 200 })),
    );
    vi.stubGlobal('fetch', status);
    try {
      const { promise } = start(() =>
        Promise.reject(
          new ApiError({
            kind: 'server',
            status: 503,
            code: 'service_unavailable',
            problem: problem(503, 'service_unavailable', { reason: 'receiving' }),
          }),
        ),
      );
      handle = await promise;
      expect(
        await screen.findByRole('heading', { name: 'This Wrapt is receiving a move' }),
      ).toBeVisible();
      await waitFor(() => {
        expect(status).toHaveBeenCalledWith(
          '/api/move/v1/status',
          expect.objectContaining({ cache: 'no-store' }),
        );
      });
      await waitFor(() => {
        expect(screen.getByRole('heading', { name: /^Restoring/ }).closest('li')).toHaveAttribute(
          'data-status',
          'running',
        );
      });
      expect(handle.app).toBeUndefined();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('the sign-in page of a moved Wrapt (410 on /auth/options) shows the moved page', async () => {
    const location = createFakeLocation('/login');
    handle = await boot({
      container,
      location,
      fetch: () =>
        Promise.resolve(
          new Response(
            JSON.stringify(problem(410, 'moved', { moved_to: 'https://wrapt.northwind.example' })),
            { status: 410, headers: { 'Content-Type': 'application/problem+json' } },
          ),
        ),
      history: createMemoryHistory({ initialEntries: ['/login'] }),
      version: createVersionStore('2026.10.23'),
      status: createStatusStore(),
    });
    expect(await screen.findByRole('heading', { name: 'Wrapt has moved' })).toBeVisible();
  });

  it('any other failure keeps the boot error screen', async () => {
    const { promise } = start(() =>
      Promise.reject(
        new ApiError({
          kind: 'server',
          status: 503,
          problem: problem(503, 'service_unavailable', { reason: 'moving' }),
        }),
      ),
    );
    handle = await promise;
    expect(await screen.findByText('Wrapt could not start')).toBeVisible();
  });
});

describe('boot (plan 4.3)', () => {
  it('redirects to sign-in with the return path on a 401 and renders nothing', async () => {
    const { location, promise } = start(
      () => Promise.reject(new ApiError({ kind: 'unauthenticated', status: 401 })),
      '/inbox/mentions?x=1#top',
    );
    handle = await promise;
    expect(location.navigations).toEqual([
      {
        kind: 'replace',
        url: `/auth/login?return=${encodeURIComponent('/inbox/mentions?x=1#top')}`,
      },
    ]);
    expect(container).toBeEmptyDOMElement();
    expect(handle.app).toBeUndefined();
  });

  it('M5: a cold-start 401 empties the previous session storage before it redirects', async () => {
    localStorage.setItem(RECENT_KEY, JSON.stringify({ user: 'u-old', refs: ['T-1'] }));
    const clientStore = createMemoryStore();
    await clientStore.set(PERSIST_KEY, { client: { buster: 'r:u-old' } });
    const gate = deferred<undefined>();
    const del = clientStore.del;
    clientStore.del = async (key) => {
      await gate.promise;
      await del(key);
    };
    const location = createFakeLocation('/tasks');
    const promise = boot({
      container,
      location,
      clientStore,
      fetch: () => Promise.resolve(new Response('{}', { status: 401 })),
      history: createMemoryHistory({ initialEntries: ['/tasks'] }),
      version: createVersionStore('2026.10.23'),
      status: createStatusStore(),
    });
    // The cleanup is awaited: while the store delete is pending nothing has navigated.
    await new Promise((r) => setTimeout(r, 20));
    expect(location.navigations).toEqual([]);
    gate.resolve(undefined);
    handle = await promise;
    expect(location.navigations).toHaveLength(1);
    expect(clientStore.dump().has(PERSIST_KEY)).toBe(false);
    expect(localStorage.getItem(RECENT_KEY)).toBeNull();
  });

  it('shows BootError on a server failure and Retry runs the sequence again', async () => {
    const getBootstrap = vi
      .fn<() => Promise<Bootstrap>>()
      .mockRejectedValueOnce(new ApiError({ kind: 'server', status: 503 }))
      .mockResolvedValue(bootstrap);
    const { promise } = start(getBootstrap);
    handle = await promise;
    expect(await screen.findByRole('alert')).toHaveTextContent('having a problem');
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('button', { name: /^Account menu/ })).toBeInTheDocument();
    expect(getBootstrap).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('alert', { name: /could not start/i })).toBeNull();
  });

  it('renders OutdatedClient, and no app, when the client is older than min_client_version', async () => {
    const getBootstrap = vi.fn(() =>
      Promise.resolve({
        ...bootstrap,
        release: { version: '2026.10.23', min_client_version: '2026.10.20' },
      }),
    );
    const location = createFakeLocation('/settings');
    const promise = boot({
      container,
      location,
      api: createStubApi({ getBootstrap }),
      history: createMemoryHistory({ initialEntries: ['/settings'] }),
      version: createVersionStore('2026.10.01'),
      status: createStatusStore(),
    });
    handle = await promise;
    expect(await screen.findByRole('alertdialog', { name: 'Reload to continue' })).toBeVisible();
    expect(handle.app).toBeUndefined();
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(location.navigations).toEqual([{ kind: 'reload', url: location.href }]);
  });

  it('reloads the document from the outdated-client prompt at a URL with a fragment', async () => {
    // `assign(href)` at a URL with a fragment only moves to the fragment, so Reload did nothing.
    const getBootstrap = vi.fn(() =>
      Promise.resolve({
        ...bootstrap,
        release: { version: '2026.10.23', min_client_version: '2026.10.20' },
      }),
    );
    const location = createFakeLocation('/settings#notifications');
    handle = await boot({
      container,
      location,
      api: createStubApi({ getBootstrap }),
      history: createMemoryHistory({ initialEntries: ['/settings'] }),
      version: createVersionStore('2026.10.01'),
      status: createStatusStore(),
    });
    expect(await screen.findByRole('alertdialog', { name: 'Reload to continue' })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(location.navigations).toEqual([{ kind: 'reload', url: location.href }]);
    expect(location.href).toContain('#notifications');
  });

  it('on success: session store, environment, theme, the real user in the account menu', async () => {
    const withTheme: Bootstrap = {
      ...bootstrap,
      user: { ...bootstrap.user, display_name: 'Tom Becker' },
      role: 'member',
      preferences: { ...bootstrap.preferences, theme: 'dark', version: 2 },
    };
    const { status, version, promise } = start(() => Promise.resolve(withTheme));
    handle = await promise;
    expect(await screen.findByRole('button', { name: 'Account menu TB' })).toBeInTheDocument();
    expect(sessionStore.getState()).toMatchObject({
      csrfToken: 'csrf-from-bootstrap',
      userId: withTheme.user.id,
      role: 'member',
    });
    expect(status.getState().environment).toEqual({
      name: 'staging',
      release: '2026.10.23',
      data_mode: 'sample',
    });
    expect(version.getState().bootServerVersion).toBe('2026.10.23');
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('dark');
    expect(document.documentElement.getAttribute('data-theme')).toBe('dark');
    expect(handle.app?.services.user.name).toBe('Tom Becker');
  });

  it('runs the persistence and realtime extension points in order, after the services exist', async () => {
    const calls: string[] = [];
    const persistence = vi.fn((context: { services?: unknown }) => {
      calls.push(`persistence services=${String(context.services !== undefined)}`);
      return Promise.resolve({ dispose: () => calls.push('persistence disposed') });
    });
    const realtime = vi.fn((context: { services?: unknown }) => {
      calls.push(`realtime services=${String(context.services !== undefined)}`);
      return Promise.resolve({
        wrap: (children: React.ReactNode) => <div data-testid="realtime">{children}</div>,
        dispose: () => calls.push('realtime disposed'),
      });
    });
    const { promise } = start(() => Promise.resolve(bootstrap), '/', { persistence, realtime });
    handle = await promise;
    await screen.findByTestId('realtime');
    expect(calls).toEqual(['persistence services=false', 'realtime services=true']);
    expect(realtime.mock.calls[0]?.[0]).toMatchObject({ bootstrap });
    handle.unmount();
    handle = undefined;
    expect(calls).toEqual([
      'persistence services=false',
      'realtime services=true',
      expect.stringContaining('disposed'),
      expect.stringContaining('disposed'),
    ]);
  });

  it('a later 401 from the API clears client state and redirects to sign-in', async () => {
    const fetchMock = vi.fn((input: Request) =>
      Promise.resolve(
        input.url.endsWith('/api/v1/bootstrap')
          ? Response.json(bootstrap)
          : new Response('{}', { status: 401 }),
      ),
    );
    const location = createFakeLocation('/settings/sessions');
    handle = await boot({
      container,
      location,
      fetch: fetchMock as typeof fetch,
      history: createMemoryHistory({ initialEntries: ['/settings/sessions'] }),
      version: createVersionStore('2026.10.23'),
      status: createStatusStore(),
    });
    expect(location.navigations).toEqual([]);
    await handle.app?.services.api.getMe().catch(() => undefined);
    await waitFor(() => {
      expect(location.navigations).toHaveLength(1);
    });
    expect(location.navigations[0]?.url).toBe(
      `/auth/login?return=${encodeURIComponent('/settings/sessions')}`,
    );
    expect(sessionStore.getState().csrfToken).toBeUndefined();
  });
  describe('public pages (ADR-0109)', () => {
    const answer = (data: unknown) => Promise.resolve({ data, response: new Response(null) });
    const guestPreview = {
      state: 'pending',
      email: 'ines.duarte@partner.example',
      role: 'guest',
      invited_by_name: 'Maya Lind',
      expires_at: '2026-11-03T10:00:00Z',
    };

    it('renders the invite page at /invite without calling bootstrap or redirecting', async () => {
      const getBootstrap = vi.fn<() => Promise<Bootstrap>>();
      const request = vi.fn((_method: string, path: string) =>
        path === '/auth/invite/preview' ? answer(guestPreview) : Promise.reject(new Error(path)),
      );
      const location = createFakeLocation('/invite#hrn_inv_mock_guest');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap, request: request as never }),
        history: createMemoryHistory({ initialEntries: ['/invite'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(
        await screen.findByRole('heading', { name: 'Maya Lind invited you to join Wrapt' }),
      ).toBeVisible();
      expect(screen.getByRole('button', { name: /Continue with Google/ })).toBeEnabled();
      expect(getBootstrap).not.toHaveBeenCalled();
      expect(location.navigations).toEqual([]);
      expect(handle.app).toBeUndefined();
    });

    it("renders the desktop app's hidden page at /setup/local without calling bootstrap: Not found in a browser (OV3b)", async () => {
      const getBootstrap = vi.fn<() => Promise<Bootstrap>>();
      const location = createFakeLocation('/setup/local');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap }),
        history: createMemoryHistory({ initialEntries: ['/setup/local'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeVisible();
      expect(getBootstrap).not.toHaveBeenCalled();
      expect(location.navigations).toEqual([]);
      expect(handle.app).toBeUndefined();
    });

    it('renders the refusal page at /login/refused without calling bootstrap', async () => {
      const getBootstrap = vi.fn<() => Promise<Bootstrap>>();
      const location = createFakeLocation('/login/refused?reason=not_invited');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap }),
        history: createMemoryHistory({ initialEntries: ['/login/refused'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(
        await screen.findByRole('heading', { name: 'You have not been invited yet' }),
      ).toBeVisible();
      expect(getBootstrap).not.toHaveBeenCalled();
      expect(location.navigations).toEqual([]);
    });

    const options = {
      instance_name: 'Acme',
      setup: 'complete',
      admin_exists: true,
      password: true,
      providers: [],
      signup: 'invite',
      signup_email: false,
      mail: true,
    };

    it('renders the sign-in page at /login without calling bootstrap or redirecting', async () => {
      const getBootstrap = vi.fn<() => Promise<Bootstrap>>();
      const request = vi.fn((_method: string, path: string) =>
        path === '/auth/options' ? answer(options) : Promise.reject(new Error(path)),
      );
      const location = createFakeLocation('/login?return=%2Finbox');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap, request: request as never }),
        history: createMemoryHistory({ initialEntries: ['/login'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(await screen.findByRole('heading', { name: 'Sign in to Acme' })).toBeVisible();
      expect(getBootstrap).not.toHaveBeenCalled();
      expect(location.navigations).toEqual([]);
      expect(handle.app).toBeUndefined();
    });

    it('renders the passkey confirm page at /login/confirm for a signed-in person, without the shell (OS6h)', async () => {
      const getBootstrap = vi.fn<() => Promise<Bootstrap>>(() => Promise.resolve(bootstrap));
      const location = createFakeLocation('/login/confirm?return=%2Fauth%2Fcli%2Fauthorize');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap }),
        history: createMemoryHistory({ initialEntries: ['/login/confirm'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(await screen.findByRole('heading', { name: 'Confirm it is you' })).toBeVisible();
      expect(screen.getByRole('button', { name: 'Use a passkey' })).toBeVisible();
      expect(screen.getByRole('link', { name: 'Use another way' })).toHaveAttribute(
        'href',
        '/auth/login?step_up=1&method=other&return=%2Fauth%2Fcli%2Fauthorize',
      );
      expect(getBootstrap).toHaveBeenCalledTimes(1);
      expect(sessionStore.getState().csrfToken).toBe('csrf-from-bootstrap');
      expect(handle.app).toBeUndefined();
    });

    it('renders the setup entry (Start) at /setup, not the login redirect, when there is no session', async () => {
      const getBootstrap = vi.fn<() => Promise<Bootstrap>>(() =>
        Promise.reject(new ApiError({ kind: 'unauthenticated', status: 401 })),
      );
      const request = vi.fn((_method: string, path: string) =>
        path === '/auth/options'
          ? answer({ ...options, setup: 'pending', admin_exists: false })
          : Promise.resolve({
              error: { error: 'invalid_or_expired' },
              response: new Response(null, { status: 400 }),
            }),
      );
      const location = createFakeLocation('/setup');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap, request: request as never }),
        history: createMemoryHistory({ initialEntries: ['/setup'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(await screen.findByRole('heading', { name: 'Welcome to Wrapt' })).toBeVisible();
      expect(getBootstrap).toHaveBeenCalledOnce();
      expect(location.navigations).toEqual([]);
      expect(handle.app).toBeUndefined();
    });

    it('shows BootError when the sign-in page chunk fails, and Retry reloads the document', async () => {
      chunk.failPublicApp = true;
      const getBootstrap = vi.fn<() => Promise<Bootstrap>>();
      const location = createFakeLocation('/login?return=%2Finbox');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap }),
        history: createMemoryHistory({ initialEntries: ['/login'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(await screen.findByRole('alert')).toHaveTextContent('could not start');
      await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
      // A plain run() again would import the same missing chunk; the document reloads instead.
      expect(location.navigations).toEqual([{ kind: 'reload', url: location.href }]);
      expect(getBootstrap).not.toHaveBeenCalled();
    });

    it('reloads the document, fragment kept, when the chunk fails at a URL with a token fragment', async () => {
      chunk.failPublicApp = true;
      const location = createFakeLocation('/reset#token=abc');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap: vi.fn<() => Promise<Bootstrap>>() }),
        history: createMemoryHistory({ initialEntries: ['/reset'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(await screen.findByRole('alert')).toHaveTextContent('could not start');
      await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
      expect(location.navigations).toEqual([{ kind: 'reload', url: location.href }]);
      expect(location.href).toContain('#token=abc');
    });

    it('shows BootError when the passkey confirm page chunk fails, and Retry reloads the document', async () => {
      chunk.failConfirmPage = true;
      const location = createFakeLocation('/login/confirm?return=%2Fauth%2Fcli%2Fauthorize');
      handle = await boot({
        container,
        location,
        api: createStubApi({ getBootstrap: () => Promise.resolve(bootstrap) }),
        history: createMemoryHistory({ initialEntries: ['/login/confirm'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      expect(await screen.findByRole('alert')).toHaveTextContent('could not start');
      await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
      expect(location.navigations).toEqual([{ kind: 'reload', url: location.href }]);
    });

    it('a failing speculative /setup import raises nothing for a signed-in administrator', async () => {
      chunk.failPublicApp = true;
      const rejections: unknown[] = [];
      const onRejection = (event: PromiseRejectionEvent) => {
        rejections.push(event.reason);
      };
      window.addEventListener('unhandledrejection', onRejection);
      const { promise } = start(() => Promise.resolve(bootstrap), '/setup');
      handle = await promise;
      await new Promise((r) => setTimeout(r, 20));
      window.removeEventListener('unhandledrejection', onRejection);
      expect(rejections).toEqual([]);
      expect(handle.app).toBeDefined();
      expect(screen.queryByRole('alert', { name: /could not start/i })).toBeNull();
    });

    it('a failing /setup import with no session shows BootError, not a blank page', async () => {
      chunk.failPublicApp = true;
      const { location, promise } = start(
        () => Promise.reject(new ApiError({ kind: 'unauthenticated', status: 401 })),
        '/setup',
      );
      handle = await promise;
      expect(await screen.findByRole('alert')).toHaveTextContent('could not start');
      await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
      expect(location.navigations).toEqual([{ kind: 'reload', url: location.href }]);
    });
  });

  describe('pending onboarding (ADR-0109)', () => {
    const withState = (state: 'pending' | 'done'): Bootstrap => ({
      ...bootstrap,
      onboarding: { state },
    });

    it('runs no persistence or realtime step and no prefetch while onboarding is pending', async () => {
      const persistence = vi.fn(() => Promise.resolve(undefined));
      const realtime = vi.fn(() => Promise.resolve(undefined));
      const queryFn = vi.fn(() => Promise.resolve({ ok: true }));
      const modules = createFixtureModules()
        .filter((m) => m.id === 'tasks')
        .map((m) => ({
          ...m,
          prefetch: [{ queryKey: ['tasks', 'aux', 'p'] as const, queryFn }],
        }));
      const { promise } = start(() => Promise.resolve(withState('pending')), '/', {
        persistence,
        realtime,
        modules,
      });
      handle = await promise;
      expect(handle.app).toBeDefined();
      expect(sessionStore.getState().csrfToken).toBe('csrf-from-bootstrap');
      await new Promise((r) => setTimeout(r, 20));
      expect(persistence).not.toHaveBeenCalled();
      expect(realtime).not.toHaveBeenCalled();
      expect(queryFn).not.toHaveBeenCalled();
    });

    it('installs a plain data layer, so the checklist can read through the bound queries', async () => {
      const { promise } = start(() => Promise.resolve(withState('pending')), '/');
      handle = await promise;
      expect(() => getDataLayer()).not.toThrow();
    });

    it('still runs them when onboarding is done', async () => {
      const persistence = vi.fn(() => Promise.resolve(undefined));
      const realtime = vi.fn(() => Promise.resolve(undefined));
      const { promise } = start(() => Promise.resolve(withState('done')), '/', {
        persistence,
        realtime,
      });
      handle = await promise;
      expect(persistence).toHaveBeenCalledTimes(1);
      expect(realtime).toHaveBeenCalledTimes(1);
    });
  });

  describe('403 onboarding_required', () => {
    const gate = (path: string) => {
      const fetchMock = vi.fn((input: Request) =>
        Promise.resolve(
          input.url.endsWith('/api/v1/bootstrap')
            ? Response.json(bootstrap)
            : new Response(
                JSON.stringify({
                  type: 'x',
                  title: 'Forbidden',
                  status: 403,
                  code: 'onboarding_required',
                }),
                { status: 403, headers: { 'Content-Type': 'application/problem+json' } },
              ),
        ),
      );
      const location = createFakeLocation(path);
      return { fetchMock, location };
    };

    it('sends the page to /welcome', async () => {
      const { fetchMock, location } = gate('/inbox');
      handle = await boot({
        container,
        location,
        fetch: fetchMock as typeof fetch,
        history: createMemoryHistory({ initialEntries: ['/inbox'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      await handle.app?.services.api.getMe().catch(() => undefined);
      await waitFor(() => {
        expect(location.navigations).toEqual([{ kind: 'replace', url: '/welcome' }]);
      });
    });

    it('stays when the page is already /welcome', async () => {
      const { fetchMock, location } = gate('/welcome');
      handle = await boot({
        container,
        location,
        fetch: fetchMock as typeof fetch,
        history: createMemoryHistory({ initialEntries: ['/welcome'] }),
        version: createVersionStore('2026.10.23'),
        status: createStatusStore(),
      });
      await handle.app?.services.api.getMe().catch(() => undefined);
      expect(location.navigations).toEqual([]);
    });
  });

  describe('manifest prefetch', () => {
    const tasksKey = ['tasks', 'aux', 'meta'] as const;
    const meetingsKey = ['meetings', 'aux', 'meta'] as const;
    it('fetches an enabled module entry once and skips a disabled module', async () => {
      const tasksFn = vi.fn(() => Promise.resolve({ ok: true }));
      const meetingsFn = vi.fn(() => Promise.resolve({ ok: true }));
      const modules = createFixtureModules()
        .filter((m) => m.id === 'tasks' || m.id === 'meetings')
        .map((m) => ({
          ...m,
          prefetch: [
            m.id === 'tasks'
              ? { queryKey: tasksKey, queryFn: tasksFn }
              : { queryKey: meetingsKey, queryFn: meetingsFn },
          ],
        }));
      const { promise } = start(() => Promise.resolve(bootstrap), '/', { modules });
      handle = await promise;
      await waitFor(() => {
        expect(tasksFn).toHaveBeenCalledTimes(1);
      });
      expect(meetingsFn).not.toHaveBeenCalled(); // `bootstrap.modules` lists tasks only
      expect(handle.app?.queryClient.getQueryData(tasksKey)).toEqual({ ok: true });
    });

    it('does not wait for a slow prefetch and survives a failing one', async () => {
      const slow = deferred<unknown>();
      const failing = vi.fn(() => Promise.reject(new Error('boom')));
      const hangs = vi.fn(() => slow.promise);
      const modules = createFixtureModules()
        .filter((m) => m.id === 'tasks')
        .map((m) => ({
          ...m,
          prefetch: [
            { queryKey: tasksKey, queryFn: failing, retry: false },
            { queryKey: ['tasks', 'aux', 'slow'] as const, queryFn: hangs },
          ],
        }));
      const { promise } = start(() => Promise.resolve(bootstrap), '/', { modules });
      handle = await promise;
      expect(handle.app).toBeDefined();
      await waitFor(() => {
        expect(failing).toHaveBeenCalled();
      });
      expect(hangs).toHaveBeenCalledTimes(1);
      slow.resolve(1);
    });
  });
});
