import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { AuthPage } from './AuthCard';
import { baseOptions, fakePublicApi, type FakeRoutes } from './fixtures';
import { MagicLinkConfirmPage } from './MagicLinkConfirmPage';

interface Args {
  hash?: string;
  routes?: FakeRoutes;
}

const meta = {
  title: 'Shell/Onboarding/MagicLinkConfirmPage',
  parameters: { layout: 'fullscreen' },
  render: ({ hash = '#token=wpm_example', routes }: Args) => (
    <AuthPage>
      <MagicLinkConfirmPage
        api={
          fakePublicApi({
            'GET /auth/options': { data: baseOptions },
            ...routes,
          }).api
        }
        location={createFakeLocation(`/login/magic${hash}`)}
        replaceUrl={() => undefined}
      />
    </AuthPage>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

async function press() {
  await userEvent.click(await screen.findByRole('button', { name: 'Sign in' }));
}

/** The page the emailed link opens: nothing is used until the button is pressed. */
export const Confirm: Story = {
  args: {},
  play: async () => {
    await expect(
      await screen.findByRole('heading', { name: 'Finish signing in to Acme' }),
    ).toBeVisible();
  },
};

/** A link a mail program cut short. */
export const MissingToken: Story = {
  args: { hash: '' },
  play: async () => {
    await expect(
      await screen.findByRole('heading', { name: 'This link is incomplete' }),
    ).toBeVisible();
  },
};

/** An old, used or unknown link. */
export const ExpiredOrUsed: Story = {
  args: {
    routes: {
      'POST /auth/magic-link/confirm': { status: 400, body: { error: 'invalid_or_expired' } },
    },
  },
  play: async () => {
    await press();
    await expect(
      await screen.findByRole('heading', { name: 'This link has expired or was already used' }),
    ).toBeVisible();
  },
};

/** The link was asked for in another browser; it is still unused. */
export const WrongBrowser: Story = {
  args: {
    routes: { 'POST /auth/magic-link/confirm': { status: 403, body: { error: 'wrong_browser' } } },
  },
  play: async () => {
    await press();
    await expect(
      await screen.findByRole('heading', {
        name: 'Open the link in the browser where you asked for it',
      }),
    ).toBeVisible();
  },
};

/** Too many attempts from this address. */
export const Throttled: Story = {
  args: {
    routes: {
      'POST /auth/magic-link/confirm': {
        status: 429,
        body: { error: 'try_again_later' },
        headers: { 'Retry-After': '120' },
      },
    },
  },
  play: async () => {
    await press();
    await expect(await screen.findByRole('alert')).toBeVisible();
  },
};
