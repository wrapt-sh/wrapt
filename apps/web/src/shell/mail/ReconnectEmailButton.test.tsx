import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { ReconnectEmailButton } from './ReconnectEmailButton';

interface MockEmail {
  state: string;
  isLoading: boolean;
  connection: { id: string } | undefined;
}

const mocks = vi.hoisted(() => {
  const email: MockEmail = { state: 'off', isLoading: false, connection: { id: 'c-1' } };
  return {
    mail: true,
    request: vi.fn<(method: string, path: string, options?: unknown) => Promise<unknown>>(),
    email,
  };
});
vi.mock('@/shell/plugins/use-plugin-enabled', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/plugins/use-plugin-enabled')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'mail' ? mocks.mail : true),
}));
vi.mock('./services', () => ({
  useMailServices: () => ({ api: { request: mocks.request } }),
}));
vi.mock('./useEmailState', () => ({ useEmailState: () => mocks.email }));

const oauth = {
  data: { authorize_url: 'https://accounts.example/consent' },
  response: new Response(null, { status: 202 }),
};

function renderButton(props: Parameters<typeof ReconnectEmailButton>[0] = {}) {
  const client = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <ReconnectEmailButton {...props} />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  mocks.request.mockReset();
  mocks.request.mockResolvedValue(oauth);
  mocks.email = { state: 'off', isLoading: false, connection: { id: 'c-1' } };
  mocks.mail = true;
  takeNotifications();
});

describe('ReconnectEmailButton', () => {
  it('renders no button while Mail is not enabled (PL7)', () => {
    mocks.mail = false;
    renderButton();
    expect(screen.queryByRole('button')).toBeNull();
    expect(mocks.request).not.toHaveBeenCalled();
  });

  it('reconnects the own Google connection with the email feature and a return path', async () => {
    const user = userEvent.setup();
    const redirect = vi.fn();
    const before = vi.fn();
    renderButton({ returnTo: '/campaigns/MC-1?partner=2', redirect, onBeforeRedirect: before });
    await user.click(screen.getByRole('button', { name: 'Reconnect Google to enable email' }));
    await waitFor(() => {
      expect(redirect).toHaveBeenCalledWith('https://accounts.example/consent');
    });
    expect(before).toHaveBeenCalledWith('/campaigns/MC-1?partner=2');
    const [method, path, options] = mocks.request.mock.calls[0] ?? [];
    expect(method).toBe('POST');
    expect(path).toBe('/api/v1/integrations/connections/{id}:connect');
    expect(options).toMatchObject({
      pathParams: { id: 'c-1' },
      body: { features: ['email'], return_to: '/campaigns/MC-1?partner=2' },
    });
  });

  it('connects Google when there is no connection yet', async () => {
    const user = userEvent.setup();
    mocks.email = { state: 'none', isLoading: false, connection: undefined };
    renderButton({ returnTo: '/crm/people/P-1', redirect: vi.fn() });
    await user.click(screen.getByRole('button'));
    await waitFor(() => {
      expect(mocks.request).toHaveBeenCalledOnce();
    });
    const [, path, options] = mocks.request.mock.calls[0] ?? [];
    expect(path).toBe('/api/v1/integrations/connections:connect');
    expect(options).toMatchObject({
      body: {
        provider: 'google',
        scope_kind: 'user',
        features: ['email'],
        return_to: '/crm/people/P-1',
      },
    });
  });

  it('sends the real review path as return_to, with the selected proposal (ML1a allows /inbox/review and /r/)', async () => {
    const user = userEvent.setup();
    renderButton({ returnTo: '/inbox/review?item=PC-48', redirect: vi.fn() });
    await user.click(screen.getByRole('button'));
    await waitFor(() => {
      expect(mocks.request).toHaveBeenCalledOnce();
    });
    expect(mocks.request.mock.calls[0]?.[2]).toMatchObject({
      body: { features: ['email'], return_to: '/inbox/review?item=PC-48' },
    });
  });

  it('takes a label for the other places it is used', () => {
    renderButton({ label: 'Enable email' });
    expect(screen.getByRole('button', { name: 'Enable email' })).toBeEnabled();
  });

  it('tells the person when the sign-in could not start, and stays on the page', async () => {
    const user = userEvent.setup();
    const redirect = vi.fn();
    mocks.request.mockRejectedValue(new Error('down'));
    renderButton({ redirect });
    await user.click(screen.getByRole('button'));
    await waitFor(() => {
      expect(takeNotifications().map((n) => n.title)).toContain(
        'Could not start the Google sign-in. Try again.',
      );
    });
    expect(redirect).not.toHaveBeenCalled();
  });
});
