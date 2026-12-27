import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, fn, screen, userEvent } from 'storybook/test';
import { AuthPage } from './AuthCard';
import { fakePublicApi, type FakeRoutes } from './fixtures';
import { MagicLinkForm } from './MagicLinkForm';

interface Args {
  routes?: FakeRoutes;
  withBack?: boolean;
}

const meta = {
  title: 'Shell/Onboarding/MagicLinkForm',
  parameters: { layout: 'fullscreen' },
  render: ({ routes, withBack = false }: Args) => (
    <AuthPage>
      <MagicLinkForm
        api={
          fakePublicApi({
            'POST /auth/magic-link/request': { data: { status: 'accepted' } },
            ...routes,
          }).api
        }
        instanceName="Acme"
        {...(withBack ? { onBack: fn() } : {})}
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
  args: { withBack: true },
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

/** The method is off on this instance (a 404). */
export const NotAvailable: Story = {
  args: { routes: { 'POST /auth/magic-link/request': { status: 404 } } },
  play: async () => {
    await sendLink();
    await expect(await screen.findByRole('alert')).toBeVisible();
  },
};
