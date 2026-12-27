import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent } from 'storybook/test';
import { createFakeLocation } from '@/boot/location';
import { AuthPage } from './AuthCard';
import type { AuthOptions } from './auth-api';
import { acmeSso, baseOptions, fakePublicApi, googleProvider } from './fixtures';
import { SignupPage } from './SignupPage';

interface Args {
  options: Partial<AuthOptions>;
}

const meta = {
  title: 'Shell/Onboarding/SignupPage',
  parameters: { layout: 'fullscreen' },
  render: ({ options }: Args) => (
    <AuthPage>
      <SignupPage
        api={
          fakePublicApi({
            'GET /auth/options': { data: { ...baseOptions, ...options } },
            'POST /auth/signup/request': { data: { status: 'accepted' } },
          }).api
        }
        location={createFakeLocation('/signup')}
      />
    </AuthPage>
  ),
} satisfies Meta<Args>;
export default meta;

type Story = StoryObj<typeof meta>;

const emailed = { signup: 'domain', signup_email: true } as const;

/** Domain mode: an email gets a link. */
export const DomainRequest: Story = { args: { options: emailed } };

/** Approval mode. */
export const ApprovalRequest: Story = {
  args: { options: { signup: 'approval', signup_email: true } },
};

/** After the request: the same card for every address. */
export const CheckYourEmail: Story = {
  args: { options: emailed },
  play: async () => {
    await userEvent.type(await screen.findByLabelText('Email'), 'lena.brandt@wrapt.example');
    await userEvent.click(screen.getByRole('button', { name: 'Send the link' }));
    await expect(await screen.findByRole('heading', { name: 'Check your email' })).toBeVisible();
  },
};

/** No emailed path: the provider buttons. */
export const ProviderSignup: Story = {
  args: {
    options: {
      signup: 'domain',
      signup_email: false,
      password: false,
      providers: [googleProvider, acmeSso],
    },
  },
};

/** Invite-only or closed. */
export const Closed: Story = { args: { options: { signup: 'closed' } } };
