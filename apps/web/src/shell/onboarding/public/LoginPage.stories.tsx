import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { AuthPage } from './AuthCard';
import type { AuthOptions } from './auth-api';
import { acmeSso, baseOptions, fakePublicApi, googleProvider, type FakeRoutes } from './fixtures';
import { LoginPage } from './LoginPage';

interface Args {
  options: Partial<AuthOptions>;
  routes?: FakeRoutes;
  search?: string;
}

const meta = {
  title: 'Shell/Onboarding/LoginPage',
  parameters: { layout: 'fullscreen' },
  render: ({ options, routes, search = '' }: Args) => (
    <AuthPage>
      <LoginPage
        api={
          fakePublicApi({
            'GET /auth/options': { data: { ...baseOptions, ...options } },
            ...routes,
          }).api
        }
        location={createFakeLocation(`/login${search}`)}
      />
    </AuthPage>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Fills the password form and sends it; the fake API answers with the story's failure. */
async function submitCredentials() {
  await userEvent.type(await screen.findByLabelText('Email'), 'nina.fox@wrapt.example');
  await userEvent.type(screen.getByLabelText('Password'), 'not the password');
  await userEvent.click(screen.getByRole('button', { name: 'Sign in' }));
  await expect(await screen.findByRole('alert')).toBeVisible();
}

/** Google and a password, with a divider between them. */
export const ProvidersAndPassword: Story = {
  args: { options: { providers: [googleProvider, acmeSso] } },
  play: async () => {
    await expect(await screen.findByRole('button', { name: /Sign in with Google/ })).toBeEnabled();
  },
};

/** Password only. */
export const PasswordOnly: Story = { args: { options: { providers: [] } } };

/** Providers only: no password form. */
export const ProvidersOnly: Story = {
  args: { options: { password: false, providers: [googleProvider, acmeSso] } },
};

/** One provider and no password: the page sends the person there, with a Continue fallback. */
export const GoogleOnly: Story = {
  args: { options: { password: false, providers: [googleProvider] }, search: '?return=%2Fboards' },
};

/** Nothing is enabled. */
export const NoneEnabled: Story = { args: { options: { password: false, providers: [] } } };

/**
 * On the computer Wrapt runs on, local mode signs the person in without a form. When the server
 * refuses, the normal page shows, as here.
 */
export const LocalSignInFailed: Story = {
  args: {
    options: { providers: [], local: true, local_sign_in: true },
    routes: { 'POST /auth/local/sign-in': { status: 404 } },
  },
  play: async () => {
    await expect(await screen.findByLabelText('Password')).toBeVisible();
  },
};

/** An administrator exists but setup is not finished: the normal form plus a notice. */
export const SetupUnfinished: Story = {
  args: { options: { setup: 'pending', admin_exists: true, providers: [googleProvider] } },
};

/** Domain mode with the emailed request. */
export const DomainSignup: Story = {
  args: { options: { signup: 'domain', signup_email: true, providers: [googleProvider] } },
};

/** Approval mode with providers only. */
export const ApprovalViaProvider: Story = {
  args: {
    options: {
      signup: 'approval',
      signup_email: false,
      password: false,
      providers: [googleProvider, acmeSso],
    },
  },
};

/** No mail: Forgot password is replaced by "Ask an admin". */
export const NoMail: Story = { args: { options: { providers: [], mail: false } } };

/** The server refused the credentials. */
export const WrongCredentials: Story = {
  args: {
    options: { providers: [] },
    routes: {
      'POST /auth/password/sign-in': { status: 401, body: { error: 'invalid_credentials' } },
    },
  },
  play: submitCredentials,
};

/** Too many attempts: the button waits. */
export const Throttled: Story = {
  args: {
    options: { providers: [] },
    routes: {
      'POST /auth/password/sign-in': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '60' },
      },
    },
  },
  play: async () => {
    await submitCredentials();
    await expect(await screen.findByRole('button', { name: 'Sign in' })).toBeDisabled();
  },
};

/** The emailed link beside the other methods. */
export const WithEmailLink: Story = {
  args: { options: { providers: [googleProvider], magic_link: true } },
  play: async () => {
    await expect(
      await screen.findByRole('button', { name: 'Email me a sign-in link' }),
    ).toBeVisible();
  },
};

/** The emailed link is the only method: the address form is the card. */
export const EmailLinkOnly: Story = {
  args: { options: { password: false, providers: [], magic_link: true } },
  play: async () => {
    await expect(await screen.findByLabelText('Email')).toBeVisible();
  },
};
