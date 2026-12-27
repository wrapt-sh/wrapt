import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { AuthPage } from './AuthCard';
import { fakePublicApi, memberRetry, type FakeRoutes } from './fixtures';
import { RefusedPage } from './RefusedPage';

interface Args {
  search: string;
  routes: FakeRoutes;
}

const meta = {
  title: 'Shell/Onboarding/RefusedPage',
  parameters: { layout: 'fullscreen' },
  render: ({ search, routes }: Args) => (
    <AuthPage>
      <RefusedPage
        api={fakePublicApi(routes).api}
        location={createFakeLocation(`/login/refused${search}`)}
      />
    </AuthPage>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

/** Google sign-in worked but the account is on no invite. */
export const NotInvited: Story = {
  args: { search: '?reason=not_invited', routes: {} },
  play: async () => {
    await expect(
      await screen.findByRole('heading', { name: 'You have not been invited yet' }),
    ).toBeVisible();
  },
};

/** The same, when the redirect says an invite may be waiting. */
export const NotInvitedPending: Story = {
  args: { search: '?reason=not_invited&pending_invite=1', routes: {} },
};

export const Expired: Story = { args: { search: '?reason=invite_expired', routes: {} } };

export const Revoked: Story = { args: { search: '?reason=invite_revoked', routes: {} } };

/** Signed out: Sign in. */
export const UsedSignedOut: Story = {
  args: {
    search: '?reason=invite_used',
    routes: { 'GET /auth/invite/retry': { data: { ...memberRetry, state: 'redeemed' } } },
  },
};

/** Signed in as the invited email: Open Wrapt. */
export const UsedSignedIn: Story = {
  args: {
    search: '?reason=invite_used',
    routes: {
      'GET /auth/invite/retry': { data: { ...memberRetry, state: 'redeemed' } },
      'GET /api/v1/me': { data: { user: { email: memberRetry.email } } },
    },
  },
  play: async () => {
    await expect(await screen.findByRole('button', { name: 'Open Wrapt' })).toBeVisible();
  },
};

/** A member invite signed in with another account: the Workspace sentence shows. */
export const WrongAccountMember: Story = {
  args: {
    search: '?reason=wrong_account',
    routes: { 'GET /auth/invite/retry': { data: memberRetry } },
  },
  play: async () => {
    await expect(
      await screen.findByRole('button', { name: 'Try another Google account' }),
    ).toBeVisible();
  },
};

/** A guest invite: no Workspace sentence. */
export const WrongAccountGuest: Story = {
  args: {
    search: '?reason=wrong_account',
    routes: {
      'GET /auth/invite/retry': {
        data: { ...memberRetry, email: 'ines.duarte@partner.example', role: 'guest' },
      },
    },
  },
};

/** No retry cookie: only the invite link can start again. */
export const WrongAccountNoCookie: Story = {
  args: { search: '?reason=wrong_account', routes: {} },
};
