import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { AuthPage } from './AuthCard';
import { fakePublicApi, guestPreview, memberPreview, type FakeRoutes } from './fixtures';
import { InvitePage } from './InvitePage';

interface Args {
  routes: FakeRoutes;
  hash: string;
}

const meta = {
  title: 'Shell/Onboarding/InvitePage',
  parameters: { layout: 'fullscreen' },
  render: ({ routes, hash }: Args) => (
    <AuthPage>
      <InvitePage
        api={fakePublicApi(routes).api}
        location={createFakeLocation(`/invite${hash}`)}
        replaceUrl={() => undefined}
      />
    </AuthPage>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

/** A member invite: Workspace account, then the setup checklist. */
export const Member: Story = {
  args: {
    hash: '#hrn_inv_mock_member',
    routes: { 'POST /auth/invite/preview': { data: memberPreview } },
  },
  play: async () => {
    await expect(await screen.findByRole('button', { name: /Continue with Google/ })).toBeEnabled();
  },
};

/** A guest invite: no setup steps. */
export const Guest: Story = {
  args: {
    hash: '#hrn_inv_mock_guest',
    routes: { 'POST /auth/invite/preview': { data: guestPreview } },
  },
};

/** The preview answered 404: the link is unknown or past its 24 hours. */
export const Expired: Story = {
  args: { hash: '#hrn_inv_mock_expired', routes: {} },
  play: async () => {
    await expect(
      await screen.findByRole('heading', { name: 'This invite link has expired' }),
    ).toBeVisible();
  },
};

/** The invite was already redeemed and nobody is signed in. */
export const Used: Story = {
  args: {
    hash: '#hrn_inv_mock_used',
    routes: { 'POST /auth/invite/preview': { data: { ...memberPreview, state: 'redeemed' } } },
  },
};

/** An admin replaced or withdrew the invite. */
export const Revoked: Story = {
  args: {
    hash: '#hrn_inv_mock_revoked',
    routes: { 'POST /auth/invite/preview': { data: { ...memberPreview, state: 'revoked' } } },
  },
};

const password = { kind: 'password', slug: 'password', display_name: 'Password' };
const google = { kind: 'oidc', slug: 'google', display_name: 'Google' };
const sso = { kind: 'oidc', slug: 'acme-sso', display_name: 'Acme SSO' };

/** The server enables a password and providers: choose how to join. */
export const PasswordAndProviders: Story = {
  args: {
    hash: '#hrn_inv_mock_member',
    routes: {
      'POST /auth/invite/preview': { data: { ...memberPreview, methods: [password, google, sso] } },
    },
  },
  play: async () => {
    await expect(await screen.findByRole('button', { name: 'Join with a password' })).toBeVisible();
  },
};

/** Password only. */
export const PasswordOnly: Story = {
  args: {
    hash: '#hrn_inv_mock_member',
    routes: { 'POST /auth/invite/preview': { data: { ...memberPreview, methods: [password] } } },
  },
};

/** Providers only. */
export const ProvidersOnly: Story = {
  args: {
    hash: '#hrn_inv_mock_member',
    routes: {
      'POST /auth/invite/preview': { data: { ...memberPreview, methods: [google, sso] } },
    },
  },
};
