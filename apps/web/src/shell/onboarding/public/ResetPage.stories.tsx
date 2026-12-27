import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { AuthPage } from './AuthCard';
import type { AuthOptions } from './auth-api';
import { baseOptions, fakePublicApi, type FakeRoutes } from './fixtures';
import { ResetPage } from './ResetPage';

interface Args {
  hash?: string;
  options?: Partial<AuthOptions>;
  routes?: FakeRoutes;
}

const meta = {
  title: 'Shell/Onboarding/ResetPage',
  parameters: { layout: 'fullscreen' },
  render: ({ hash = '', options, routes }: Args) => (
    <AuthPage>
      <ResetPage
        api={
          fakePublicApi({
            'GET /auth/options': { data: { ...baseOptions, ...options } },
            'POST /auth/password/reset-request': { data: { status: 'accepted' } },
            ...routes,
          }).api
        }
        location={createFakeLocation(`/reset${hash}`)}
        replaceUrl={() => undefined}
      />
    </AuthPage>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

async function sendLink() {
  await userEvent.type(await screen.findByLabelText('Email'), 'maya.lind@wrapt.example');
  await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
}

/** Ask for a link. */
export const Request: Story = {
  args: {},
  play: async () => {
    await expect(await screen.findByLabelText('Email')).toBeVisible();
  },
};

/** The same answer for every address. */
export const Sent: Story = {
  args: {},
  play: async () => {
    await sendLink();
    await expect(await screen.findByRole('heading', { name: 'Check your email' })).toBeVisible();
  },
};

/** The instance cannot send mail. */
export const NoMail: Story = {
  args: { options: { mail: false } },
  play: async () => {
    await sendLink();
    await expect(
      await screen.findByRole('heading', { name: 'No email from this instance' }),
    ).toBeVisible();
  },
};

/** From the mailed link: the new-password form with the strength hint. */
export const SetNewPassword: Story = {
  args: { hash: '#token=tok_example' },
  play: async () => {
    await userEvent.type(await screen.findByLabelText('New password'), 'a long enough pass');
    await expect(screen.getByText('Strong')).toBeVisible();
  },
};

/** The server refused the password as too common. */
export const CommonPassword: Story = {
  args: {
    hash: '#token=tok_example',
    routes: {
      'POST /auth/password/reset': {
        status: 422,
        body: { error: 'invalid_password', code: 'password_too_common' },
      },
    },
  },
  play: async () => {
    await userEvent.type(await screen.findByLabelText('New password'), 'password1234');
    await userEvent.click(screen.getByRole('button', { name: 'Set the password' }));
    await expect(await screen.findByRole('alert')).toBeVisible();
  },
};

/** An old or used link. */
export const BadLink: Story = {
  args: {
    hash: '#token=tok_old',
    routes: {
      'POST /auth/password/reset': { status: 400, body: { error: 'invalid_or_expired' } },
    },
  },
  play: async () => {
    await userEvent.type(await screen.findByLabelText('New password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Set the password' }));
    await expect(
      await screen.findByRole('heading', { name: 'This link has expired or was already used' }),
    ).toBeVisible();
  },
};

/** The password is set. */
export const Done: Story = {
  args: {
    hash: '#token=tok_example',
    routes: { 'POST /auth/password/reset': { data: { redirect: '/auth/login' } } },
  },
  play: async () => {
    await userEvent.type(await screen.findByLabelText('New password'), 'a long enough pass');
    await userEvent.click(screen.getByRole('button', { name: 'Set the password' }));
    await expect(await screen.findByRole('heading', { name: 'Password set' })).toBeVisible();
  },
};
